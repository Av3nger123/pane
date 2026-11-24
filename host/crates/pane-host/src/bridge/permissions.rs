//! `require()`: the one gate every desktop method goes through.
//!
//! A permission must be declared in the app's manifest. For `notifications`, `camera`,
//! `microphone`, `geolocation` and `files` the person must also have said yes, once, in a
//! native alert that names the app; the answer is kept in `data/<id>/permissions.json`
//! (a flat `{"camera": true, "files": false}`; Task 10's app list revokes by editing it).
//! `clipboard` needs the declaration only.
//!
//! One prompt per app at a time: callers wait for the gate, then read the answer the first
//! caller stored, so concurrent calls for the same permission share one answer. A damaged
//! file is an error, never a grant.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

pub use pane_core::manifest::Permission;

use super::{AppContext, BridgeError};

const FILE: &str = "permissions.json";

/// The word the manifest and `permissions.json` use.
pub fn name(perm: Permission) -> &'static str {
    match perm {
        Permission::Notifications => "notifications",
        Permission::Camera => "camera",
        Permission::Microphone => "microphone",
        Permission::Clipboard => "clipboard",
        Permission::Geolocation => "geolocation",
        Permission::Files => "files",
    }
}

/// What the alert says the app wants to do: "*Acme* wants to <this>."
pub fn wants_to(perm: Permission) -> &'static str {
    match perm {
        Permission::Notifications => "show notifications",
        Permission::Camera => "use the camera",
        Permission::Microphone => "use the microphone",
        Permission::Clipboard => "read the clipboard",
        Permission::Geolocation => "use your location",
        Permission::Files => "open and save files you choose",
    }
}

/// Does `perm` need the person's yes, besides being declared?
pub fn needs_consent(perm: Permission) -> bool {
    !matches!(perm, Permission::Clipboard)
}

/// The alert's text.
pub fn prompt_text(app_name: &str, perm: Permission) -> (String, String) {
    (format!("\u{201c}{app_name}\u{201d} wants to {}", wants_to(perm)), "You can change this later in Pane.".to_string())
}

/// Held per app (shared by its windows) so only one prompt is open at a time.
#[derive(Default)]
pub struct PermissionGate {
    prompt: Mutex<()>,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn file(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// The saved answers. Missing file: none yet. Anything unreadable or of the wrong shape:
/// an error, so a damaged file can never read as a grant.
fn read_all(app: &AppContext) -> Result<BTreeMap<String, bool>, BridgeError> {
    let damaged = || {
        BridgeError::failed(format!(
            "The saved permissions of {} could not be read, so none are granted. Remove {} to be asked again.",
            app.manifest.name,
            file(&app.data_dir).display()
        ))
    };
    let bytes = match fs::read(file(&app.data_dir)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(_) => return Err(damaged()),
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| damaged())?;
    let serde_json::Value::Object(map) = value else { return Err(damaged()) };
    map.into_iter().map(|(k, v)| v.as_bool().map(|b| (k, b)).ok_or_else(damaged)).collect()
}

/// Write-to-temp, flush, rename: a crash leaves the old file or the new one.
fn write_all(app: &AppContext, all: &BTreeMap<String, bool>) -> Result<(), BridgeError> {
    let failed = |e: std::io::Error| BridgeError::failed(format!("Could not save the permission: {e}"));
    fs::create_dir_all(&app.data_dir).map_err(failed)?;
    let tmp = app.data_dir.join(format!("{FILE}.{}.{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let result = (|| {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(all).map_err(std::io::Error::other)?)?;
        f.sync_all()?;
        fs::rename(&tmp, file(&app.data_dir))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(failed)
}

fn refused(app: &AppContext, why: &str) -> BridgeError {
    BridgeError::permission(format!("{} {why}", app.manifest.name))
}

/// The saved answer, without asking. `Ok(None)` when the person was not asked yet.
/// Declaration is checked here too, so this is safe to call from the media-capture hook.
pub fn saved(app: &AppContext, perm: Permission) -> Result<Option<bool>, BridgeError> {
    if !app.manifest.permissions.contains(&perm) {
        return Err(refused(
            app,
            &format!("did not ask to {}. Add \"{}\" to \"permissions\" in pane.json.", wants_to(perm), name(perm)),
        ));
    }
    if !needs_consent(perm) {
        return Ok(Some(true));
    }
    Ok(read_all(app)?.get(name(perm)).copied())
}

fn decided(app: &AppContext, perm: Permission, answer: bool) -> Result<(), BridgeError> {
    if answer {
        Ok(())
    } else {
        Err(refused(app, &format!("was not allowed to {}. You can change this in Pane.", wants_to(perm))))
    }
}

/// Lets the call through, or says why not (`permission`, or `failed` when the saved answers
/// are damaged or the prompt could not be shown).
pub fn require(app: &AppContext, perm: Permission) -> Result<(), BridgeError> {
    if let Some(answer) = saved(app, perm)? {
        return decided(app, perm, answer);
    }
    // Not asked yet. One prompt at a time; whoever waited reads the first caller's answer.
    let _turn = app.gate.prompt.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(answer) = saved(app, perm)? {
        return decided(app, perm, answer);
    }
    let answer = ask(app, perm)?;
    let mut all = read_all(app)?;
    all.insert(name(perm).to_string(), answer);
    write_all(app, &all)?;
    decided(app, perm, answer)
}

fn ask(app: &AppContext, perm: Permission) -> Result<bool, BridgeError> {
    #[cfg(debug_assertions)]
    if let Some(answer) = super::test_answers::for_app(app).and_then(|a| a.permission(name(perm))) {
        return Ok(answer);
    }
    app.ui.ask_permission(&app.manifest.name, perm)
}

/// `permission.require(name)`: for the permissions the system asks the page about itself
/// (geolocation here; the page wraps `navigator.geolocation`). Camera and microphone are
/// answered by the host when the page starts capturing.
pub fn require_call(app: &AppContext, args: &[serde_json::Value]) -> super::BridgeResult {
    super::arity(args, 1, 1, "permission.require(name)")?;
    let perm = match args[0].as_str() {
        Some("geolocation") => Permission::Geolocation,
        Some("camera") => Permission::Camera,
        Some("microphone") => Permission::Microphone,
        _ => return Err(BridgeError::invalid("Only geolocation, camera and microphone are asked for this way.")),
    };
    require(app, perm)?;
    Ok(serde_json::Value::Bool(true))
}
