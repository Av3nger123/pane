//! `pane.store`: small JSON settings in `data/<id>/store.json`, up to 1 MB.
//!
//! The file is one JSON object. Writes go to a temporary file in the same folder and are
//! renamed into place, so a crash leaves the old or the new file. A file that cannot be read
//! as an object is never replaced silently: calls fail and say where the file is.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Map, Value};

use super::{arity, string_arg, AppContext, BridgeError, BridgeResult};

pub const MAX_STORE_BYTES: usize = 1024 * 1024;
const FILE: &str = "store.json";

/// One read-change-write at a time, whatever the window or app.
static LOCK: Mutex<()> = Mutex::new(());
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn path(app: &AppContext) -> PathBuf {
    app.data_dir.join(FILE)
}

/// Letters, digits and `. _ : -`, 1 to 200 characters (as today's runtime).
fn check_key(args: &[Value], i: usize) -> Result<&str, BridgeError> {
    let key = string_arg(args, i, "The key", 1000)?;
    let ok = !key.is_empty() && key.len() <= 200 && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'));
    if !ok {
        return Err(BridgeError::invalid(format!(
            "\"{}\" is not a valid key. Use letters, digits and . _ : - (up to 200 characters).",
            key.chars().take(50).collect::<String>()
        )));
    }
    Ok(key)
}

fn damaged(file: &Path, why: &str) -> BridgeError {
    BridgeError::failed(format!(
        "The store file {} is damaged ({why}). Pane left it as it is. Fix or remove the file to use pane.store again.",
        file.display()
    ))
}

fn read(file: &Path) -> Result<Map<String, Value>, BridgeError> {
    let bytes = match fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(BridgeError::failed(format!("Could not read the store file {}: {e}", file.display()))),
    };
    if bytes.len() > MAX_STORE_BYTES {
        return Err(damaged(file, "it is larger than 1 MB"));
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(damaged(file, "it does not hold a JSON object")),
        Err(e) => Err(damaged(file, &e.to_string())),
    }
}

fn write(file: &Path, data: &Map<String, Value>) -> Result<(), BridgeError> {
    let text = serde_json::to_vec(data).map_err(|e| BridgeError::failed(format!("Could not save the store: {e}")))?;
    if text.len() > MAX_STORE_BYTES {
        return Err(BridgeError::failed(
            "pane.store is full (1 MB). Keep larger data on your server or in files the user picks.",
        ));
    }
    let io = |e: std::io::Error| BridgeError::failed(format!("Could not save the store file {}: {e}", file.display()));
    let dir = file.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir).map_err(io)?;
    let tmp = dir.join(format!("{FILE}.{}.{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&text)?;
        f.sync_all()?;
        fs::rename(&tmp, file)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(())
}

fn locked<T>(f: impl FnOnce() -> T) -> T {
    let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    f()
}

/// `null` when there is no such key, else `{"v": value}` (so a stored `null` can be told
/// from nothing at all).
pub fn get(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 1, 1, "pane.store.get(key)")?;
    let key = check_key(args, 0)?;
    locked(|| Ok(read(&path(app))?.get(key).map_or(Value::Null, |v| json!({ "v": v }))))
}

pub fn set(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 2, 2, "pane.store.set(key, value)")?;
    let key = check_key(args, 0)?.to_string();
    let value = args[1].clone();
    locked(|| {
        let file = path(app);
        let mut data = read(&file)?;
        data.insert(key, value);
        write(&file, &data)?;
        Ok(Value::Bool(true))
    })
}

pub fn delete(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 1, 1, "pane.store.delete(key)")?;
    let key = check_key(args, 0)?.to_string();
    locked(|| {
        let file = path(app);
        let mut data = read(&file)?;
        if data.remove(&key).is_some() {
            write(&file, &data)?;
        }
        Ok(Value::Bool(true))
    })
}

pub fn keys(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 0, 0, "pane.store.keys()")?;
    locked(|| {
        let mut keys: Vec<String> = read(&path(app))?.keys().cloned().collect();
        keys.sort();
        Ok(json!(keys))
    })
}

pub fn all(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 0, 0, "pane.store.all()")?;
    locked(|| {
        let sorted: BTreeMap<String, Value> = read(&path(app))?.into_iter().collect();
        Ok(json!(sorted))
    })
}
