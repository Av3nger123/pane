//! An app's window: a tao window holding a WKWebView (wry) on the app's own
//! `pane-app://<app-key>` origin, with its own data store, the pinned CSP, links to other
//! origins sent to the default browser, and an error page if the page's process ends.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::Arc;

use pane_core::manifest::WindowSpec;
use pane_core::store::{InstalledApp, Store};
use pane_core::updates;
use tao::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::platform::macos::WindowBuilderExtMacOS;
use tao::window::{Theme, Window, WindowBuilder, WindowId};
use wry::http::{Request, Response};
use wry::{DragDropEvent, NewWindowResponse, PageLoadEvent, WebView, WebViewBuilder, WebViewBuilderExtDarwin};

use crate::bridge::window::{save_bounds, saved_bounds, Bounds};
use crate::bridge::permissions::{require, Permission};
use crate::bridge::{self, AppContext, BridgeError, MessageSpec, OpenSpec, Runner, SaveSpec};
use crate::csp::csp;
use crate::error_page::error_page;
use crate::isolation::data_store_id;
use crate::host_ui::{self, ProxyUi, UiRequest};
use crate::menu_bar::{self, MenuBar};
use crate::navigation::{decide, Nav};
use crate::protocol::{not_found, respond};

pub const SCHEME: &str = "pane-app";

/// Events sent to the event loop from webview callbacks and (debug builds) the test socket.
pub enum HostEvent {
    PageLoaded(WindowId, String),
    WebContentTerminated(WindowId),
    /// A script that settles a bridge call, for one window.
    Reply(WindowId, String),
    /// A script for every window (bridge events).
    Broadcast(String),
    /// A bridge call that needs the main thread.
    Ui(WindowId, UiRequest),
    /// A native alert was answered or dismissed.
    SheetClosed(WindowId),
    /// A click on one of the app's menu items (the page's own id, not the namespaced one).
    MenuClick(String),
    /// Develop > Reload.
    ReloadFront,
    /// Something to run on the main thread (the answer to a webview's permission request).
    Main(MainJob),
    #[cfg(debug_assertions)]
    Test(crate::test_hooks::TestRequest),
}

/// A closure for the event loop to run.
pub struct MainJob(pub Box<dyn FnOnce() + Send>);

/// A native sheet waiting to be shown on a window.
enum SheetJob {
    Alert(MessageSpec, Sender<Result<usize, BridgeError>>),
    Open(OpenSpec, Sender<Result<Option<Vec<PathBuf>>, BridgeError>>),
    Save(SaveSpec, Sender<Result<Option<PathBuf>, BridgeError>>),
}

impl SheetJob {
    /// Tells whoever waits that the sheet will not come.
    fn refuse(self, e: BridgeError) {
        match self {
            SheetJob::Alert(_, tx) => drop(tx.send(Err(e))),
            SheetJob::Open(_, tx) => drop(tx.send(Err(e))),
            SheetJob::Save(_, tx) => drop(tx.send(Err(e))),
        }
    }
}

/// At most this many consent prompts wait behind an open sheet.
const MAX_WAITING_PROMPTS: usize = 16;

/// Space the window controls take when the title bar is hidden, as today's runtime
/// (`src/runtime/windows.js`): traffic lights at 16,16; pages read `--pane-safe-*`.
const TRAFFIC_LIGHTS: (f64, f64) = (16.0, 16.0);
const MAC_SAFE: SafeArea = SafeArea { top: 44, left: 84, right: 0 };
const NO_SAFE: SafeArea = SafeArea { top: 0, left: 0, right: 0 };

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct SafeArea {
    top: u32,
    left: u32,
    right: u32,
}

fn safe_area_script(area: SafeArea, title_bar: &str) -> String {
    let title_bar = serde_json::to_string(title_bar).unwrap_or_else(|_| "\"default\"".into());
    format!(
        "(() => {{ const apply = () => {{ const r = document.documentElement; if (!r) return false; \
         r.style.setProperty('--pane-safe-top', '{}px'); r.style.setProperty('--pane-safe-left', '{}px'); \
         r.style.setProperty('--pane-safe-right', '{}px'); r.dataset.paneTitleBar = {title_bar}; \
         r.dataset.panePlatform = 'darwin'; return true; }}; \
         if (!apply()) document.addEventListener('DOMContentLoaded', apply, {{ once: true }}); }})();",
        area.top, area.left, area.right
    )
}

