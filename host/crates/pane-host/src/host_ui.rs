//! The main-thread side of the bridge: what [`Ui`] asks for reaches the event loop as a
//! [`UiRequest`]; native alerts and relaunching live here.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertStyle, NSOpenPanel, NSSavePanel, NSWindow};
use objc2_foundation::{NSArray, NSString, NSURL};
use serde_json::Value;
use tao::event_loop::EventLoopProxy;
use tao::platform::macos::WindowExtMacOS;
use tao::window::{Window, WindowId};

use crate::app_window::HostEvent;
use crate::bridge::dialog::Kind;
use crate::bridge::permissions::{prompt_text, Permission};
use crate::bridge::{emit_script, AppMenu, BridgeError, BridgeResult, MenuNode, MessageSpec, Notification, OpenSpec, OpenWindow, SaveSpec, Ui};

/// The `endSheet` code the host uses when a window closes under an open sheet; the sheet's
/// completion then answers its caller with "The window was closed." instead of a button.
pub const WINDOW_CLOSED: isize = 4242;
const NS_MODAL_OK: isize = 1;

/// A request from a bridge call to the event loop. The senders answer the waiting call.
pub enum UiRequest {
    OpenWindow(OpenWindow, Sender<BridgeResult>),
    CloseWindow,
    OpenExternal(String),
    Message(MessageSpec, Sender<Result<usize, BridgeError>>),
    Restart(Sender<Result<(), BridgeError>>),
    /// A consent prompt for the app; waits its turn if another sheet is open.
    Permission(String, Permission, Sender<Result<usize, BridgeError>>),
    PickFiles(OpenSpec, Sender<Result<Option<Vec<PathBuf>>, BridgeError>>),
    PickSave(SaveSpec, Sender<Result<Option<PathBuf>, BridgeError>>),
    SetMenus(Vec<AppMenu>, Sender<Result<(), BridgeError>>),
    PopupMenu(Vec<MenuNode>, Option<(f64, f64)>, Sender<Result<Option<String>, BridgeError>>),
    Reveal(PathBuf, Sender<Result<(), BridgeError>>),
    Minimize,
    ToggleMaximize,
}

/// The [`Ui`] of one window: every call goes to the event loop and waits for its answer.
pub struct ProxyUi {
    pub proxy: EventLoopProxy<HostEvent>,
    pub window: WindowId,
}

impl ProxyUi {
    fn ask<T>(&self, make: impl FnOnce(Sender<T>) -> UiRequest) -> Result<T, BridgeError> {
        let (tx, rx) = channel();
        self.proxy
            .send_event(HostEvent::Ui(self.window, make(tx)))
            .map_err(|_| BridgeError::failed("The app is closing."))?;
        rx.recv().map_err(|_| BridgeError::failed("The window closed before it answered."))
    }
}

impl Ui for ProxyUi {
    fn open_window(&self, req: OpenWindow) -> BridgeResult {
        self.ask(|tx| UiRequest::OpenWindow(req, tx))?
    }

    fn close_window(&self) -> Result<(), BridgeError> {
        self.proxy
            .send_event(HostEvent::Ui(self.window, UiRequest::CloseWindow))
            .map_err(|_| BridgeError::failed("The app is closing."))
    }

    fn open_external(&self, url: &str) -> Result<(), BridgeError> {
        self.proxy
            .send_event(HostEvent::Ui(self.window, UiRequest::OpenExternal(url.to_string())))
            .map_err(|_| BridgeError::failed("The app is closing."))
    }

    fn message(&self, spec: MessageSpec) -> Result<usize, BridgeError> {
        self.ask(|tx| UiRequest::Message(spec, tx))?
    }

    fn emit(&self, name: &str, payload: Value) {
        let _ = self.proxy.send_event(HostEvent::Broadcast(emit_script(name, &payload)));
    }

    fn restart(&self) -> Result<(), BridgeError> {
        self.ask(UiRequest::Restart)?
    }

    fn ask_permission(&self, app_name: &str, perm: Permission) -> Result<bool, BridgeError> {
        // Button 0 is "Allow".
        Ok(self.ask(|tx| UiRequest::Permission(app_name.to_string(), perm, tx))?? == 0)
    }

