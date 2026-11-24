//! Debug builds only (`#[cfg(debug_assertions)]` on the module): hooks for end-to-end tests.
//! None of this is compiled into release builds.
//!
//! - `PANE_HOST_TEST_SOCKET=<path>`: a Unix socket taking one JSON request per line and
//!   answering one JSON line each. `{"eval": "<function body>"}` runs the body in the page
//!   (it may `await` and `return`) and answers `{"value": <JSON of the result>}` or
//!   `{"error": "<message>"}`. `{"webContentPid": true}` answers the page's WebContent
//!   process id (to test crashes).
//!   Either request may carry `"window": <number>` (1 is the main window). `{"windowCount":
//!   true}` answers how many windows are open. `{"sheet": true}` says whether the window has a
//!   native alert open, and `{"sheet": <n>}` ends it as if button `n` was pressed.
//!   More requests: `{"inFlight": true}` (bridge calls not yet answered), `{"menuDump": true}`
//!   (the main menu's titles), `{"menuPerform": ["Menu", "Item"]}` (clicks that item) and
//!   `{"drop": ["/path"], "window": n}` (as if the files were dropped on that window).
//! - `PANE_HOST_TEST_DEV=1`: runs the app as a dev app, so that
//! - `PANE_HOST_TEST_DIALOGS='{"message": 0, "open": [...], "save": "...", "permission": true}'`
//!   answers dialogs and permission prompts at once (see `bridge::test_answers`; it applies to
//!   dev apps only, as `PANE_TEST_DIALOGS` does in today's runtime).
//! - `PANE_HOST_TEST_OPEN_LOG=<file>`: links that would open in the default browser are
//!   appended to the file instead.
//! - `PANE_HOST_TEST_CA=<pem>`: server certificates issued by this CA are trusted, for the
//!   page's https connections (the `connect` test server). Production TLS is untouched.

use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc::{channel, Sender};
use std::sync::OnceLock;
use std::thread;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use block2::{Block, RcBlock};
use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{msg_send, sel, ClassType, MainThreadMarker};
use objc2_foundation::{NSError, NSString, NSURLAuthenticationChallenge, NSURLAuthenticationMethodServerTrust, NSURLCredential};
use objc2_web_kit::{WKContentWorld, WKWebView};
use tao::event_loop::EventLoopProxy;
use wry::{WebView, WebViewExtMacOS};

use crate::app_window::HostEvent;

pub enum TestCmd {
    Eval(String),
    WebContentPid,
    WindowCount,
    /// `{"sheet": true}` answers whether the window has a native alert open;
    /// `{"sheet": <n>}` ends it as if button `n` was pressed.
    Sheet(Option<usize>),
    /// The texts on the native sheet (message, buttons).
    SheetText,
    /// How many bridge calls are started and not answered yet.
    InFlight,
    /// The main menu as nested titles.
    MenuDump,
    /// Clicks the menu item at this path of titles.
    MenuPerform(Vec<String>),
    /// Behaves as if these files were dropped on the window (`"window": n`).
    Drop(Vec<std::path::PathBuf>),
}

pub struct TestRequest {
    pub cmd: TestCmd,
    /// Which window it is for: 1 is the app's main window, others are the numbers
    /// `pane.window.open` returns.
    pub window: u32,
    pub reply: Sender<String>,
}

// ---- dev app ----

/// `PANE_HOST_TEST_DEV=1`: runs the app as a dev app (`pane.app.dev` is true), which is when
/// `PANE_HOST_TEST_DIALOGS` (see `bridge::test_answers`) answers dialogs and prompts. Until
/// Task 12 adds `pane dev`, this is the only way a test gets a dev app.
pub fn force_dev() -> bool {
    std::env::var_os("PANE_HOST_TEST_DEV").is_some()
}

// ---- open log ----

/// True when the URL was recorded instead of opened.
pub fn record_open(url: &str) -> bool {
    let Some(path) = std::env::var_os("PANE_HOST_TEST_OPEN_LOG") else { return false };
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{url}");
    }
    true
}

// ---- test socket ----

pub fn start_socket(proxy: EventLoopProxy<HostEvent>) {
    let Some(path) = std::env::var_os("PANE_HOST_TEST_SOCKET") else { return };
    let _ = fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("test socket: cannot listen at {}: {e}", path.to_string_lossy());
            return;
        }
    };
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let proxy = proxy.clone();
            thread::spawn(move || serve_client(stream, proxy));
        }
    });
}

fn error_json(msg: &str) -> String {
    serde_json::json!({ "error": msg }).to_string()
}

