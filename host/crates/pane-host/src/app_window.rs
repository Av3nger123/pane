//! An app's window: a tao window holding a WKWebView (wry) on the app's own
//! `pane-app://<app-key>` origin, with its own data store, the pinned CSP, links to other
//! origins sent to the default browser, and an error page if the page's process ends.

use std::path::PathBuf;

use pane_core::manifest::WindowSpec;
use pane_core::store::{InstalledApp, Store};
use pane_core::updates;
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::platform::macos::WindowBuilderExtMacOS;
use tao::window::{Theme, Window, WindowBuilder, WindowId};
use wry::http::Response;
use wry::{NewWindowResponse, PageLoadEvent, WebView, WebViewBuilder, WebViewBuilderExtDarwin};

use crate::csp::csp;
use crate::error_page::error_page;
use crate::isolation::data_store_id;
use crate::navigation::{decide, Nav};
use crate::protocol::{not_found, respond};

pub const SCHEME: &str = "pane-app";

/// Events sent to the event loop from webview callbacks and (debug builds) the test socket.
pub enum HostEvent {
    PageLoaded(String),
    WebContentTerminated,
    #[cfg(debug_assertions)]
    Test(crate::test_hooks::TestRequest),
}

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
fn open_external(url: &str) {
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

/// Builds the window and its webview showing `path` (relative to the bundle root).
pub fn open_app_window(
    target: &EventLoopWindowTarget<HostEvent>,
    proxy: EventLoopProxy<HostEvent>,
    app: &InstalledApp,
    path: &str,
    opts: &WindowSpec,
) -> Result<AppWindow, String> {
    let hidden = opts.title_bar == "hidden";
    let mut builder = WindowBuilder::new()
        .with_title(&app.manifest.name)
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
    let start_url = app_url(&key, &app.manifest.start);
    let safe = if hidden { MAC_SAFE } else { NO_SAFE };

    let protocol_key = key.clone();
    let nav_key = key.clone();
    let popup_key = key.clone();
    let load_proxy = proxy.clone();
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
        .with_url(app_url(&key, path))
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
                let _ = load_proxy.send_event(HostEvent::PageLoaded(url));
            }
        })
        .with_initialization_script(safe_area_script(safe, &opts.title_bar))
        .with_background_color(bg)
        .with_devtools(cfg!(debug_assertions))
        .with_data_store_identifier(data_store_id(&key))
        .with_on_web_content_process_terminate_handler(move || {
            let _ = proxy.send_event(HostEvent::WebContentTerminated);
        });
    if hidden {
        wv = wv.with_traffic_light_inset(LogicalPosition::new(TRAFFIC_LIGHTS.0, TRAFFIC_LIGHTS.1));
    }
    let webview = wv.build(&window).map_err(|e| format!("Could not open the app's page: {e}"))?;

    #[cfg(debug_assertions)]
    crate::test_hooks::trust_test_ca(&webview);

    Ok(AppWindow { window, webview, name: app.manifest.name.clone(), start_url, spec: opts.clone(), safe })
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
    let mut win = open_app_window(&event_loop, proxy.clone(), &app, &app.manifest.start, &spec)?;

    #[cfg(debug_assertions)]
    crate::test_hooks::start_socket(proxy.clone());

    let key = app.app_key.clone();
    let app_id = id.to_string();
    let mut pruned = false;
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(HostEvent::PageLoaded(url)) => {
                if decide(&url, &key) == Nav::Allow && url.starts_with(SCHEME) {
                    win.update_safe_area(true);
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
            Event::UserEvent(HostEvent::WebContentTerminated) => win.show_error(),
            #[cfg(debug_assertions)]
            Event::UserEvent(HostEvent::Test(req)) => crate::test_hooks::handle(&win.webview, req),
            Event::WindowEvent { window_id, event, .. } if window_id == win.id() => match event {
                WindowEvent::CloseRequested => *control_flow = ControlFlow::Exit,
                WindowEvent::ThemeChanged(theme) => win.apply_theme(theme),
                WindowEvent::Resized(_) => win.update_safe_area(false),
                _ => {}
            },
            _ => {}
        }
    })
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
