//! `window.pane`: the portable bridge between an app's page and the host.
//!
//! Wire format (pinned): the page posts `{"id": n, "method": "store.get", "args": [...]}`
//! through `window.ipc.postMessage`; the host answers with `window.__pane.resolve(id, value)`
//! or `window.__pane.reject(id, {code, message})`, and sends events with
//! `window.__pane.emit(name, payload)`.
//!
//! `dispatch` does the work for one call and is safe to run on any thread. What needs the
//! main thread (windows, native dialogs, the browser hand-off) goes through [`Ui`]. Every
//! argument is checked here, in Rust, whatever the page script did.

pub mod app;
pub mod dialog;
pub mod external;
pub mod fs_handles;
pub mod menus;
pub mod notify;
pub mod native_gate;
pub mod permissions;
pub mod secrets;
pub mod shell;
pub mod store;
#[cfg(debug_assertions)]
pub mod test_answers;
pub mod updates;
pub mod window;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::thread;

use pane_core::manifest::Manifest;
use pane_core::store::Store;
use serde_json::{json, Value};

pub use app::PANE_VERSION;
pub use dialog::{FileFilter, MessageSpec, OpenSpec, SaveSpec};
pub use fs_handles::{FileHandles, FileRef};
pub use menus::{AppMenu, MenuItem, MenuNode};
pub use notify::Notification;
pub use permissions::{require, Permission, PermissionGate};
pub use window::OpenWindow;

/// Why a call failed. `code` is `"permission"`, `"invalid"` or `"failed"`; `message` is for
/// the person using the app, in plain words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeError {
    pub code: &'static str,
    pub message: String,
}

impl BridgeError {
    pub fn invalid(message: impl Into<String>) -> BridgeError {
        BridgeError { code: "invalid", message: message.into() }
    }
    pub fn failed(message: impl Into<String>) -> BridgeError {
        BridgeError { code: "failed", message: message.into() }
    }
    pub fn permission(message: impl Into<String>) -> BridgeError {
        BridgeError { code: "permission", message: message.into() }
    }
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

pub type BridgeResult = Result<Value, BridgeError>;

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub id: u64,
    pub method: String,
    pub args: Vec<Value>,
}

/// What only the main thread can do. The window's implementation sends these to the event
/// loop and waits there; tests record them.
pub trait Ui: Send + Sync {
    /// Opens another window of the app. Returns its id (a number).
    fn open_window(&self, req: OpenWindow) -> BridgeResult;
    /// Closes the window the call came from.
    fn close_window(&self) -> Result<(), BridgeError>;
    /// Hands a checked http, https or mailto URL to the system.
    fn open_external(&self, url: &str) -> Result<(), BridgeError>;
    /// Shows a native message and returns the index of the button pressed.
    fn message(&self, spec: MessageSpec) -> Result<usize, BridgeError>;
    /// Sends an event to every window of the app.
    fn emit(&self, name: &str, payload: Value);
    /// Quits and starts the app again (so a downloaded update is installed at launch).
    fn restart(&self) -> Result<(), BridgeError>;

    // The desktop tier. A `Ui` without these says so.

    /// Asks whether `app_name` may use `perm` (a native alert naming the app).
    fn ask_permission(&self, _app_name: &str, _perm: Permission) -> Result<bool, BridgeError> {
        Err(no_window())
    }
    /// The open panel. `None` when the person cancelled.
    fn pick_files(&self, _spec: OpenSpec) -> Result<Option<Vec<PathBuf>>, BridgeError> {
        Err(no_window())
    }
    /// The save panel. `None` when the person cancelled.
    fn pick_save(&self, _spec: SaveSpec) -> Result<Option<PathBuf>, BridgeError> {
        Err(no_window())
    }
    /// Sets the app's own menus (merged into the standard ones).
    fn set_menus(&self, _menus: Vec<AppMenu>) -> Result<(), BridgeError> {
        Err(no_window())
    }
    /// Shows a context menu; the id of the clicked item, or `None`. `at` is in the page's
    /// coordinates (CSS pixels from the top left).
    fn popup_menu(&self, _items: Vec<MenuNode>, _at: Option<(f64, f64)>) -> Result<Option<String>, BridgeError> {
        Err(no_window())
    }
    /// Shows a file in Finder.
    fn reveal(&self, _path: &Path) -> Result<(), BridgeError> {
        Err(no_window())
    }
    fn minimize(&self) -> Result<(), BridgeError> {
        Err(no_window())
    }
    fn toggle_maximize(&self) -> Result<(), BridgeError> {
        Err(no_window())
    }
    /// A system notification; `false` where they cannot be shown.
    fn notify(&self, _n: &Notification) -> Result<bool, BridgeError> {
        Err(BridgeError::failed("Notifications are not available here."))
    }
}

