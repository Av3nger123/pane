//! `publishers.json`: who owns each app id on this computer, bound to a domain.
//! `{ "<id>": { "key": "<sha256 hex>", "domain": "...", "name": "...", "since": "<iso>" } }`
//!
//! Mirrors `src/packaging/publishers.js`: only a missing file means "nothing recorded";
//! a damaged file stops the install, because treating it as empty would forget every owner.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublisherRecord {
    pub key: String,
    pub domain: String,
    pub name: String,
    pub since: String,
}

#[derive(Debug, thiserror::Error)]
pub enum PublishersError {
    #[error("{path} is damaged, so Pane cannot tell who owns each app. Fix or remove it, then try again.")]
    Damaged { path: String },
    #[error("Could not read {path}: {reason}")]
    Unreadable { path: String, reason: String },
    #[error("Could not write {path}: {reason}")]
    Unwritable { path: String, reason: String },
}

pub struct Publishers {
    file: PathBuf,
}

impl Publishers {
    pub fn at(home: &Path) -> Publishers {
        Publishers { file: home.join("publishers.json") }
    }

    pub fn read_all(&self) -> Result<BTreeMap<String, PublisherRecord>, PublishersError> {
        let path = self.file.display().to_string();
        let text = match fs::read_to_string(&self.file) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(PublishersError::Unreadable { path, reason: e.to_string() }),
        };
        serde_json::from_str(&text).map_err(|_| PublishersError::Damaged { path })
    }

    pub fn get(&self, id: &str) -> Result<Option<PublisherRecord>, PublishersError> {
        Ok(self.read_all()?.remove(id))
    }

    /// Records (or replaces, on key rotation) the publisher of `id`.
    pub fn set(&self, id: &str, record: PublisherRecord) -> Result<(), PublishersError> {
        let mut all = self.read_all()?;
        all.insert(id.to_string(), record);
        self.write_all(&all)
    }

    pub fn forget(&self, id: &str) -> Result<(), PublishersError> {
        let mut all = self.read_all()?;
        if all.remove(id).is_some() {
            self.write_all(&all)?;
        }
        Ok(())
    }

    fn write_all(&self, all: &BTreeMap<String, PublisherRecord>) -> Result<(), PublishersError> {
        let fail = |e: io::Error| PublishersError::Unwritable { path: self.file.display().to_string(), reason: e.to_string() };
        if let Some(dir) = self.file.parent() {
            fs::create_dir_all(dir).map_err(fail)?;
        }
        let tmp = self.file.with_extension(format!("json.{}.tmp", std::process::id()));
        let mut body = serde_json::to_string_pretty(all).expect("records serialise");
        body.push('\n');
        let mut f = fs::File::create(&tmp).map_err(fail)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(fs::Permissions::from_mode(0o600)).map_err(fail)?;
        }
        f.write_all(body.as_bytes()).map_err(fail)?;
        drop(f);
        fs::rename(&tmp, &self.file).map_err(fail)
    }
}

/// Now, as `YYYY-MM-DDTHH:MM:SSZ` (UTC).
pub fn now_iso() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}