/// `#rgb` or `#rrggbb` (the manifest checked the form).
fn rgba(hex: &str) -> (u8, u8, u8, u8) {
    let h = hex.trim_start_matches('#');
    let full: String = if h.len() == 3 { h.chars().flat_map(|c| [c, c]).collect() } else { h.to_string() };
    let byte = |i: usize| u8::from_str_radix(full.get(i..i + 2).unwrap_or("ff"), 16).unwrap_or(255);
    (byte(0), byte(2), byte(4), 255)
}

/// Percent-encodes each segment of a bundle path for use in a URL.
fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            seg.bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
                    _ => format!("%{b:02X}"),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub fn app_url(app_key: &str, path: &str) -> String {
    format!("{SCHEME}://{app_key}/{}", encode_path(path.trim_start_matches('/')))
}

/// Opens a web or mail link in the default browser. Debug builds can record it to a file
/// instead (`PANE_HOST_TEST_OPEN_LOG`), for tests.
pub(crate) fn open_external(url: &str) {
    #[cfg(debug_assertions)]
    if crate::test_hooks::record_open(url) {
        return;
    }
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};
    if let Some(u) = NSURL::URLWithString(&NSString::from_str(url)) {
        NSWorkspace::sharedWorkspace().openURL(&u);
    }
}

pub struct AppWindow {
    pub window: Window,
    pub webview: WebView,
    name: String,
    start_url: String,
    spec: WindowSpec,
    safe: SafeArea,
    /// The app's bridge context for this window (its `Ui` is this window's).
    #[cfg_attr(not(debug_assertions), allow(dead_code))] // read by the debug-only drop hook
    bridge: AppContext,
}

impl AppWindow {
    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    fn background(&self, theme: Theme) -> (u8, u8, u8, u8) {
        rgba(if theme == Theme::Dark { &self.spec.background_dark } else { &self.spec.background_light })
    }

    fn apply_theme(&self, theme: Theme) {
        let c = self.background(theme);
        self.window.set_background_color(Some(c));
        let _ = self.webview.set_background_color(c);
    }

    fn current_safe_area(&self) -> SafeArea {
        if self.spec.title_bar != "hidden" || self.window.fullscreen().is_some() {
            NO_SAFE
        } else {
            MAC_SAFE
        }
    }

    /// Re-applies the safe area after a page load or a full-screen change.
    fn update_safe_area(&mut self, force: bool) {
        let area = self.current_safe_area();
        if force || area != self.safe {
            self.safe = area;
            let _ = self.webview.evaluate_script(&safe_area_script(area, &self.spec.title_bar));
        }
    }

    fn show_error(&self) {
        let _ = self.webview.load_html(&error_page(&self.name, &self.start_url));
    }
}