fn no_window() -> BridgeError {
    BridgeError::failed("There is no window to do this from.")
}

/// The `Ui` of a context that has no window (tests that do not need one).
pub struct NoUi;

impl Ui for NoUi {
    fn open_window(&self, _: OpenWindow) -> BridgeResult {
        Err(BridgeError::failed("There is no window to open this from."))
    }
    fn close_window(&self) -> Result<(), BridgeError> {
        Err(BridgeError::failed("There is no window to close."))
    }
    fn open_external(&self, _: &str) -> Result<(), BridgeError> {
        Err(BridgeError::failed("There is no window to open this from."))
    }
    fn message(&self, _: MessageSpec) -> Result<usize, BridgeError> {
        Err(BridgeError::failed("There is no window to show this in."))
    }
    fn emit(&self, _: &str, _: Value) {}
    fn restart(&self) -> Result<(), BridgeError> {
        Err(BridgeError::failed("There is no window to restart from."))
    }
}

/// One installed app, as the bridge sees it.
#[derive(Clone)]
pub struct AppContext {
    pub manifest: Manifest,
    pub app_key: String,
    /// `home/data/<id>/`: `store.json`, `windows.json`.
    pub data_dir: PathBuf,
    /// For updates; `None` where the app is not in an install store.
    pub store: Option<Store>,
    /// Running under `pane dev`.
    pub dev: bool,
    pub ui: Arc<dyn Ui>,
    /// One prompt at a time per app, shared by the app's windows.
    pub gate: Arc<PermissionGate>,
    /// The files this app's person picked (dialogs, drops), by handle.
    pub handles: Arc<FileHandles>,
}

impl AppContext {
    pub fn new(manifest: Manifest, app_key: impl Into<String>, data_dir: impl Into<PathBuf>) -> AppContext {
        AppContext { manifest, app_key: app_key.into(), data_dir: data_dir.into(), store: None, dev: false, ui: Arc::new(NoUi), gate: Arc::default(), handles: Arc::default() }
    }

    pub fn with_store(mut self, store: Store) -> AppContext {
        self.store = Some(store);
        self
    }

    pub fn with_ui(mut self, ui: Arc<dyn Ui>) -> AppContext {
        self.ui = ui;
        self
    }

    pub fn with_dev(mut self, dev: bool) -> AppContext {
        self.dev = dev;
        self
    }

    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    pub fn origin(&self) -> String {
        pane_core::app_origin(&self.app_key)
    }
}

// ---- argument checks ----

/// At least `min` and at most `max` arguments; `usage` names the call in the message.
pub(crate) fn arity(args: &[Value], min: usize, max: usize, usage: &str) -> Result<(), BridgeError> {
    if args.len() < min || args.len() > max {
        return Err(BridgeError::invalid(format!("Use {usage}.")));
    }
    Ok(())
}

pub(crate) fn string_arg<'a>(args: &'a [Value], i: usize, what: &str, max: usize) -> Result<&'a str, BridgeError> {
    match args.get(i) {
        Some(Value::String(s)) if s.chars().count() <= max => Ok(s),
        Some(Value::String(_)) => Err(BridgeError::invalid(format!("{what} is too long (up to {max} characters)."))),
        _ => Err(BridgeError::invalid(format!("{what} must be text."))),
    }
}

/// `null` or missing is `None`; anything else must be an object.
pub(crate) fn options_arg(args: &[Value], i: usize, what: &str) -> Result<Option<serde_json::Map<String, Value>>, BridgeError> {
    match args.get(i) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(m)) => Ok(Some(m.clone())),
        Some(_) => Err(BridgeError::invalid(format!("{what} must be an object."))),
    }
}

