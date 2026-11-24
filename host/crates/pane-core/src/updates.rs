//! App updates: check `latest.json`, download, verify, stage, and apply at the next launch.
//!
//! Flow: [`check`] reads the app's `updates` address (a `latest.json`); [`download`] fetches
//! the bundle it names to `home/tmp/`, checks the sha256 when one is given, runs
//! `Store::inspect` (signature, domain binding, newer version) and stages the unpacked bundle
//! at `home/apps/<id>/staged/`; [`apply_staged`] runs at launch, re-checks locally (no
//! network) and installs through the Store. Anything that fails leaves the installed app and
//! any previously staged update as they were.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use url::Url;

use crate::net;
use crate::publishers::Publishers;
use crate::store::{InstalledApp, Store, StoreError};
use crate::update_file::{parse_update_file, UpdateFile};
use crate::version;

/// Largest `latest.json` we read.
const MAX_UPDATE_FILE_BYTES: usize = 64 * 1024;
/// Largest bundle download (compressed). The archive layer separately caps what it unpacks.
pub const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
/// At most one check per app per this many seconds.
pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("{0} is not installed.")]
    NotInstalled(String),
    #[error("{0} has no update address (\"updates\" in its pane.json).")]
    NoUpdateAddress(String),
    #[error("{0}")]
    Net(String),
    #[error("{0}")]
    BadUpdateFile(String),
    #[error("The download does not match its update file (sha256). Try again later.")]
    HashMismatch,
    #[error("This update is for {found}, not {expected}. It was refused.")]
    WrongApp { expected: String, found: String },
    #[error("The update file promised {promised} but the download is {found}. It was refused.")]
    VersionMismatch { promised: String, found: String },
    #[error("{0} is up to date.")]
    UpToDate(String),
    #[error("The staged update is signed with a key that was never checked against the publisher's domain. It was dropped.")]
    StagedKeyUnchecked,
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("Could not use the Pane folder: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub available: bool,
    pub version: String,
    pub notes: Option<String>,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique(prefix: &str) -> String {
    format!("{prefix}-{}-{}", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Seconds since the Unix epoch, for callers that want "now".
pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn app_dir(store: &Store, id: &str) -> PathBuf {
    store.home().join("apps").join(id)
}

fn installed(store: &Store, id: &str) -> Result<InstalledApp, UpdateError> {
    store.get(id).ok_or_else(|| UpdateError::NotInstalled(id.to_string()))
}

fn read_update_file(store: &Store, app: &InstalledApp) -> Result<UpdateFile, UpdateError> {
    let name = &app.manifest.name;
    let addr: &Url = app.manifest.updates.as_ref().ok_or_else(|| UpdateError::NoUpdateAddress(name.clone()))?;
    let bytes = net::fetch_with(addr, MAX_UPDATE_FILE_BYTES, store.localhost_allowed())
        .map_err(|e| UpdateError::Net(format!("Could not read {name}'s update file at {addr}: {e}")))?;
    let text = String::from_utf8_lossy(&bytes);
    parse_update_file(&text).map_err(|e| UpdateError::BadUpdateFile(format!("{name}'s update file at {addr} is not usable. {e}")))
}

fn is_newer(offered: &str, have: &version::Version) -> bool {
    // parse_update_file already checked `offered` parses.
    version::parse(offered).is_some_and(|v| version::compare(&v, have) == std::cmp::Ordering::Greater)
}

/// Reads the app's update file and says whether it names a newer version.
pub fn check(store: &Store, id: &str) -> Result<UpdateInfo, UpdateError> {
    let app = installed(store, id)?;
    let file = read_update_file(store, &app)?;
    Ok(UpdateInfo {
        available: is_newer(&file.version, &app.manifest.version),
        version: file.version,
        notes: file.notes,
    })
}

/// Removes a path when dropped (downloads in `home/tmp`).
struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Downloads the update `latest.json` names, verifies it, and stages it. Replaces an earlier
/// staged update only after the new one passed every check.
pub fn download(store: &Store, id: &str, progress: impl Fn(f64)) -> Result<(), UpdateError> {
    let app = installed(store, id)?;
    let file = read_update_file(store, &app)?;
    if !is_newer(&file.version, &app.manifest.version) {
        return Err(UpdateError::UpToDate(app.manifest.name.clone()));
    }

    let tmp_root = store.home().join("tmp");
    fs::create_dir_all(&tmp_root)?;
    let dl = tmp_root.join(format!("{}.paneapp", unique("dl")));
    let _guard = Cleanup(dl.clone());
    let sha = net::download_to_file(&file.url, &dl, MAX_DOWNLOAD_BYTES, store.localhost_allowed(), &progress)
        .map_err(|e| UpdateError::Net(format!("Could not download {} {}: {e}", app.manifest.name, file.version)))?;
    if let Some(want) = &file.sha256 {
        if *want != sha {
            return Err(UpdateError::HashMismatch);
        }
    }

    let pending = store.inspect(&dl)?;
    if pending.manifest.id != id {
        let found = pending.manifest.id.clone();
        store.discard(pending);
        return Err(UpdateError::WrongApp { expected: id.to_string(), found });
    }
    if pending.manifest.version.to_string() != version::parse(&file.version).map(|v| v.to_string()).unwrap_or_default() {
        let found = pending.manifest.version.to_string();
        store.discard(pending);
        return Err(UpdateError::VersionMismatch { promised: file.version, found });
    }
    let key = pending.signer.key_sha256_hex.clone();
    let version = pending.manifest.version.to_string();
    let dir = pending.dir.clone();
    if let Err(e) = stage(store, id, &dir, &key, &version) {
        let _ = fs::remove_dir_all(&dir);
        return Err(e);
    }
    Ok(())
}

fn staged_marker(store: &Store, id: &str) -> PathBuf {
    app_dir(store, id).join("staged.json")
}

/// Puts the unpacked bundle at `staged/`: rename in, set the old one aside, rename into
/// place, then drop the old one. A crash leaves either the old or the new staged update.
fn stage(store: &Store, id: &str, unpacked: &Path, key: &str, version: &str) -> Result<(), UpdateError> {
    let dir = app_dir(store, id);
    fs::create_dir_all(&dir)?;
    let incoming = dir.join(unique("staged.new"));
    fs::rename(unpacked, &incoming)?;
    let staged = dir.join("staged");
    let mut old = None;
    if staged.exists() {
        let aside = dir.join(unique("staged.old"));
        if let Err(e) = fs::rename(&staged, &aside) {
            let _ = fs::remove_dir_all(&incoming);
            return Err(e.into());
        }
        old = Some(aside);
    }
    if let Err(e) = fs::rename(&incoming, &staged) {
        if let Some(o) = &old {
            let _ = fs::rename(o, &staged);
        }
        let _ = fs::remove_dir_all(&incoming);
        return Err(e.into());
    }
    if let Some(o) = old {
        let _ = fs::remove_dir_all(o);
    }
    // Which key `inspect` checked against the domain, so launch can tell a swapped bundle.
    let marker = staged_marker(store, id);
    let tmp = dir.join(unique("staged.json.tmp"));
    fs::write(&tmp, serde_json::json!({"key": key, "version": version}).to_string())?;
    fs::rename(&tmp, &marker)?;
    Ok(())
}

fn drop_staged(store: &Store, id: &str) {
    let _ = fs::remove_dir_all(app_dir(store, id).join("staged"));
    let _ = fs::remove_file(staged_marker(store, id));
}

/// Called at app launch, no network: installs a staged update if it is still a valid newer
/// install for this app. `Ok(false)` when nothing is staged. A staged update that no longer
/// passes is dropped and reported as an error; a problem with the Pane folder itself (or an
/// unreadable `current`) keeps it for the next launch.
pub fn apply_staged(store: &Store, id: &str) -> Result<bool, UpdateError> {
    let staged = app_dir(store, id).join("staged");
    // symlink_metadata: a symlinked `staged` is not a staged update.
    if !fs::symlink_metadata(&staged).map(|m| m.is_dir()).unwrap_or(false) {
        return Ok(false);
    }
    match apply(store, id, &staged) {
        Ok(()) => {
            let _ = fs::remove_file(staged_marker(store, id));
            Ok(true)
        }
        Err(e) => {
            let keep = matches!(&e, UpdateError::Io(_) | UpdateError::Store(StoreError::Io(_) | StoreError::CurrentUnreadable { .. }));
            if !keep {
                drop_staged(store, id);
            }
            Err(e)
        }
    }
}

fn apply(store: &Store, id: &str, staged: &Path) -> Result<(), UpdateError> {
    let pending = store.pending_from_dir(staged)?;
    if pending.manifest.id != id {
        return Err(UpdateError::WrongApp { expected: id.to_string(), found: pending.manifest.id });
    }
    // The recorded key is fine. Any other key (a rotation) must be the one inspect checked
    // against the domain when staging.
    if let Some(rec) = Publishers::at(store.home()).get(id).map_err(StoreError::from)? {
        if rec.key != pending.signer.key_sha256_hex {
            let checked = fs::read_to_string(staged_marker(store, id))
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| v["key"].as_str().map(str::to_string));
            if checked.as_deref() != Some(pending.signer.key_sha256_hex.as_str()) {
                return Err(UpdateError::StagedKeyUnchecked);
            }
        }
    }
    store.install(pending)?;
    Ok(())
}

// ---- the daily gate ----

fn state_path(store: &Store) -> PathBuf {
    store.home().join("update-state.json")
}

/// id -> unix seconds of the last check that ran. A missing or damaged file is an empty map.
fn read_state(store: &Store) -> BTreeMap<String, u64> {
    fs::read_to_string(state_path(store))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// True when this app has not been checked in the last 24 hours. A damaged state file, an
/// unknown app, or a last-check time in the future (clock moved back) all count as due.
pub fn due_for_check(store: &Store, id: &str, now: u64) -> bool {
    match read_state(store).get(id) {
        Some(&last) if last <= now => now - last >= CHECK_INTERVAL_SECS,
        _ => true,
    }
}

/// Records that a check ran at `now`. A damaged state file is replaced.
pub fn record_check(store: &Store, id: &str, now: u64) -> Result<(), UpdateError> {
    let mut state = read_state(store);
    state.insert(id.to_string(), now);
    fs::create_dir_all(store.home())?;
    let tmp = store.home().join(format!("{}.tmp", unique("update-state")));
    fs::write(&tmp, serde_json::to_string(&state).map_err(io::Error::other)?)?;
    fs::rename(&tmp, state_path(store))?;
    Ok(())
}

/// [`check`] when due, recording the time only if the check succeeded (a failed fetch is
/// retried at the next opportunity). `Ok(None)` when not due.
pub fn check_if_due(store: &Store, id: &str, now: u64) -> Result<Option<UpdateInfo>, UpdateError> {
    if !due_for_check(store, id, now) {
        return Ok(None);
    }
    let info = check(store, id)?;
    record_check(store, id, now)?;
    Ok(Some(info))
}