/// Builds the window and its webview showing `url` (on the app's own origin). `bridge` is
/// the app's context: the page gets `window.pane`, answered through `runner`.
#[allow(clippy::too_many_arguments)]
pub fn open_app_window(
    target: &EventLoopWindowTarget<HostEvent>,
    proxy: EventLoopProxy<HostEvent>,
    app: &InstalledApp,
    url: &str,
    title: Option<&str>,
    opts: &WindowSpec,
    bridge: &AppContext,
    runner: &Arc<Runner>,
) -> Result<AppWindow, String> {
    let hidden = opts.title_bar == "hidden";
    let mut builder = WindowBuilder::new()
        .with_title(title.unwrap_or(&app.manifest.name))
        .with_inner_size(LogicalSize::new(opts.width, opts.height))
        .with_min_inner_size(LogicalSize::new(opts.min_width, opts.min_height));
    if hidden {
        builder = builder
            .with_titlebar_transparent(true)
            .with_title_hidden(true)
            .with_fullsize_content_view(true)
            .with_traffic_light_inset(LogicalPosition::new(TRAFFIC_LIGHTS.0, TRAFFIC_LIGHTS.1));
    }
    let window = builder.build(target).map_err(|e| format!("Could not open a window: {e}"))?;
    let theme = window.theme();
    let bg = rgba(if theme == Theme::Dark { &opts.background_dark } else { &opts.background_light });
    window.set_background_color(Some(bg));

    let key = app.app_key.clone();
    let dir: PathBuf = app.dir.clone();
    let start = app.manifest.start.clone();
    let policy = csp(&app.manifest.connect, None);
    let start_url = url.to_string();
    let safe = if hidden { MAC_SAFE } else { NO_SAFE };

    let protocol_key = key.clone();
    let nav_key = key.clone();
    let popup_key = key.clone();
    let load_proxy = proxy.clone();
    let window_id = window.id();
    let terminate_proxy = proxy.clone();
    let bridge = bridge.clone().with_ui(Arc::new(ProxyUi { proxy: proxy.clone(), window: window_id }));
    let init = bridge::init_script(&bridge);
    let ipc_key = key.clone();
    let ipc_runner = runner.clone();
    let ipc_proxy = proxy.clone();
    let window_bridge = bridge.clone();
    let drop_app = bridge.clone();
    let drop_proxy = proxy.clone();
    let mut wv = WebViewBuilder::new()
        .with_custom_protocol(SCHEME.into(), move |_id, req| {
            let uri = req.uri();
            let resp = if uri.host() == Some(protocol_key.as_str()) && uri.port().is_none() {
                respond(&dir, uri.path(), &start, &policy)
            } else {
                let mut r = not_found();
                if let Ok(v) = wry::http::HeaderValue::from_str(&policy) {
                    r.headers_mut().insert(wry::http::header::CONTENT_SECURITY_POLICY, v);
                }
                r
            };
            let (parts, body) = resp.into_parts();
            Response::from_parts(parts, body.into())
        })
        .with_url(url)
        .with_initialization_script(init)
        // Fail closed: wry grants media capture when no handler is set. The host's own hook
        // (media_capture) answers for real; this only covers the case it did not install.
        .with_permission_handler(|_| wry::PermissionResponse::Deny)
        .with_ipc_handler(move |req: Request<String>| {
            // Only the app's own page may call the host: not about:blank or srcdoc frames,
            // not another origin.
            if !bridge::is_app_page(&req.uri().to_string(), &ipc_key) {
                return;
            }
            let reply = move |id: u64, result: bridge::BridgeResult, proxy: &EventLoopProxy<HostEvent>| {
                let _ = proxy.send_event(HostEvent::Reply(window_id, bridge::reply_script(id, &result)));
            };
            match bridge::parse_call(req.body()) {
                Ok(call) => {
                    let proxy = ipc_proxy.clone();
                    ipc_runner.submit(bridge.clone(), call, move |id, result| reply(id, result, &proxy));
                }
                Err((Some(id), e)) => reply(id, Err(e), &ipc_proxy),
                Err((None, _)) => {}
            }
        })
        .with_drag_drop_handler(move |event| {
            // Files dropped on the window become handles (and `pane:drop`) for this window only.
            // The page still gets the browser's own drop event.
            if let DragDropEvent::Drop { paths, .. } = event {
                deliver_drop(drop_app.clone(), drop_proxy.clone(), window_id, paths);
            }
            false
        })
        .with_navigation_handler(move |url| match decide(&url, &nav_key) {
            Nav::Allow => true,
            Nav::OpenExternal => {
                open_external(&url);
                false
            }
            Nav::Block => false,
        })
        .with_new_window_req_handler(move |url, _features| {
            // Phase 1 has one window per app: other origins go to the browser, and a new
            // window on the app's own origin is refused.
            if decide(&url, &popup_key) == Nav::OpenExternal {
                open_external(&url);
            }
            NewWindowResponse::Deny
        })
        .with_on_page_load_handler(move |event, url| {
            if let PageLoadEvent::Finished = event {
                let _ = load_proxy.send_event(HostEvent::PageLoaded(window_id, url));
            }
        })
        .with_initialization_script(safe_area_script(safe, &opts.title_bar))
        .with_background_color(bg)
        .with_devtools(cfg!(debug_assertions))
        .with_data_store_identifier(data_store_id(&key))
        .with_on_web_content_process_terminate_handler(move || {
            let _ = terminate_proxy.send_event(HostEvent::WebContentTerminated(window_id));
        });
    if hidden {
        wv = wv.with_traffic_light_inset(LogicalPosition::new(TRAFFIC_LIGHTS.0, TRAFFIC_LIGHTS.1));
    }
    let webview = wv.build(&window).map_err(|e| format!("Could not open the app's page: {e}"))?;

    #[cfg(debug_assertions)]
    crate::test_hooks::trust_test_ca(&webview);
    crate::media_capture::install(&webview, window_bridge.clone(), proxy.clone())?;

    Ok(AppWindow { window, webview, name: app.manifest.name.clone(), start_url, spec: opts.clone(), safe, bridge: window_bridge })
}