    fn pick_files(&self, spec: OpenSpec) -> Result<Option<Vec<PathBuf>>, BridgeError> {
        self.ask(|tx| UiRequest::PickFiles(spec, tx))?
    }

    fn pick_save(&self, spec: SaveSpec) -> Result<Option<PathBuf>, BridgeError> {
        self.ask(|tx| UiRequest::PickSave(spec, tx))?
    }

    fn set_menus(&self, menus: Vec<AppMenu>) -> Result<(), BridgeError> {
        self.ask(|tx| UiRequest::SetMenus(menus, tx))?
    }

    fn popup_menu(&self, items: Vec<MenuNode>, at: Option<(f64, f64)>) -> Result<Option<String>, BridgeError> {
        self.ask(|tx| UiRequest::PopupMenu(items, at, tx))?
    }

    fn reveal(&self, path: &Path) -> Result<(), BridgeError> {
        self.ask(|tx| UiRequest::Reveal(path.to_path_buf(), tx))?
    }

    fn minimize(&self) -> Result<(), BridgeError> {
        self.proxy.send_event(HostEvent::Ui(self.window, UiRequest::Minimize)).map_err(|_| BridgeError::failed("The app is closing."))
    }

    fn toggle_maximize(&self) -> Result<(), BridgeError> {
        self.proxy.send_event(HostEvent::Ui(self.window, UiRequest::ToggleMaximize)).map_err(|_| BridgeError::failed("The app is closing."))
    }

    fn notify(&self, n: &Notification) -> Result<bool, BridgeError> {
        // Not the main thread: the system's notification calls take their own queue.
        deliver_notification(n)
    }
}

/// The alert a permission prompt shows: the app's name, what it wants, Allow / Don't Allow.
pub fn permission_spec(app_name: &str, perm: Permission) -> MessageSpec {
    let (message, detail) = prompt_text(app_name, perm);
    MessageSpec {
        kind: Kind::Info,
        title: None,
        message,
        detail: Some(detail),
        buttons: vec!["Allow".into(), "Don\u{2019}t Allow".into()],
        default_id: 0,
        cancel_id: 1,
    }
}

/// Shows `spec` as a sheet on `window` and calls `done` with the button index. Main thread.
/// `done` runs when the person answers (or at once, if the alert cannot be shown).
pub fn show_message(window: &Window, spec: MessageSpec, done: impl FnOnce(Result<usize, BridgeError>) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else {
        return done(Err(BridgeError::failed("Dialogs open on the main thread only.")));
    };
    let ns_window = window.ns_window() as *const NSWindow;
    if ns_window.is_null() {
        return done(Err(BridgeError::failed("There is no window to show this in.")));
    }
    // Safety: tao owns the NSWindow for as long as `window` lives, and we are on the main thread.
    let ns_window: &NSWindow = unsafe { &*ns_window };

    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(match spec.kind {
        Kind::Error => NSAlertStyle::Critical,
        Kind::Warning => NSAlertStyle::Warning,
        _ => NSAlertStyle::Informational,
    });
    alert.setMessageText(&NSString::from_str(&spec.message));
    if let Some(detail) = &spec.detail {
        alert.setInformativeText(&NSString::from_str(detail));
    }
    let buttons: Vec<_> = spec.buttons.iter().map(|b| alert.addButtonWithTitle(&NSString::from_str(b))).collect();
    // Return picks the default button, Escape the cancel button.
    if spec.default_id != 0 {
        buttons[0].setKeyEquivalent(&NSString::from_str(""));
        buttons[spec.default_id].setKeyEquivalent(&NSString::from_str("\r"));
    }
    if spec.cancel_id != spec.default_id && spec.buttons.len() > 1 {
        buttons[spec.cancel_id].setKeyEquivalent(&NSString::from_str("\u{1b}"));
    }

    let count = spec.buttons.len();
    let cancel = spec.cancel_id;
    let done = RefCell::new(Some(done));
    let keep: Retained<NSAlert> = alert.clone();
    let block = RcBlock::new(move |response: isize| {
        let _keep = &keep;
        let answer = if response == WINDOW_CLOSED {
            Err(BridgeError::failed("The window was closed."))
        } else {
            Ok(usize::try_from(response - 1000).ok().filter(|i| *i < count).unwrap_or(cancel))
        };
        if let Some(done) = done.borrow_mut().take() {
            done(answer);
        }
    });
    alert.beginSheetModalForWindow_completionHandler(ns_window, Some(&block));
}

