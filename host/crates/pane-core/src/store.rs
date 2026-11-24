//! The install store: `home/apps/<id>/<version>/` bundles, a `current` pointer per app,
//! publishers bound to domains, and per-app data under `home/data/<id>/`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::app_key::app_key;
use crate::archive::{self, ArchiveError};
use crate::domain::{verify_publisher_with, DomainError};
use crate::manifest::{parse_manifest_opts, Manifest, ManifestError};
use crate::net;
use crate::publishers::{now_iso, PublisherRecord, Publishers, PublishersError};
use crate::signature::{verify_bundle, SignatureError, Signer, SIGNATURE_FILE};
use crate::version;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error("The app has no pane.json at its top level.")]
    NoManifest,
    #[error("pane.json is not valid: {}", .0.messages.join("; "))]
    Manifest(ManifestError),
    #[error(transparent)]
    Signature(#[from] SignatureError),
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error("{id} is installed from {installed}, and this copy says it is from {offered}. Nothing was installed. To replace it and delete its data, uninstall it with purge first.")]
    DomainChanged { id: String, installed: String, offered: String },
    #[error("{id} {offered} is not newer than the installed version {installed}.")]
    NotNewer { id: String, installed: String, offered: String },
    #[error("The installed version of {id} cannot be read (\"current\" says {text:?}). Nothing was changed.")]
    CurrentUnreadable { id: String, text: String },
    #[error(transparent)]
    PublishersDamaged(PublishersError),
    #[error("Could not use the Pane folder: {0}")]
    Io(#[from] io::Error),
}

