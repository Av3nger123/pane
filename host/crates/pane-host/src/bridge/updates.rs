//! `pane.updates`: wraps pane-core's updates. `check` and `download` use the network, so
//! the runner calls them off the main thread. Progress and readiness arrive as events
//! (`pane:update-progress`, `pane:update-ready`). `restartToUpdate` relaunches the app so
//! the downloaded update is installed at launch.

use std::cell::Cell;
use std::fs;

use pane_core::store::Store;
use pane_core::updates;
use serde_json::{json, Value};

use super::{arity, AppContext, BridgeError, BridgeResult};

pub const PROGRESS_EVENT: &str = "pane:update-progress";
pub const READY_EVENT: &str = "pane:update-ready";

fn store(app: &AppContext) -> Result<&Store, BridgeError> {
    if app.dev {
        return Err(BridgeError::failed("Updates work in installed apps, not under pane dev."));
    }
    app.store
        .as_ref()
        .ok_or_else(|| BridgeError::failed("Updates work in installed apps, not in this copy."))
}

fn fail(e: updates::UpdateError) -> BridgeError {
    BridgeError::failed(e.to_string())
}

pub fn check(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 0, 0, "pane.updates.check()")?;
    let info = updates::check(store(app)?, app.id()).map_err(fail)?;
    Ok(json!({ "available": info.available, "version": info.version, "notes": info.notes }))
}

/// The version recorded for the staged update (`staged.json`).
fn staged_version(store: &Store, id: &str) -> Option<String> {
    let text = fs::read_to_string(store.home().join("apps").join(id).join("staged.json")).ok()?;
    serde_json::from_str::<Value>(&text).ok()?.get("version")?.as_str().map(str::to_string)
}

pub fn download(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 0, 0, "pane.updates.download()")?;
    let store = store(app)?;
    // Events only when the bar moves by a percent.
    let last = Cell::new(-1.0_f64);
    updates::download(store, app.id(), |fraction| {
        let f = fraction.clamp(0.0, 1.0);
        if f >= 1.0 || f - last.get() >= 0.01 {
            last.set(f);
            app.ui.emit(PROGRESS_EVENT, json!(f));
        }
    })
    .map_err(fail)?;
    let version = staged_version(store, app.id()).ok_or_else(|| BridgeError::failed("The update was downloaded but could not be read back."))?;
    app.ui.emit(READY_EVENT, json!({ "version": version }));
    Ok(json!({ "version": version }))
}

pub fn restart_to_update(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 0, 0, "pane.updates.restartToUpdate()")?;
    let store = store(app)?;
    if !store.home().join("apps").join(app.id()).join("staged").is_dir() {
        return Err(BridgeError::failed("There is no downloaded update to install."));
    }
    app.ui.restart()?;
    Ok(Value::Null)
}

/// The command line that waits for process `pid` to exit and then starts `exe` again with
/// `args`: `sh -c '<wait>; exec "$@"' sh <pid> <exe> <args...>`. Waiting first means the new
/// process installs the staged update and prunes old versions with nothing still running them.
pub fn relaunch_command(pid: u32, exe: &str, args: &[String]) -> Vec<String> {
    let mut cmd = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        "pid=$1; shift; while kill -0 \"$pid\" 2>/dev/null; do sleep 0.1; done; exec \"$@\"".to_string(),
        "sh".to_string(),
        pid.to_string(),
        exe.to_string(),
    ];
    cmd.extend(args.iter().cloned());
    cmd
}