/// Ends the sheet on `window`, if there is one, so whoever waits on it hears that the window
/// is closing. Main thread.
pub fn end_sheet(window: &Window) {
    let ns_window = window.ns_window() as *const NSWindow;
    if ns_window.is_null() {
        return;
    }
    // Safety: as in `show_message`.
    let ns_window: &NSWindow = unsafe { &*ns_window };
    if let Some(sheet) = ns_window.attachedSheet() {
        ns_window.endSheet_returnCode(&sheet, WINDOW_CLOSED);
    }
}

fn ns_window_of(window: &Window) -> Result<&NSWindow, BridgeError> {
    let ns_window = window.ns_window() as *const NSWindow;
    if ns_window.is_null() {
        return Err(BridgeError::failed("There is no window to show this in."));
    }
    // Safety: tao owns the NSWindow for as long as `window` lives, and we are on the main thread.
    Ok(unsafe { &*ns_window })
}

/// File extensions of the filters, for the panel; `None` (any file) when a filter says `*`
/// or there is none.
fn allowed_types(filters: &[crate::bridge::FileFilter]) -> Option<Retained<NSArray<NSString>>> {
    if filters.is_empty() || filters.iter().any(|f| f.extensions.iter().any(|e| e == "*")) {
        return None;
    }
    let all: Vec<Retained<NSString>> = filters.iter().flat_map(|f| f.extensions.iter()).map(|e| NSString::from_str(e)).collect();
    Some(NSArray::from_retained_slice(&all))
}

fn path_of(url: &NSURL) -> Option<PathBuf> {
    url.path().map(|p| PathBuf::from(p.to_string()))
}

/// The open panel as a sheet on `window` (files only). `done` gets the picked paths, or
/// `None` when cancelled.
pub fn show_open(window: &Window, spec: OpenSpec, done: impl FnOnce(Result<Option<Vec<PathBuf>>, BridgeError>) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else {
        return done(Err(BridgeError::failed("Dialogs open on the main thread only.")));
    };
    let ns_window = match ns_window_of(window) {
        Ok(w) => w,
        Err(e) => return done(Err(e)),
    };
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(spec.multiple);
    if let Some(title) = &spec.title {
        panel.setMessage(Some(&NSString::from_str(title)));
    }
    #[allow(deprecated)]
    panel.setAllowedFileTypes(allowed_types(&spec.filters).as_deref());
    let done = RefCell::new(Some(done));
    let keep = panel.clone();
    let block = RcBlock::new(move |response: isize| {
        let answer = match response {
            WINDOW_CLOSED => Err(BridgeError::failed("The window was closed.")),
            NS_MODAL_OK => {
                let urls = keep.URLs();
                Ok(Some((0..urls.count()).filter_map(|i| path_of(&urls.objectAtIndex(i))).collect()))
            }
            _ => Ok(None),
        };
        if let Some(done) = done.borrow_mut().take() {
            done(answer);
        }
    });
    panel.beginSheetModalForWindow_completionHandler(ns_window, &block);
}

