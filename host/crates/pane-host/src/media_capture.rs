//! Camera and microphone: WKWebView asks its UI delegate before a page captures media
//! (`webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:`).
//! wry's delegate answers from a closure that gets no origin and cannot wait for a person, so
//! the method is replaced (the same Objective-C runtime step as the debug-only TLS hook in
//! `test_hooks`) by one that
//!
//!  - answers Deny unless the request comes from the app's own origin (`pane-app://<key>`),
//!  - answers Deny where macOS would end the process for a missing usage description:
//!    outside an app bundle (see `host_ui::bundled`), and
//!  - otherwise runs `require()` (declared in the manifest, and the person said yes in the
//!    prompt that names the app) on a worker thread, and answers when it returns.
//!
//! WebKit then asks macOS for the capture itself (the system's camera/microphone prompt for
//! the launcher), so a launcher's Info.plist must carry `NSCameraUsageDescription` and
//! `NSMicrophoneUsageDescription` exactly when the app declares those permissions (Task 11).

use std::collections::HashMap;
use std::sync::{Mutex, Once, OnceLock};

use block2::{Block, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{msg_send, sel};
use tao::event_loop::EventLoopProxy;
use wry::{WebView, WebViewExtMacOS};

use crate::app_window::{HostEvent, MainJob};
use crate::bridge::permissions::{require, Permission};
use crate::bridge::AppContext;

const CAMERA: isize = 0;
const MICROPHONE: isize = 1;
const CAMERA_AND_MICROPHONE: isize = 2;
const DENY: isize = 2;
const GRANT: isize = 1;

#[derive(Clone)]
struct Context {
    app: AppContext,
    proxy: EventLoopProxy<HostEvent>,
}

fn registry() -> &'static Mutex<HashMap<usize, Context>> {
    static R: OnceLock<Mutex<HashMap<usize, Context>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Not `Send` by type, but it is only called on the main thread (through `MainJob`).
struct Decision(RcBlock<dyn Fn(isize)>);
unsafe impl Send for Decision {}

type Imp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject, isize, *mut Block<dyn Fn(isize)>);

/// The wanted permissions for a capture type, or `None` for one we do not know (denied).
fn wanted(capture_type: isize) -> Option<&'static [Permission]> {
    match capture_type {
        CAMERA => Some(&[Permission::Camera]),
        MICROPHONE => Some(&[Permission::Microphone]),
        CAMERA_AND_MICROPHONE => Some(&[Permission::Camera, Permission::Microphone]),
        _ => None,
    }
}

/// `pane-app://<key>` with no port: the app's own origin.
fn is_own_origin(origin: *mut AnyObject, app_key: &str) -> bool {
    if origin.is_null() {
        return false;
    }
    unsafe {
        let protocol: Option<Retained<objc2_foundation::NSString>> = msg_send![origin, protocol];
        let host: Option<Retained<objc2_foundation::NSString>> = msg_send![origin, host];
        let port: isize = msg_send![origin, port];
        protocol.is_some_and(|p| p.to_string() == "pane-app") && host.is_some_and(|h| h.to_string() == app_key) && port == 0
    }
}

unsafe extern "C-unwind" fn request_media_capture(
    _this: *mut AnyObject,
    _cmd: Sel,
    webview: *mut AnyObject,
    origin: *mut AnyObject,
    _frame: *mut AnyObject,
    capture_type: isize,
    handler: *mut Block<dyn Fn(isize)>,
) {
    let handler = &*handler;
    let ctx = registry().lock().unwrap_or_else(|p| p.into_inner()).get(&(webview as usize)).cloned();
    let (Some(ctx), Some(perms)) = (ctx, wanted(capture_type)) else {
        return handler.call((DENY,));
    };
    if !is_own_origin(origin, &ctx.app.app_key) {
        return handler.call((DENY,));
    }
    if !crate::host_ui::bundled() {
        eprintln!("{}: camera and microphone work in installed apps (started from their own launcher), not in the bare pane-host program.", ctx.app.manifest.name);
        return handler.call((DENY,));
    }
    let decision = Decision(handler.copy());
    std::thread::spawn(move || {
        let allowed = perms.iter().all(|p| require(&ctx.app, *p).is_ok());
        let proxy = ctx.proxy.clone();
        let job = MainJob(Box::new(move || {
            let decision = decision;
            decision.0.call((if allowed { GRANT } else { DENY },));
        }));
        let _ = proxy.send_event(HostEvent::Main(job));
    });
}

/// Makes `webview` ask `app` before it captures. Main thread, once per webview.
pub fn install(webview: &WebView, app: AppContext, proxy: EventLoopProxy<HostEvent>) {
    let wk = webview.webview();
    registry().lock().unwrap_or_else(|p| p.into_inner()).insert(Retained::as_ptr(&wk) as usize, Context { app, proxy });
    static PATCH: Once = Once::new();
    PATCH.call_once(|| unsafe {
        let Some(delegate) = wk.UIDelegate() else { return };
        let obj: &AnyObject = &*(Retained::as_ptr(&delegate) as *const AnyObject);
        let imp: Imp = request_media_capture;
        objc2::ffi::class_replaceMethod(
            obj.class() as *const _ as *mut _,
            sel!(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:),
            std::mem::transmute::<Imp, objc2::runtime::Imp>(imp),
            c"v@:@@@q@?".as_ptr(),
        );
    });
}

/// Forgets the webview (its window closed).
pub fn remove(webview: &WebView) {
    let wk = webview.webview();
    registry().lock().unwrap_or_else(|p| p.into_inner()).remove(&(Retained::as_ptr(&wk) as usize));
}

