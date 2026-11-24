//! The main-thread side of the bridge: what [`Ui`] asks for reaches the event loop as a
//! [`UiRequest`]; native alerts and relaunching live here.

use std::cell::RefCell;
use std::sync::mpsc::{channel, Sender};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertStyle, NSWindow};
use objc2_foundation::NSString;
use serde_json::Value;
use tao::event_loop::EventLoopProxy;
use tao::platform::macos::WindowExtMacOS;
use tao::window::{Window, WindowId};

use crate::app_window::HostEvent;
use crate::bridge::dialog::Kind;
use crate::bridge::{emit_script, BridgeError, BridgeResult, MessageSpec, OpenWindow, Ui};

/// A request from a bridge call to the event loop. The senders answer the waiting call.
pub enum UiRequest {
    OpenWindow(OpenWindow, Sender<BridgeResult>),
    CloseWindow,
    OpenExternal(String),
    Message(MessageSpec, Sender<Result<usize, BridgeError>>),
    Restart(Sender<Result<(), BridgeError>>),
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
        let index = usize::try_from(response - 1000).ok().filter(|i| *i < count).unwrap_or(cancel);
        if let Some(done) = done.borrow_mut().take() {
            done(Ok(index));
        }
    });
    alert.beginSheetModalForWindow_completionHandler(ns_window, Some(&block));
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