/// The save panel as a sheet on `window`.
pub fn show_save(window: &Window, spec: SaveSpec, done: impl FnOnce(Result<Option<PathBuf>, BridgeError>) + 'static) {
    let Some(mtm) = MainThreadMarker::new() else {
        return done(Err(BridgeError::failed("Dialogs open on the main thread only.")));
    };
    let ns_window = match ns_window_of(window) {
        Ok(w) => w,
        Err(e) => return done(Err(e)),
    };
    let panel = NSSavePanel::savePanel(mtm);
    panel.setCanCreateDirectories(true);
    if let Some(title) = &spec.title {
        panel.setMessage(Some(&NSString::from_str(title)));
    }
    if let Some(name) = &spec.default_name {
        panel.setNameFieldStringValue(&NSString::from_str(name));
    }
    #[allow(deprecated)]
    panel.setAllowedFileTypes(allowed_types(&spec.filters).as_deref());
    let done = RefCell::new(Some(done));
    let keep = panel.clone();
    let block = RcBlock::new(move |response: isize| {
        let answer = match response {
            WINDOW_CLOSED => Err(BridgeError::failed("The window was closed.")),
            NS_MODAL_OK => Ok(keep.URL().and_then(|u| path_of(&u))),
            _ => Ok(None),
        };
        if let Some(done) = done.borrow_mut().take() {
            done(answer);
        }
    });
    panel.beginSheetModalForWindow_completionHandler(ns_window, &block);
}

/// Shows the file in Finder. Debug builds can record it to `PANE_HOST_TEST_OPEN_LOG` instead.
pub fn reveal(path: &Path) -> Result<(), BridgeError> {
    #[cfg(debug_assertions)]
    if crate::test_hooks::record_open(&format!("reveal:{}", path.display())) {
        return Ok(());
    }
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    objc2_app_kit::NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&NSArray::from_retained_slice(&[url]));
    Ok(())
}

/// True when this process runs from an app bundle that has a bundle identifier (a launcher).
/// The system's notification, camera, microphone and location services need one.
pub fn bundled() -> bool {
    objc2_foundation::NSBundle::mainBundle().bundleIdentifier().is_some()
}

/// A system notification through `UNUserNotificationCenter`. That needs the app's own
/// bundle (a Task 11 launcher); the bare `pane-host` binary has none, so it answers `failed`
/// instead of letting the system raise an exception.
pub fn deliver_notification(n: &Notification) -> Result<bool, BridgeError> {
    use objc2_user_notifications::{UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest, UNNotificationSound, UNUserNotificationCenter};
    use std::time::Duration;
    if !bundled() {
        return Err(BridgeError::failed(
            "Notifications work in installed apps (started from their own launcher), not in the bare pane-host program.",
        ));
    }
    let wait = Duration::from_secs(30);
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let (tx, rx) = channel::<bool>();
    let auth = RcBlock::new(move |granted: objc2::runtime::Bool, _err: *mut objc2_foundation::NSError| {
        let _ = tx.send(granted.as_bool());
    });
    center.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound, &auth);
    if !rx.recv_timeout(wait).unwrap_or(false) {
        // The person (or System Settings) turned this app's notifications off.
        return Ok(false);
    }
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&n.title));
    content.setBody(&NSString::from_str(&n.body));
    if !n.silent {
        content.setSound(Some(&UNNotificationSound::defaultSound()));
    }
    let id = n.id.clone().unwrap_or_else(|| format!("pane-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)));
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&NSString::from_str(&id), &content, None);
    let (tx, rx) = channel::<Option<String>>();
    let added = RcBlock::new(move |err: *mut objc2_foundation::NSError| {
        let msg = if err.is_null() { None } else { Some(unsafe { &*err }.localizedDescription().to_string()) };
        let _ = tx.send(msg);
    });
    center.addNotificationRequest_withCompletionHandler(&request, Some(&added));
    match rx.recv_timeout(wait) {
        Ok(None) => Ok(true),
        Ok(Some(e)) => Err(BridgeError::failed(format!("The system could not show the notification: {e}"))),
        Err(_) => Err(BridgeError::failed("The system did not answer.")),
    }
}

/// Starts this program again once the current process has exited. The caller then exits.
pub fn relaunch() -> Result<(), BridgeError> {
    let exe = std::env::current_exe().map_err(|e| BridgeError::failed(format!("Could not find the app to restart it: {e}")))?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = crate::bridge::updates::relaunch_command(std::process::id(), &exe.to_string_lossy(), &args);
    std::process::Command::new(&cmd[0])
        .args(&cmd[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| BridgeError::failed(format!("Could not restart the app: {e}")))
}
