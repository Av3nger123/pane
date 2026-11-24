//! Camera, microphone and geolocation: WKWebView asks its UI delegate before a page captures media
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

//!
//! Geolocation is gated here too (the private `_webView:requestGeolocationPermissionForOrigin:
//! initiatedByFrame:decisionHandler:` and its `...ForFrame:` successor, both added to the
//! delegate class). The page-side `navigator.geolocation` wrapper in inject.js is a UX nicety
//! only: a same-origin frame has its own realm without it. If WebKit never calls these
//! selectors (a macOS that renamed them), geolocation is not answered by the host at all and
//! WebKit's default for an app without location authorization is a denial; the host never
//! grants on its own. `install` fails (the window is not opened) if there is no UI delegate to
//! patch, and the builder also sets a deny-all `permission_handler` so wry's own grant branch is
//! unreachable.
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use block2::{Block, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{msg_send, sel};
use tao::event_loop::EventLoopProxy;
use wry::{WebView, WebViewExtMacOS};

use crate::app_window::{HostEvent, MainJob};
use crate::bridge::native_gate::{allowed, is_own_origin};
use crate::bridge::permissions::Permission;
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
struct Decision<T: ?Sized>(RcBlock<T>);
unsafe impl<T: ?Sized> Send for Decision<T> {}

type MediaImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject, isize, *mut Block<dyn Fn(isize)>);
type GeoOriginImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject, *mut Block<dyn Fn(Bool)>);
type GeoFrameImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut Block<dyn Fn(Bool)>);

/// The wanted permissions for a capture type, or `None` for one we do not know (denied).
fn wanted(capture_type: isize) -> Option<&'static [Permission]> {
    match capture_type {
        CAMERA => Some(&[Permission::Camera]),
        MICROPHONE => Some(&[Permission::Microphone]),
        CAMERA_AND_MICROPHONE => Some(&[Permission::Camera, Permission::Microphone]),
        _ => None,
    }
}

/// Whether a `WKSecurityOrigin` is `pane-app://<key>`. Null is not.
fn origin_is_own(origin: *mut AnyObject, app_key: &str) -> bool {
    if origin.is_null() {
        return false;
    }
    unsafe {
        let protocol: Option<Retained<objc2_foundation::NSString>> = msg_send![origin, protocol];
        let host: Option<Retained<objc2_foundation::NSString>> = msg_send![origin, host];
        let port: isize = msg_send![origin, port];
        is_own_origin(protocol.map(|p| p.to_string()).as_deref(), host.map(|h| h.to_string()).as_deref(), port, app_key)
    }
}

/// Whether a `WKFrameInfo` is the app's own origin (its `securityOrigin`).
fn frame_is_own(frame: *mut AnyObject, app_key: &str) -> bool {
    if frame.is_null() {
        return false;
    }
    let origin: *mut AnyObject = unsafe { msg_send![frame, securityOrigin] };
    origin_is_own(origin, app_key)
}

fn context_of(webview: *mut AnyObject) -> Option<Context> {
    registry().lock().unwrap_or_else(|p| p.into_inner()).get(&(webview as usize)).cloned()
}

/// Runs `require()` for `perms` off the main thread and calls `done` back on it.
fn ask_then<F: FnOnce(bool) + 'static>(ctx: Context, own: bool, frame: bool, perms: &'static [Permission], done: F) {
    struct Done<F>(F);
    unsafe impl<F> Send for Done<F> {}
    let done = Done(done);
    std::thread::spawn(move || {
        let ok = allowed(&ctx.app, own, frame, perms);
        let job = MainJob(Box::new(move || {
            let done = done;
            (done.0)(ok);
        }));
        let _ = ctx.proxy.send_event(HostEvent::Main(job));
    });
}