pub(crate) fn opt_string(m: &serde_json::Map<String, Value>, key: &str, max: usize) -> Result<Option<String>, BridgeError> {
    match m.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.chars().count() <= max => Ok(Some(s.clone())),
        Some(Value::String(_)) => Err(BridgeError::invalid(format!("\"{key}\" is too long (up to {max} characters)."))),
        Some(_) => Err(BridgeError::invalid(format!("\"{key}\" must be text."))),
    }
}

/// Does one call. Safe on any thread.
pub fn dispatch(app: &AppContext, call: Call) -> BridgeResult {
    let a = call.args.as_slice();
    match call.method.as_str() {
        "window.open" => window::open(app, a),
        "window.close" => window::close(app, a),
        "store.get" => store::get(app, a),
        "store.set" => store::set(app, a),
        "store.delete" => store::delete(app, a),
        "store.keys" => store::keys(app, a),
        "store.all" => store::all(app, a),
        "secrets.get" => secrets::get(app, a),
        "secrets.set" => secrets::set(app, a),
        "secrets.delete" => secrets::delete(app, a),
        "openExternal" => external::open(app, a),
        // Delivery of links and files the system opened the app with comes with Task 10;
        // until then nothing is waiting.
        "onOpen" => arity(a, 0, 0, "onOpen()").map(|_| json!([])),
        "updates.check" => updates::check(app, a),
        "updates.download" => updates::download(app, a),
        "updates.restartToUpdate" => updates::restart_to_update(app, a),
        "dialog.confirm" => dialog::confirm(app, a),
        "dialog.message" => dialog::message(app, a),
        "dialog.open" => dialog::open(app, a),
        "dialog.save" => dialog::save(app, a),
        "fs.read" => fs_handles::read(app, a),
        "fs.write" => fs_handles::write(app, a),
        "shell.showItemInFolder" => shell::show_item_in_folder(app, a),
        "menu.set" => menus::set(app, a),
        "menu.popup" => menus::popup(app, a),
        "notify" => notify::notify(app, a),
        "window.minimize" => window::minimize(app, a),
        "window.toggleMaximize" => window::toggle_maximize(app, a),
        // Used by the page's own wrappers (geolocation): asks for consent, answers true.
        "permission.require" => permissions::require_call(app, a),
        other => Err(BridgeError::invalid(format!("Unknown method \"{}\".", other.chars().take(100).collect::<String>()))),
    }
}

// ---- wire ----

/// Largest message the host reads from a page.
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
/// `fs.write` may carry up to 100 MB of data (as base64 text, a third more).
pub const MAX_WRITE_MESSAGE_BYTES: usize = 140 * 1024 * 1024;
/// Ids stay below 2^53, so they survive a round trip through JavaScript numbers.
const MAX_ID: u64 = (1 << 53) - 1;

/// The `id` of a message that starts `{"id":<digits>` (nothing else is read, so this is cheap
/// even for a huge body).
fn leading_id(body: &str) -> Option<u64> {
    let rest = body.trim_start().strip_prefix('{')?.trim_start().strip_prefix("\"id\"")?.trim_start().strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).take(17).collect();
    digits.parse::<u64>().ok().filter(|id| *id <= MAX_ID)
}

/// Reads one posted message. `Err((id, error))` carries the id when it could be read, so the
/// page's promise can be rejected; with no id the message is dropped.
pub fn parse_call(body: &str) -> Result<Call, (Option<u64>, BridgeError)> {
    // The page always writes `id` first, so a message that is too large or cannot be parsed
    // (serde_json stops at 128 levels of nesting) can still be answered: the call's promise
    // must settle, not hang.
    let unparsable = |why: &str| (leading_id(body), BridgeError::invalid(why));
    let too_large = || unparsable("The message is too large (over 4 MB).");
    // Only a write is let through beyond 4 MB, and that is checked again once the method is known.
    let is_write = body.as_bytes().iter().take(120).copied().collect::<Vec<u8>>().windows(18).any(|w| w == b"\"method\":\"fs.write");
    if body.len() > if is_write { MAX_WRITE_MESSAGE_BYTES } else { MAX_MESSAGE_BYTES } {
        return Err(too_large());
    }
    let v: Value = serde_json::from_str(body)
        .map_err(|_| unparsable("The message could not be read: it is not JSON, or its values are nested more than 128 levels deep."))?;
    let Value::Object(mut m) = v else {
        return Err((None, BridgeError::invalid("The message must be an object.")));
    };
    let id = match m.get("id").and_then(Value::as_u64) {
        Some(id) if id <= MAX_ID => id,
        _ => return Err((None, BridgeError::invalid("The message has no valid id."))),
    };
    let method = match m.remove("method") {
        Some(Value::String(s)) if s.len() <= 100 => s,
        _ => return Err((Some(id), BridgeError::invalid("The message has no method."))),
    };
    if body.len() > MAX_MESSAGE_BYTES && method != "fs.write" {
        return Err((Some(id), BridgeError::invalid("The message is too large (over 4 MB).")));
    }
    let args = match m.remove("args") {
        Some(Value::Array(a)) => a,
        None => Vec::new(),
        _ => return Err((Some(id), BridgeError::invalid("\"args\" must be a list."))),
    };
    Ok(Call { id, method, args })
}

