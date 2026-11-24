//! File handles and `pane.fs`.
//!
//! Pages never see paths. A path becomes a handle only when the person picked it (the
//! open and save dialogs, a drop onto the window). A handle is 128 random bits from the
//! operating system, kept in a map that belongs to one app in one process: a handle from
//! another app, from an earlier run, or one the page made up is `invalid`.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Value};

use super::permissions::{require, Permission};
use super::{arity, options_arg, AppContext, BridgeError, BridgeResult};

/// Most a page can read or write in one call.
pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
const MAX_HANDLES: usize = 10_000;

/// What the page gets for a picked file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRef {
    pub handle: String,
    /// The file's name, without its folder.
    pub name: String,
}

impl FileRef {
    pub fn to_json(&self) -> Value {
        json!({ "handle": self.handle, "name": self.name })
    }
}

/// The handles one app has been given.
#[derive(Default)]
pub struct FileHandles {
    map: Mutex<HashMap<String, PathBuf>>,
}

fn new_id() -> Result<String, BridgeError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| BridgeError::failed("The system could not make a random number."))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl FileHandles {
    /// Makes a handle for a path the person picked. Only the dialogs and drops call this.
    pub fn grant(&self, path: PathBuf) -> Result<FileRef, BridgeError> {
        if !path.is_absolute() {
            return Err(BridgeError::failed("The system gave a file that has no full path."));
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let id = new_id()?;
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        if map.len() >= MAX_HANDLES {
            return Err(BridgeError::failed("Too many files are open in this app. Quit and open it again."));
        }
        map.insert(id.clone(), path);
        Ok(FileRef { handle: id, name })
    }

    /// The path behind a handle this app was given.
    pub fn resolve(&self, handle: &str) -> Result<PathBuf, BridgeError> {
        self.map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(handle)
            .cloned()
            .ok_or_else(|| BridgeError::invalid("That file handle is not valid. Files come from pane.dialog.open and pane.dialog.save."))
    }
}

/// The handle in a `{handle, name}` argument (the `name` is ignored: the page can write
/// anything there).
pub fn handle_arg(app: &AppContext, args: &[Value], i: usize) -> Result<PathBuf, BridgeError> {
    let bad = || BridgeError::invalid("Pass a file from pane.dialog.open or pane.dialog.save.");
    match args.get(i) {
        Some(Value::Object(m)) => match m.get("handle") {
            Some(Value::String(h)) if h.len() <= 64 => app.handles.resolve(h),
            _ => Err(bad()),
        },
        _ => Err(bad()),
    }
}

/// `fs.read(file, {as: "text" | "bytes"})`: text, or the bytes as base64 (the page turns
/// them into a Uint8Array).
pub fn read(app: &AppContext, args: &[Value]) -> BridgeResult {
    require(app, Permission::Files)?;
    arity(args, 1, 2, "pane.fs.read(file, options)")?;
    let path = handle_arg(app, args, 0)?;
    let as_bytes = match options_arg(args, 1, "The options")?.and_then(|o| o.get("as").cloned()) {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) if s == "text" => false,
        Some(Value::String(s)) if s == "bytes" => true,
        Some(_) => return Err(BridgeError::invalid("\"as\" must be \"text\" or \"bytes\".")),
    };
    let data = read_limited(&path, MAX_FILE_BYTES)?;
    if as_bytes {
        Ok(Value::String(STANDARD.encode(data)))
    } else {
        String::from_utf8(data)
            .map(Value::String)
            .map_err(|_| BridgeError::failed("That file is not text. Read it with { as: \"bytes\" }."))
    }
}

fn io_failed(what: &str, path: &Path, e: std::io::Error) -> BridgeError {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    BridgeError::failed(format!("Could not {what} {name}: {e}"))
}

/// Reads a whole file of at most `limit` bytes. The size is checked on the open file before
/// anything is read, and the read itself is bounded, so a file that grows meanwhile (or is
/// not a regular file) cannot fill memory.
pub fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, BridgeError> {
    let file = fs::File::open(path).map_err(|e| io_failed("open", path, e))?;
    let meta = file.metadata().map_err(|e| io_failed("read", path, e))?;
    if !meta.is_file() {
        return Err(BridgeError::failed("That is not a file."));
    }
    let too_big = || BridgeError::failed(format!("That file is over {} MB, which is the most Pane reads at once.", limit / (1024 * 1024)));
    if meta.len() > limit {
        return Err(too_big());
    }
    let mut data = Vec::with_capacity(meta.len() as usize);
    file.take(limit + 1).read_to_end(&mut data).map_err(|e| io_failed("read", path, e))?;
    if data.len() as u64 > limit {
        return Err(too_big());
    }
    Ok(data)
}

/// `fs.write(file, data)`: `data` is text, or `{"base64": "..."}` for bytes.
pub fn write(app: &AppContext, args: &[Value]) -> BridgeResult {
    require(app, Permission::Files)?;
    arity(args, 2, 2, "pane.fs.write(file, data)")?;
    let path = handle_arg(app, args, 0)?;
    let too_big = || BridgeError::failed(format!("That is over {} MB, which is the most Pane writes at once.", MAX_FILE_BYTES / (1024 * 1024)));
    let bytes: std::borrow::Cow<[u8]> = match &args[1] {
        Value::String(s) if s.len() as u64 > MAX_FILE_BYTES => return Err(too_big()),
        Value::String(s) => s.as_bytes().into(),
        Value::Object(m) => match m.get("base64") {
            Some(Value::String(b64)) => {
                // Four characters stand for three bytes: refuse before decoding.
                if (b64.len() as u64) / 4 * 3 > MAX_FILE_BYTES + 3 {
                    return Err(too_big());
                }
                let data = STANDARD.decode(b64).map_err(|_| BridgeError::invalid("The bytes are not valid base64."))?;
                if data.len() as u64 > MAX_FILE_BYTES {
                    return Err(too_big());
                }
                data.into()
            }
            _ => return Err(BridgeError::invalid("Write text or bytes (a Uint8Array).")),
        },
        _ => return Err(BridgeError::invalid("Write text or bytes (a Uint8Array).")),
    };
    write_atomic(&path, &bytes)?;
    Ok(Value::Bool(true))
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Replaces the file in one step: written beside it, flushed, renamed over it, keeping the
/// old file's permissions. A symlink is written through, not replaced. Where the folder
/// takes no new files (the file itself can be written), the file is written in place.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<(), BridgeError> {
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if target.is_dir() {
        return Err(BridgeError::failed("That is a folder, not a file."));
    }
    let Some(dir) = target.parent() else { return Err(BridgeError::failed("That file has no folder.")) };
    let tmp = dir.join(format!(".pane-write-{}-{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let staged = (|| {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        if let Ok(meta) = fs::metadata(&target) {
            let _ = fs::set_permissions(&tmp, meta.permissions());
        }
        fs::rename(&tmp, &target)
    })();
    match staged {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            if e.kind() == std::io::ErrorKind::PermissionDenied && target.exists() {
                let mut f = fs::OpenOptions::new().write(true).truncate(true).open(&target).map_err(|e| io_failed("write", &target, e))?;
                f.write_all(data).and_then(|_| f.sync_all()).map_err(|e| io_failed("write", &target, e))
            } else {
                Err(io_failed("write", &target, e))
            }
        }
    }
}