/// Turns dropped files into handles and sends `pane:drop` to the window that got them. Only
/// for apps that declare "files"; the first drop asks for the person's yes, like the dialogs.
pub fn deliver_drop(app: AppContext, proxy: EventLoopProxy<HostEvent>, window: WindowId, paths: Vec<PathBuf>) {
    if !app.manifest.permissions.contains(&Permission::Files) || paths.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        if require(&app, Permission::Files).is_err() {
            return;
        }
        let files: Vec<serde_json::Value> = paths.into_iter().take(100).filter_map(|p| app.handles.grant(p).ok()).map(|f| f.to_json()).collect();
        if !files.is_empty() {
            let _ = proxy.send_event(HostEvent::Reply(window, bridge::emit_script("pane:drop", &serde_json::Value::Array(files))));
        }
    });
}

struct Entry {
    win: AppWindow,
    /// The number `pane.window.open` returned (1 for the main window).
    num: u32,
    key: Option<String>,
    /// A native sheet is open on this window.
    sheet: bool,
    /// Consent prompts waiting for it to close.
    waiting: VecDeque<SheetJob>,
}

const MAX_WINDOWS: usize = 20;

fn current_bounds(w: &Window) -> Option<Bounds> {
    let scale = w.scale_factor();
    let pos = w.outer_position().ok()?.to_logical::<f64>(scale);
    let size = w.inner_size().to_logical::<f64>(scale);
    Some(Bounds { x: pos.x.round() as i32, y: pos.y.round() as i32, width: size.width.round() as u32, height: size.height.round() as u32 })
}

/// True when the remembered top-left corner is still on a connected screen.
fn on_screen(w: &Window, b: &Bounds) -> bool {
    let p: PhysicalPosition<i32> = LogicalPosition::new(f64::from(b.x), f64::from(b.y)).to_physical(w.scale_factor());
    w.available_monitors().any(|m| {
        let (mp, ms) = (m.position(), m.size());
        p.x >= mp.x && p.y >= mp.y && i64::from(p.x) < i64::from(mp.x) + i64::from(ms.width) - 40 && i64::from(p.y) < i64::from(mp.y) + i64::from(ms.height) - 40
    })
}

fn remember(data_dir: &std::path::Path, e: &Entry) {
    if let (Some(key), Some(b)) = (&e.key, current_bounds(&e.win.window)) {
        if let Err(err) = save_bounds(data_dir, key, b) {
            eprintln!("could not remember the bounds of window \"{key}\": {err}");
        }
    }
}