/// The script that settles the page's promise for `id`.
pub fn reply_script(id: u64, result: &BridgeResult) -> String {
    match result {
        Ok(v) => format!("window.__pane.resolve({id},{v})"),
        Err(e) => format!("window.__pane.reject({id},{})", json!({"code": e.code, "message": e.message})),
    }
}

/// The script that delivers an event.
/// (Windows without the bridge, such as the error page, ignore it.)
pub fn emit_script(name: &str, payload: &Value) -> String {
    format!("window.__pane&&window.__pane.emit({},{payload})", Value::String(name.to_string()))
}

/// True for a page at exactly `pane-app://<app_key>` (no user, no port): the only place
/// bridge messages are accepted from. `about:blank` and `about:srcdoc` frames, other apps
/// and web pages are not.
pub fn is_app_page(page_url: &str, app_key: &str) -> bool {
    url::Url::parse(page_url).is_ok_and(|u| crate::navigation::is_app_url(&u, app_key))
}

/// Runs calls off the main thread. `store.*` calls and `secrets.*` calls each run in order on
/// their own thread (a Keychain prompt cannot hold up the store); everything else gets a
/// thread of its own, so a dialog or a download never blocks other calls.
pub struct Runner {
    store_lane: Sender<Job>,
    secrets_lane: Sender<Job>,
    busy: Arc<AtomicUsize>,
}

type Job = Box<dyn FnOnce() + Send>;

const MAX_IN_FLIGHT: usize = 64;

fn lane() -> Sender<Job> {
    let (tx, rx) = channel::<Job>();
    thread::spawn(move || {
        for job in rx {
            job();
        }
    });
    tx
}

impl Default for Runner {
    fn default() -> Runner {
        Runner::new()
    }
}

impl Runner {
    pub fn new() -> Runner {
        Runner { store_lane: lane(), secrets_lane: lane(), busy: Arc::new(AtomicUsize::new(0)) }
    }

    /// Calls started and not yet answered.
    pub fn in_flight(&self) -> usize {
        self.busy.load(Ordering::SeqCst)
    }

    /// Runs `dispatch` and hands the result to `done` (on the worker thread).
    pub fn submit(&self, app: AppContext, call: Call, done: impl FnOnce(u64, BridgeResult) + Send + 'static) {
        if self.busy.fetch_add(1, Ordering::SeqCst) >= MAX_IN_FLIGHT {
            self.busy.fetch_sub(1, Ordering::SeqCst);
            done(call.id, Err(BridgeError::failed("Too many calls are waiting. Try again in a moment.")));
            return;
        }
        let busy = self.busy.clone();
        let id = call.id;
        let lane = if call.method.starts_with("store.") {
            Some(&self.store_lane)
        } else if call.method.starts_with("secrets.") {
            Some(&self.secrets_lane)
        } else {
            None
        };
        let job: Job = Box::new(move || {
            let result = dispatch(&app, call);
            busy.fetch_sub(1, Ordering::SeqCst);
            done(id, result);
        });
        match lane {
            Some(tx) => {
                let _ = tx.send(job);
            }
            None => {
                thread::spawn(job);
            }
        }
    }
}

/// The init script for an app's pages: `inject.js` with the app's origin and `pane.app`
/// filled in. It defines `window.pane` only where `location.origin` is that origin.
pub fn init_script(app: &AppContext) -> String {
    include_str!("inject.js")
        .replace("__PANE_ORIGIN__", &Value::String(app.origin()).to_string())
        .replace("__PANE_APP__", &app::info(app).to_string())
}