unsafe extern "C-unwind" fn request_media_capture(
    _this: *mut AnyObject,
    _cmd: Sel,
    webview: *mut AnyObject,
    origin: *mut AnyObject,
    frame: *mut AnyObject,
    capture_type: isize,
    handler: *mut Block<dyn Fn(isize)>,
) {
    let handler = &*handler;
    let (Some(ctx), Some(perms)) = (context_of(webview), wanted(capture_type)) else {
        return handler.call((DENY,));
    };
    let (own, frame_own) = (origin_is_own(origin, &ctx.app.app_key), frame_is_own(frame, &ctx.app.app_key));
    if !own || !frame_own {
        return handler.call((DENY,));
    }
    if !crate::host_ui::bundled() {
        eprintln!("{}: camera and microphone work in installed apps (started from their own launcher), not in the bare pane-host program.", ctx.app.manifest.name);
        return handler.call((DENY,));
    }
    let decision = Decision(handler.copy());
    ask_then(ctx, own, frame_own, perms, move |ok| decision.0.call((if ok { GRANT } else { DENY },)));
}

unsafe fn geolocation(webview: *mut AnyObject, origin: *mut AnyObject, frame: *mut AnyObject, handler: *mut Block<dyn Fn(Bool)>) {
    let handler = &*handler;
    let Some(ctx) = context_of(webview) else { return handler.call((Bool::NO,)) };
    let (own, frame_own) = (origin_is_own(origin, &ctx.app.app_key), frame_is_own(frame, &ctx.app.app_key));
    if !own || !frame_own {
        return handler.call((Bool::NO,));
    }
    let decision = Decision(handler.copy());
    ask_then(ctx, own, frame_own, &[Permission::Geolocation], move |ok| decision.0.call((Bool::new(ok),)));
}

unsafe extern "C-unwind" fn request_geolocation_origin(
    _this: *mut AnyObject,
    _cmd: Sel,
    webview: *mut AnyObject,
    origin: *mut AnyObject,
    frame: *mut AnyObject,
    handler: *mut Block<dyn Fn(Bool)>,
) {
    geolocation(webview, origin, frame, handler);
}

unsafe extern "C-unwind" fn request_geolocation_frame(_this: *mut AnyObject, _cmd: Sel, webview: *mut AnyObject, frame: *mut AnyObject, handler: *mut Block<dyn Fn(Bool)>) {
    // The frame's own origin is the origin asked about.
    let origin: *mut AnyObject = if frame.is_null() { std::ptr::null_mut() } else { msg_send![frame, securityOrigin] };
    geolocation(webview, origin, frame, handler);
}

/// Makes `webview` ask `app` before it captures or locates. Main thread, per webview. Errors
/// (no UI delegate to patch) mean the window must not be opened: nothing would gate it.
pub fn install(webview: &WebView, app: AppContext, proxy: EventLoopProxy<HostEvent>) -> Result<(), String> {
    let wk = webview.webview();
    let delegate = unsafe { wk.UIDelegate() }.ok_or("The page's permission handling could not be set up, so the window was not opened.")?;
    registry().lock().unwrap_or_else(|p| p.into_inner()).insert(Retained::as_ptr(&wk) as usize, Context { app, proxy });
    unsafe {
        let obj: &AnyObject = &*(Retained::as_ptr(&delegate) as *const AnyObject);
        let class = obj.class() as *const _ as *mut _;
        let media: MediaImp = request_media_capture;
        let geo_origin: GeoOriginImp = request_geolocation_origin;
        let geo_frame: GeoFrameImp = request_geolocation_frame;
        // Replacing is idempotent: the same function again for every window of the class.
        objc2::ffi::class_replaceMethod(
            class,
            sel!(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:),
            std::mem::transmute::<MediaImp, objc2::runtime::Imp>(media),
            c"v@:@@@q@?".as_ptr(),
        );
        objc2::ffi::class_replaceMethod(
            class,
            sel!(_webView:requestGeolocationPermissionForOrigin:initiatedByFrame:decisionHandler:),
            std::mem::transmute::<GeoOriginImp, objc2::runtime::Imp>(geo_origin),
            c"v@:@@@@?".as_ptr(),
        );
        objc2::ffi::class_replaceMethod(
            class,
            sel!(_webView:requestGeolocationPermissionForFrame:decisionHandler:),
            std::mem::transmute::<GeoFrameImp, objc2::runtime::Imp>(geo_frame),
            c"v@:@@@?".as_ptr(),
        );
    }
    Ok(())
}

/// Forgets the webview (its window closed).
pub fn remove(webview: &WebView) {
    let wk = webview.webview();
    registry().lock().unwrap_or_else(|p| p.into_inner()).remove(&(Retained::as_ptr(&wk) as usize));
}
