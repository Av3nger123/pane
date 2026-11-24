//! `pane.window.open(path, {width, height, key})` and `pane.window.close()`.
//!
//! Only paths on the app's own origin open; the window itself is made by the host on the
//! main thread. Windows opened with a `key` remember their bounds in
//! `data/<id>/windows.json`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::{arity, opt_string, options_arg, string_arg, AppContext, BridgeError, BridgeResult};
use crate::navigation::is_app_url;

/// A checked request to open a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindow {
    /// Full `pane-app://<key>/...` URL, with any query and hash.
    pub url: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub key: Option<String>,
    pub title: Option<String>,
}

const MIN_SIDE: u64 = 100;
const MAX_SIDE: u64 = 10_000;

fn side(opts: &serde_json::Map<String, Value>, name: &str) -> Result<Option<u32>, BridgeError> {
    match opts.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_f64() {
            Some(n) if n.is_finite() && n >= MIN_SIDE as f64 && n <= MAX_SIDE as f64 => Ok(Some(n.round() as u32)),
            _ => Err(BridgeError::invalid(format!("\"{name}\" must be a number from {MIN_SIDE} to {MAX_SIDE}."))),
        },
    }
}

/// A relative path on the app's own origin, as a full URL. Anything with a scheme, a host
/// (`//x`) or a backslash is refused.
pub fn own_url(app_key: &str, path: &str) -> Result<String, BridgeError> {
    let refuse = || BridgeError::invalid("pane.window.open opens pages of this app only: use a path like \"settings.html\".");
    if path.is_empty() || path.starts_with("//") || path.contains('\\') || path.chars().any(char::is_control) {
        return Err(refuse());
    }
    if Url::parse(path).is_ok() {
        return Err(refuse());
    }
    let base = Url::parse(&format!("pane-app://{app_key}/")).map_err(|_| refuse())?;
    let url = base.join(path).map_err(|_| refuse())?;
    if !is_app_url(&url, app_key) {
        return Err(refuse());
    }
    Ok(url.to_string())
}

pub fn open(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 1, 2, "pane.window.open(page, options)")?;
    let url = own_url(&app.app_key, string_arg(args, 0, "The page", 2000)?)?;
    let opts = options_arg(args, 1, "The options")?.unwrap_or_default();
    let key = match opt_string(&opts, "key", 100)? {
        Some(k) if !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-')) => Some(k),
        Some(_) => return Err(BridgeError::invalid("\"key\" may use letters, digits and . _ : - only.")),
        None => None,
    };
    let req = OpenWindow {
        url,
        width: side(&opts, "width")?,
        height: side(&opts, "height")?,
        key,
        title: opt_string(&opts, "title", 200)?,
    };
    app.ui.open_window(req)
}

pub fn close(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 0, 0, "pane.window.close()")?;
    app.ui.close_window()?;
    Ok(Value::Bool(true))
}

pub fn minimize(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 0, 0, "pane.window.minimize()")?;
    app.ui.minimize()?;
    Ok(Value::Bool(true))
}

pub fn toggle_maximize(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 0, 0, "pane.window.toggleMaximize()")?;
    app.ui.toggle_maximize()?;
    Ok(Value::Bool(true))
}

// ---- remembered bounds ----

/// Position and size in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

const FILE: &str = "windows.json";
static LOCK: Mutex<()> = Mutex::new(());
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

/// A missing or unreadable file means nothing is remembered (bounds are only a convenience).
fn read_all(data_dir: &Path) -> BTreeMap<String, Bounds> {
    fs::read(file(data_dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn saved_bounds(data_dir: &Path, key: &str) -> Option<Bounds> {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    read_all(data_dir).get(key).copied().filter(|b| {
        (MIN_SIDE..=MAX_SIDE).contains(&u64::from(b.width)) && (MIN_SIDE..=MAX_SIDE).contains(&u64::from(b.height))
    })
}

pub fn save_bounds(data_dir: &Path, key: &str, bounds: Bounds) -> std::io::Result<()> {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut all = read_all(data_dir);
    all.insert(key.to_string(), bounds);
    fs::create_dir_all(data_dir)?;
    let tmp = data_dir.join(format!("{FILE}.{}.{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec(&all).map_err(std::io::Error::other)?)?;
        f.sync_all()?;
        fs::rename(&tmp, file(data_dir))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