/// `pane-host run <id>`: applies a staged update, opens the app's window and runs until it
/// is closed. After the first page load on the app's origin, older version folders go.
pub fn run(id: &str) -> Result<(), String> {
    let store = Store::open().map_err(|e| e.to_string())?;
    match updates::apply_staged(&store, id) {
        Ok(true) => eprintln!("{id}: installed the downloaded update."),
        Ok(false) => {}
        Err(e) => eprintln!("{id}: the downloaded update was not installed: {e}"),
    }
    let app = store.get(id).ok_or_else(|| format!("{id} is not installed."))?;

    let event_loop = EventLoopBuilder::<HostEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let spec = app.manifest.window.clone();
    let data_dir = store.home().join("data").join(id);
    // Debug builds can run an installed app as a dev app (`pane.app.dev`), which is what lets
    // PANE_HOST_TEST_DIALOGS answer its dialogs and prompts; `pane dev` itself comes in Task 12.
    #[cfg(debug_assertions)]
    let dev = crate::test_hooks::force_dev();
    #[cfg(not(debug_assertions))]
    let dev = false;
    let base = AppContext::new(app.manifest.clone(), app.app_key.clone(), data_dir.clone()).with_store(store.clone()).with_dev(dev);
    let runner = Arc::new(Runner::new());
    let main_url = app_url(&app.app_key, &app.manifest.start);
    let mut menu_bar = MenuBar::install(&app.manifest.name, dev, proxy.clone());
    let win = open_app_window(&event_loop, proxy.clone(), &app, &main_url, None, &spec, &base, &runner)?;
    let main_id = win.id();
    let mut windows: HashMap<WindowId, Entry> = HashMap::new();
    windows.insert(main_id, Entry { win, num: 1, key: None, sheet: false, waiting: VecDeque::new() });
    let mut next_num = 2u32;

    #[cfg(debug_assertions)]
    crate::test_hooks::start_socket(proxy.clone());

    let key = app.app_key.clone();
    let app_id = id.to_string();
    let mut pruned = false;
    event_loop.run(move |event, target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(HostEvent::PageLoaded(wid, url)) => {
                if decide(&url, &key) == Nav::Allow && url.starts_with(SCHEME) {
                    if let Some(e) = windows.get_mut(&wid) {
                        e.win.update_safe_area(true);
                    }
                    if !pruned {
                        pruned = true;
                        let (store, app_id) = (store.clone(), app_id.clone());
                        std::thread::spawn(move || {
                            if let Err(e) = store.prune_old_versions(&app_id) {
                                eprintln!("{app_id}: could not remove older versions: {e}");
                            }
                        });
                    }
                }
            }
            Event::UserEvent(HostEvent::WebContentTerminated(wid)) => {
                if let Some(e) = windows.get(&wid) {
                    e.win.show_error();
                }
            }
            Event::UserEvent(HostEvent::Reply(wid, script)) => {
                if let Some(e) = windows.get(&wid) {
                    let _ = e.win.webview.evaluate_script(&script);
                }
            }
            Event::UserEvent(HostEvent::Broadcast(script)) => {
                for e in windows.values() {
                    let _ = e.win.webview.evaluate_script(&script);
                }
            }
            Event::UserEvent(HostEvent::SheetClosed(wid)) => {
                if let Some(e) = windows.get_mut(&wid) {
                    e.sheet = false;
                    if let Some(next) = e.waiting.pop_front() {
                        show_sheet(e, wid, next, &proxy);
                    }
                }
            }
            Event::UserEvent(HostEvent::Main(job)) => (job.0)(),
            Event::UserEvent(HostEvent::MenuClick(id)) => {
                // The window in front, or the main one.
                let front = windows.iter().find(|(_, e)| e.win.window.is_focused()).map(|(w, _)| *w).unwrap_or(main_id);
                if let Some(e) = windows.get(&front) {
                    let _ = e.win.webview.evaluate_script(&bridge::emit_script("pane:menu", &serde_json::json!({ "id": id })));
                }
            }
            Event::UserEvent(HostEvent::ReloadFront) => {
                let front = windows.iter().find(|(_, e)| e.win.window.is_focused()).map(|(w, _)| *w).unwrap_or(main_id);
                if let Some(e) = windows.get(&front) {
                    let _ = e.win.webview.reload();
                }
            }
            Event::UserEvent(HostEvent::Ui(wid, req)) => match req {
                UiRequest::OpenExternal(url) => open_external(&url),
                UiRequest::CloseWindow => {
                    if close_window(&mut windows, &data_dir, wid, main_id) {
                        *control_flow = ControlFlow::Exit;
                    }
                }
                UiRequest::Restart(tx) => {
                    let result = host_ui::relaunch();
                    if result.is_ok() {
                        for e in windows.values() {
                            remember(&data_dir, e);
                        }
                        *control_flow = ControlFlow::Exit;
                    }
                    let _ = tx.send(result);
                }
                UiRequest::Message(spec, tx) => open_sheet(&mut windows, wid, SheetJob::Alert(spec, tx), false, &proxy),
                UiRequest::Permission(name, perm, tx) => {
                    open_sheet(&mut windows, wid, SheetJob::Alert(host_ui::permission_spec(&name, perm), tx), true, &proxy)
                }
                UiRequest::PickFiles(spec, tx) => open_sheet(&mut windows, wid, SheetJob::Open(spec, tx), false, &proxy),
                UiRequest::PickSave(spec, tx) => open_sheet(&mut windows, wid, SheetJob::Save(spec, tx), false, &proxy),
                UiRequest::SetMenus(menus, tx) => {
                    let _ = tx.send(menu_bar.set(&menus));
                }
                UiRequest::PopupMenu(items, at, tx) => {
                    use wry::WebViewExtMacOS;
                    let _ = tx.send(match windows.get(&wid) {
                        Some(e) => {
                            let view = objc2::rc::Retained::as_ptr(&e.win.webview.webview()) as *mut std::ffi::c_void;
                            menu_bar::popup(&items, at, view)
                        }
                        None => Err(BridgeError::failed("The window was closed.")),
                    });
                }
                UiRequest::Reveal(path, tx) => {
                    let _ = tx.send(host_ui::reveal(&path));
                }
                UiRequest::Minimize => {
                    if let Some(e) = windows.get(&wid) {
                        e.win.window.set_minimized(true);
                    }
                }
                UiRequest::ToggleMaximize => {
                    if let Some(e) = windows.get(&wid) {
                        e.win.window.set_maximized(!e.win.window.is_maximized());
                    }
                }
                UiRequest::OpenWindow(req, tx) => {
                    if let Some(open) = req.key.as_deref().and_then(|k| windows.values().find(|e| e.key.as_deref() == Some(k))) {
                        open.win.window.set_focus();
                        let _ = tx.send(Ok(open.num.into()));
                        return;
                    }
                    if windows.len() >= MAX_WINDOWS {
                        let _ = tx.send(Err(bridge::BridgeError::failed("Too many windows are open.")));
                        return;
                    }
                    let saved = req.key.as_deref().and_then(|k| saved_bounds(&data_dir, k));
                    let mut spec = app.manifest.window.clone();
                    spec.width = saved.map(|b| b.width).or(req.width).unwrap_or(spec.width).max(spec.min_width);
                    spec.height = saved.map(|b| b.height).or(req.height).unwrap_or(spec.height).max(spec.min_height);
                    let opened = open_app_window(target, proxy.clone(), &app, &req.url, req.title.as_deref(), &spec, &base, &runner);
                    let _ = tx.send(match opened {
                        Ok(win) => {
                            if let Some(b) = saved.filter(|b| on_screen(&win.window, b)) {
                                win.window.set_outer_position(LogicalPosition::new(f64::from(b.x), f64::from(b.y)));
                            }
                            let num = next_num;
                            next_num += 1;
                            windows.insert(win.id(), Entry { win, num, key: req.key.clone(), sheet: false, waiting: VecDeque::new() });
                            Ok(num.into())
                        }
                        Err(e) => Err(bridge::BridgeError::failed(e)),
                    });
                }
            },
            #[cfg(debug_assertions)]
            Event::UserEvent(HostEvent::Test(req)) => {
                use crate::test_hooks::TestCmd;
                let answer = |v: serde_json::Value| {
                    let _ = req.reply.send(serde_json::json!({ "value": v }).to_string());
                };
                match &req.cmd {
                    TestCmd::WindowCount => answer(windows.len().into()),
                    TestCmd::InFlight => answer(runner.in_flight().into()),
                    TestCmd::MenuDump => answer(menu_bar::dump()),
                    TestCmd::MenuPerform(path) => answer(menu_bar::perform(path).into()),
                    TestCmd::Drop(paths) => match windows.values().find(|e| e.num == req.window) {
                        Some(e) => {
                            deliver_drop(e.win.bridge.clone(), proxy.clone(), e.win.id(), paths.clone());
                            answer(true.into());
                        }
                        None => {
                            let _ = req.reply.send(serde_json::json!({ "error": "no such window" }).to_string());
                        }
                    },
                    _ => match windows.values().find(|e| e.num == req.window) {
                        Some(e) => crate::test_hooks::handle(&e.win.webview, req),
                        None => {
                            let _ = req.reply.send(serde_json::json!({ "error": "no such window" }).to_string());
                        }
                    },
                }
            }
            Event::WindowEvent { window_id, event, .. } if windows.contains_key(&window_id) => match event {
                WindowEvent::CloseRequested => {
                    if close_window(&mut windows, &data_dir, window_id, main_id) {
                        *control_flow = ControlFlow::Exit;
                    }
                }
                WindowEvent::ThemeChanged(theme) => {
                    if let Some(e) = windows.get(&window_id) {
                        e.win.apply_theme(theme);
                    }
                }
                WindowEvent::Resized(_) => {
                    if let Some(e) = windows.get_mut(&window_id) {
                        e.win.update_safe_area(false);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    })
}

/// Starts `job` as a sheet on the window `wid` (one at a time per window). A consent prompt
/// (`queue`) waits its turn; the others are refused while a sheet is open.
fn open_sheet(windows: &mut HashMap<WindowId, Entry>, wid: WindowId, job: SheetJob, queue: bool, proxy: &EventLoopProxy<HostEvent>) {
    match windows.get_mut(&wid) {
        Some(e) if !e.sheet => show_sheet(e, wid, job, proxy),
        Some(e) if queue && e.waiting.len() < MAX_WAITING_PROMPTS => e.waiting.push_back(job),
        Some(_) => job.refuse(BridgeError::failed(if queue { "Too many questions are waiting. Try again in a moment." } else { "A dialog is already open in this window." })),
        None => job.refuse(BridgeError::failed("The window was closed.")),
    }
}

fn show_sheet(e: &mut Entry, wid: WindowId, job: SheetJob, proxy: &EventLoopProxy<HostEvent>) {
    e.sheet = true;
    let closed = {
        let proxy = proxy.clone();
        move || {
            let _ = proxy.send_event(HostEvent::SheetClosed(wid));
        }
    };
    match job {
        SheetJob::Alert(spec, tx) => host_ui::show_message(&e.win.window, spec, move |a| {
            // The sheet is closed first, so the next request from the worker finds it so.
            closed();
            let _ = tx.send(a);
        }),
        SheetJob::Open(spec, tx) => host_ui::show_open(&e.win.window, spec, move |a| {
            // The sheet is closed first, so the next request from the worker finds it so.
            closed();
            let _ = tx.send(a);
        }),
        SheetJob::Save(spec, tx) => host_ui::show_save(&e.win.window, spec, move |a| {
            // The sheet is closed first, so the next request from the worker finds it so.
            closed();
            let _ = tx.send(a);
        }),
    }
}

/// The window is going: ends its open sheet and answers the prompts waiting behind it, so
/// no call stays waiting for an answer that cannot come.
fn release(e: &mut Entry) {
    host_ui::end_sheet(&e.win.window);
    for job in e.waiting.drain(..) {
        job.refuse(BridgeError::failed("The window was closed."));
    }
    crate::media_capture::remove(&e.win.webview);
}

/// Closes one window. Returns true when the app should quit (the main window closed);
/// keyed windows remember their bounds first.
fn close_window(windows: &mut HashMap<WindowId, Entry>, data_dir: &std::path::Path, wid: WindowId, main_id: WindowId) -> bool {
    if wid == main_id {
        for e in windows.values_mut() {
            remember(data_dir, e);
            release(e);
        }
        return true;
    }
    if let Some(mut e) = windows.remove(&wid) {
        remember(data_dir, &e);
        release(&mut e);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_and_paths() {
        assert_eq!(rgba("#fff"), (255, 255, 255, 255));
        assert_eq!(rgba("#1e1e1e"), (30, 30, 30, 255));
        assert_eq!(app_url("k", "index.html"), "pane-app://k/index.html");
        assert_eq!(app_url("k", "pages/a b.html"), "pane-app://k/pages/a%20b.html");
    }
}