impl From<PublishersError> for StoreError {
    fn from(e: PublishersError) -> Self {
        match e {
            PublishersError::Damaged { .. } => StoreError::PublishersDamaged(e),
            other => StoreError::Io(io::Error::other(other.to_string())),
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstalledApp {
    pub manifest: Manifest,
    pub app_key: String,
    pub dir: PathBuf,
    pub publisher_domain: String,
}

/// An archive that was unpacked into `home/tmp/` and passed every check.
#[derive(Debug)]
pub struct Pending {
    pub manifest: Manifest,
    pub signer: Signer,
    pub app_key: String,
    pub dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct Store {
    home: PathBuf,
    allow_localhost: bool,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn safe_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty() && b.len() <= 63 && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

impl Store {
    /// Honours `PANE_HOST_HOME`, and `PANE_HOST_ALLOW_LOCALHOST=1` for publisher checks.
    pub fn open() -> Result<Store, StoreError> {
        let home = crate::home::host_home().map_err(io::Error::other)?;
        Store::open_at(home)
    }

    pub fn open_at(home: PathBuf) -> Result<Store, StoreError> {
        Ok(Store { home, allow_localhost: net::allow_localhost_from_env() })
    }

    /// Dev and tests: verify publishers on `localhost:<port>` over plain http.
    pub fn allow_localhost(mut self, on: bool) -> Store {
        self.allow_localhost = on;
        self
    }

    pub fn localhost_allowed(&self) -> bool {
        self.allow_localhost
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    fn app_dir(&self, id: &str) -> PathBuf {
        self.home.join("apps").join(id)
    }

    /// Unpacks into `home/tmp/` and verifies everything. Writes nothing else; a refused
    /// archive leaves nothing behind.
    pub fn inspect(&self, paneapp: &Path) -> Result<Pending, StoreError> {
        let tmp_root = self.home.join("tmp");
        fs::create_dir_all(&tmp_root)?;
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = tmp_root.join(format!("unpack-{}-{n}", std::process::id()));
        let result = self.unpack_and_check(paneapp, &dir);
        if result.is_err() {
            let _ = fs::remove_dir_all(&dir);
        }
        result
    }

    fn unpack_and_check(&self, paneapp: &Path, dir: &Path) -> Result<Pending, StoreError> {
        archive::extract_tar_gz(paneapp, dir)?;
        let (manifest, signer) = self.read_and_verify(dir)?;
        let domain = manifest.publisher.domain.clone();
        // The domain must list this key now. A key that differs from the recorded one is a
        // rotation, allowed because the domain vouches for it.
        verify_publisher_with(&domain, &signer, &manifest.id, self.allow_localhost)?;
        self.check_newer(&manifest)?;
        let key = app_key(&domain, &manifest.id);
        Ok(Pending { manifest, signer, app_key: key, dir: dir.to_path_buf() })
    }

    /// Manifest, signature and the recorded-domain rule, all from local files.
    fn read_and_verify(&self, dir: &Path) -> Result<(Manifest, Signer), StoreError> {
        // Belt and braces: the signature file must be a plain file (extraction already
        // refuses links, but verify_bundle follows a link at this one path).
        if let Ok(meta) = fs::symlink_metadata(dir.join(SIGNATURE_FILE)) {
            if !meta.is_file() {
                return Err(ArchiveError::NotPlain(SIGNATURE_FILE.into()).into());
            }
        }
        let manifest_text = fs::read_to_string(dir.join("pane.json")).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => StoreError::NoManifest,
            _ => StoreError::Io(e),
        })?;
        let manifest = parse_manifest_opts(&manifest_text, false, self.allow_localhost).map_err(StoreError::Manifest)?;
        let signer = verify_bundle(dir, &manifest.id, &manifest.version.to_string())?;

        let domain = manifest.publisher.domain.clone();
        let known = Publishers::at(&self.home).get(&manifest.id)?;
        if let Some(k) = &known {
            if k.domain != domain {
                return Err(StoreError::DomainChanged {
                    id: manifest.id.clone(),
                    installed: k.domain.clone(),
                    offered: domain,
                });
            }
        }
        Ok((manifest, signer))
    }

    /// The version `current` points at. A missing `current` means nothing is installed; one
    /// that exists but is not a version is an error, so it can never read as "not installed".
    fn current_version(&self, id: &str) -> Result<Option<version::Version>, StoreError> {
        let text = match fs::read_to_string(self.app_dir(id).join("current")) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        match version::parse(&text) {
            Some(v) => Ok(Some(v)),
            None => Err(StoreError::CurrentUnreadable { id: id.to_string(), text: text.trim().to_string() }),
        }
    }

    fn check_newer(&self, m: &Manifest) -> Result<(), StoreError> {
        if let Some(have) = self.current_version(&m.id)? {
            if version::compare(&m.version, &have) != std::cmp::Ordering::Greater {
                return Err(StoreError::NotNewer { id: m.id.clone(), installed: have.to_string(), offered: m.version.to_string() });
            }
        }
        Ok(())
    }

    /// Local-only checks of an unpacked bundle that was verified earlier (a staged update at
    /// launch): signature, manifest, the recorded domain for this id, and strictly newer than
    /// `current`. No network. Whether the domain still lists the signing key was checked by
    /// `inspect` when the bundle was staged.
    pub(crate) fn pending_from_dir(&self, dir: &Path) -> Result<Pending, StoreError> {
        let (manifest, signer) = self.read_and_verify(dir)?;
        self.check_newer(&manifest)?;
        let key = app_key(&manifest.publisher.domain, &manifest.id);
        Ok(Pending { manifest, signer, app_key: key, dir: dir.to_path_buf() })
    }

    /// Moves the checked bundle into place. The previous version's folder is kept.
    pub fn install(&self, p: Pending) -> Result<InstalledApp, StoreError> {
        let id = p.manifest.id.clone();
        let ver = p.manifest.version.to_string();
        let domain = p.manifest.publisher.domain.clone();
        // State may have changed since inspect: check again, locally.
        let publishers = Publishers::at(&self.home);
        if let Some(k) = publishers.get(&id)? {
            if k.domain != domain {
                return Err(StoreError::DomainChanged { id, installed: k.domain, offered: domain });
            }
        }
        self.check_newer(&p.manifest)?;

        let app_dir = self.app_dir(&id);
        fs::create_dir_all(&app_dir)?;
        let target = app_dir.join(&ver);
        if target.exists() {
            // Left by an earlier install that did not finish; `current` does not point at it.
            fs::remove_dir_all(&target)?;
        }
        fs::rename(&p.dir, &target)?;

        let since = match publishers.get(&id)? {
            Some(old) if old.key == p.signer.key_sha256_hex => old.since,
            _ => now_iso(),
        };
        publishers.set(
            &id,
            PublisherRecord {
                key: p.signer.key_sha256_hex.clone(),
                domain: domain.clone(),
                name: p.manifest.publisher.name.clone(),
                since,
            },
        )?;
        let tmp = app_dir.join("current.tmp");
        fs::write(&tmp, format!("{ver}\n"))?;
        fs::rename(&tmp, app_dir.join("current"))?;
        Ok(InstalledApp { manifest: p.manifest, app_key: p.app_key, dir: target, publisher_domain: domain })
    }

    /// Throws away a pending unpack that will not be installed.
    pub fn discard(&self, p: Pending) {
        let _ = fs::remove_dir_all(p.dir);
    }

    pub fn get(&self, id: &str) -> Option<InstalledApp> {
        if !safe_id(id) {
            return None;
        }
        let ver = self.current_version(id).ok()??.to_string();
        let dir = self.app_dir(id).join(&ver);
        let manifest = parse_manifest_opts(&fs::read_to_string(dir.join("pane.json")).ok()?, false, self.allow_localhost).ok()?;
        if manifest.id != id {
            return None;
        }
        let domain = manifest.publisher.domain.clone();
        Some(InstalledApp { app_key: app_key(&domain, id), manifest, dir, publisher_domain: domain })
    }

    pub fn list(&self) -> Vec<InstalledApp> {
        let Ok(rd) = fs::read_dir(self.home.join("apps")) else { return vec![] };
        let mut apps: Vec<InstalledApp> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter_map(|id| self.get(&id))
            .collect();
        apps.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
        apps
    }

    /// Removes version folders other than the one `current` points at. Called after the
    /// installed version has loaded once, so the previous version is kept until then.
    /// Only entries named like a version are touched (not `staged`, its marker or anything
    /// else); a link is removed as a link, never followed. Returns the names removed.
    pub fn prune_old_versions(&self, id: &str) -> Result<Vec<String>, StoreError> {
        if !safe_id(id) {
            return Ok(vec![]);
        }
        let Some(current) = self.current_version(id)? else { return Ok(vec![]) };
        let current = current.to_string();
        let dir = self.app_dir(id);
        let mut removed = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else { continue };
            if name == current || version::parse(&name).is_none() {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.is_dir() {
                fs::remove_dir_all(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
            removed.push(name);
        }
        Ok(removed)
    }

    /// Removes the app. Its data stays unless `purge`, which also forgets the publisher.
    pub fn uninstall(&self, id: &str, purge: bool) -> Result<(), StoreError> {
        if !safe_id(id) {
            return Ok(());
        }
        let remove = |p: PathBuf| match fs::remove_dir_all(&p) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
        remove(self.app_dir(id))?;
        if purge {
            remove(self.home.join("data").join(id))?;
            Publishers::at(&self.home).forget(id)?;
        }
        Ok(())
    }
}