fn serve_client(stream: UnixStream, proxy: EventLoopProxy<HostEvent>) {
    let Ok(mut out) = stream.try_clone() else { return };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        let answer = match serde_json::from_str::<serde_json::Value>(&line) {
            Ok(v) => {
                let cmd = if let Some(js) = v.get("eval").and_then(|j| j.as_str()) {
                    Some(TestCmd::Eval(js.to_string()))
                } else if v.get("webContentPid").is_some() {
                    Some(TestCmd::WebContentPid)
                } else if v.get("sheetText").is_some() {
                    Some(TestCmd::SheetText)
                } else if let Some(sheet) = v.get("sheet") {
                    Some(TestCmd::Sheet(sheet.as_u64().map(|n| n as usize)))
                } else if v.get("windowCount").is_some() {
                    Some(TestCmd::WindowCount)
                } else if v.get("inFlight").is_some() {
                    Some(TestCmd::InFlight)
                } else if v.get("menuDump").is_some() {
                    Some(TestCmd::MenuDump)
                } else if let Some(path) = v.get("menuPerform").and_then(|p| p.as_array()) {
                    Some(TestCmd::MenuPerform(path.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()))
                } else {
                    v.get("drop").and_then(|p| p.as_array()).map(|paths| {
                        TestCmd::Drop(paths.iter().filter_map(|t| t.as_str().map(std::path::PathBuf::from)).collect())
                    })
                };
                match cmd {
                    Some(cmd) => {
                        let (tx, rx) = channel();
                        let window = v.get("window").and_then(|w| w.as_u64()).unwrap_or(1) as u32;
                        if proxy.send_event(HostEvent::Test(TestRequest { cmd, window, reply: tx })).is_err() {
                            return;
                        }
                        rx.recv().unwrap_or_else(|_| error_json("no answer"))
                    }
                    None => error_json("unknown request"),
                }
            }
            Err(e) => error_json(&format!("bad JSON: {e}")),
        };
        if writeln!(out, "{answer}").is_err() {
            return;
        }
    }
}

/// On the main thread.
pub fn handle(webview: &WebView, req: TestRequest) {
    let wk = webview.webview();
    match req.cmd {
        TestCmd::Eval(js) => eval(&wk, &js, req.reply),
        TestCmd::WindowCount | TestCmd::InFlight | TestCmd::MenuDump | TestCmd::MenuPerform(_) | TestCmd::Drop(_) => unreachable!("answered by the event loop"),
        TestCmd::Sheet(end) => {
            let window = wk.window();
            let sheet = window.as_ref().and_then(|w| w.attachedSheet());
            if let (Some(n), Some(w), Some(sheet)) = (end, &window, &sheet) {
                w.endSheet_returnCode(sheet, 1000 + n as isize);
            }
            let _ = req.reply.send(serde_json::json!({ "value": sheet.is_some() }).to_string());
        }
        TestCmd::SheetText => {
            let texts = wk.window().and_then(|w| w.attachedSheet()).map(|sheet| {
                let mut out = Vec::new();
                if let Some(view) = sheet.contentView() {
                    collect_texts(&view, &mut out);
                }
                out
            });
            let _ = req.reply.send(serde_json::json!({ "value": texts }).to_string());
        }
        TestCmd::WebContentPid => {
            // Private, debug-only: there is no public way to find the WebContent process.
            let pid: i32 = unsafe { msg_send![&**wk, _webProcessIdentifier] };
            let _ = req.reply.send(serde_json::json!({ "value": pid }).to_string());
        }
    }
}

/// The strings of the labels and buttons below `view`.
fn collect_texts(view: &objc2_app_kit::NSView, out: &mut Vec<String>) {
    let obj: &AnyObject = view;
    unsafe {
        let class_name = obj.class().name().to_string_lossy().into_owned();
        let can = |name: &str| -> bool {
            let sel = objc2::runtime::Sel::register(&std::ffi::CString::new(name).unwrap());
            obj.class().instance_method(sel).is_some()
        };
        if class_name.contains("TextField") && can("stringValue") {
            let s: Retained<NSString> = msg_send![obj, stringValue];
            out.push(s.to_string());
        } else if class_name.contains("Button") && can("title") && can("keyEquivalent") {
            let s: Retained<NSString> = msg_send![obj, title];
            out.push(format!("[{s}]"));
        }
    }
    for sub in view.subviews().iter() {
        collect_texts(&sub, out);
    }
}

fn eval(wk: &WKWebView, js: &str, reply: Sender<String>) {
    let mtm = MainThreadMarker::new().expect("main thread");
    let body = format!(
        "const __paneTestResult = await (async () => {{\n{js}\n}})();\n\
         return JSON.stringify(__paneTestResult === undefined ? null : __paneTestResult);"
    );
    let done = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
        let answer = if !error.is_null() {
            let e = unsafe { &*error };
            let info = e.userInfo();
            let detail = info
                .objectForKey(&NSString::from_str("WKJavaScriptExceptionMessage"))
                .and_then(|o| o.downcast::<NSString>().ok())
                .map(|s| s.to_string());
            error_json(&detail.unwrap_or_else(|| e.localizedDescription().to_string()))
        } else if result.is_null() {
            serde_json::json!({ "value": null }).to_string()
        } else {
            let obj = unsafe { &*result };
            match obj.downcast_ref::<NSString>() {
                Some(s) => format!("{{\"value\":{s}}}"),
                None => error_json("result was not a string"),
            }
        };
        let _ = reply.send(answer);
    });
    unsafe {
        wk.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
            &NSString::from_str(&body),
            None,
            None,
            &WKContentWorld::pageWorld(mtm),
            Some(&done),
        );
    }
}

// ---- test CA ----

#[repr(transparent)]
#[derive(Clone, Copy)]
struct SecTrustRef(*mut c_void);
unsafe impl Encode for SecTrustRef {
    const ENCODING: Encoding = Encoding::Pointer(&Encoding::Struct("__SecTrust", &[]));
}
unsafe impl RefEncode for SecTrustRef {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
}

#[link(name = "Security", kind = "framework")]
extern "C" {
    fn SecCertificateCreateWithData(allocator: *const c_void, data: *const c_void) -> *const c_void;
    fn SecTrustSetAnchorCertificates(trust: *mut c_void, anchors: *const c_void) -> i32;
    fn SecTrustSetAnchorCertificatesOnly(trust: *mut c_void, only: u8) -> i32;
    fn SecTrustEvaluateWithError(trust: *mut c_void, error: *mut *const c_void) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize) -> *const c_void;
    fn CFArrayCreate(allocator: *const c_void, values: *const *const c_void, n: isize, callbacks: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
    static kCFTypeArrayCallBacks: c_void;
}

fn test_ca_der() -> Option<&'static [u8]> {
    static DER: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    DER.get_or_init(|| {
        let pem = fs::read_to_string(std::env::var_os("PANE_HOST_TEST_CA")?).ok()?;
        let b64: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
        STANDARD.decode(b64.trim()).ok()
    })
    .as_deref()
}

/// True when the server's chain leads to the test CA (and nothing else is trusted).
fn trusted_by_test_ca(trust: *mut c_void, der: &[u8]) -> bool {
    unsafe {
        let data = CFDataCreate(std::ptr::null(), der.as_ptr(), der.len() as isize);
        if data.is_null() {
            return false;
        }
        let cert = SecCertificateCreateWithData(std::ptr::null(), data);
        CFRelease(data);
        if cert.is_null() {
            return false;
        }
        let anchors = CFArrayCreate(std::ptr::null(), &cert, 1, &kCFTypeArrayCallBacks as *const c_void);
        CFRelease(cert);
        let ok = SecTrustSetAnchorCertificates(trust, anchors) == 0
            && SecTrustSetAnchorCertificatesOnly(trust, 1) == 0
            && SecTrustEvaluateWithError(trust, std::ptr::null_mut());
        CFRelease(anchors);
        ok
    }
}

type ChallengeImp = unsafe extern "C-unwind" fn(
    *mut AnyObject,
    Sel,
    *mut AnyObject,
    *mut NSURLAuthenticationChallenge,
    *mut Block<dyn Fn(isize, *mut NSURLCredential)>,
);

/// `webView:didReceiveAuthenticationChallenge:completionHandler:` added to wry's navigation
/// delegate. Server-trust challenges whose chain leads to the test CA are accepted; every
/// other challenge gets WebKit's default handling.
unsafe extern "C-unwind" fn did_receive_challenge(
    _this: *mut AnyObject,
    _cmd: Sel,
    _webview: *mut AnyObject,
    challenge: *mut NSURLAuthenticationChallenge,
    handler: *mut Block<dyn Fn(isize, *mut NSURLCredential)>,
) {
    const USE_CREDENTIAL: isize = 0;
    const DEFAULT_HANDLING: isize = 1;
    let handler = &*handler;
    let challenge = &*challenge;
    let space = challenge.protectionSpace();
    if space.authenticationMethod().isEqualToString(NSURLAuthenticationMethodServerTrust) {
        if let Some(der) = test_ca_der() {
            let trust: SecTrustRef = msg_send![&*space, serverTrust];
            if !trust.0.is_null() && trusted_by_test_ca(trust.0, der) {
                let cred: Retained<NSURLCredential> = msg_send![NSURLCredential::class(), credentialForTrust: trust];
                handler.call((USE_CREDENTIAL, Retained::as_ptr(&cred) as *mut NSURLCredential));
                return;
            }
        }
    }
    handler.call((DEFAULT_HANDLING, std::ptr::null_mut()));
}

/// With `PANE_HOST_TEST_CA` set, teaches this webview's navigation delegate to trust the CA.
pub fn trust_test_ca(webview: &WebView) {
    if test_ca_der().is_none() {
        return;
    }
    let wk = webview.webview();
    unsafe {
        let Some(delegate) = wk.navigationDelegate() else { return };
        let obj: &AnyObject = &*(Retained::as_ptr(&delegate) as *const AnyObject);
        let cls = obj.class();
        let sel = sel!(webView:didReceiveAuthenticationChallenge:completionHandler:);
        let imp: ChallengeImp = did_receive_challenge;
        objc2::ffi::class_addMethod(
            cls as *const _ as *mut _,
            sel,
            std::mem::transmute::<ChallengeImp, objc2::runtime::Imp>(imp),
            c"v@:@@@?".as_ptr(),
        );
        // WebKit reads which methods the delegate has when it is set.
        wk.setNavigationDelegate(Some(&delegate));
    }
}
