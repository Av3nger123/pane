//! Safe `.tar.gz` extraction. Only regular files and folders; no absolute paths, `..`,
//! links or devices. Files are created with `create_new`, so nothing existing is overwritten
//! or followed.

use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path};

use flate2::read::GzDecoder;

pub const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_ENTRIES: usize = 20_000;

#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("The app file is not a valid .tar.gz archive: {0}")]
    Invalid(String),
    #[error("The app file contains \"{0}\", which is not a plain file or folder (links and devices are not allowed).")]
    NotPlain(String),
    #[error("The app file contains the unsafe path \"{0}\".")]
    UnsafePath(String),
    #[error("The app file contains \"{0}\" twice.")]
    Duplicate(String),
    #[error("The app file is too large when unpacked.")]
    TooLarge,
    #[error("Could not unpack the app: {0}")]
    Io(#[from] io::Error),
}

fn invalid(e: io::Error) -> ArchiveError {
    ArchiveError::Invalid(e.to_string())
}

pub fn extract_tar_gz(archive: &Path, dest: &Path) -> Result<(), ArchiveError> {
    let file = fs::File::open(archive)?;
    let mut tar = tar::Archive::new(GzDecoder::new(file));
    fs::create_dir_all(dest)?;
    let mut total = 0u64;
    let mut count = 0usize;
    for entry in tar.entries().map_err(invalid)? {
        let mut entry = entry.map_err(invalid)?;
        count += 1;
        if count > MAX_ENTRIES {
            return Err(ArchiveError::TooLarge);
        }
        let raw = entry.path().map_err(invalid)?.into_owned();
        let shown = raw.to_string_lossy().into_owned();
        let kind = entry.header().entry_type();
        // Check the path first so unsafe names are reported as such, whatever the type.
        let mut rel = std::path::PathBuf::new();
        for c in raw.components() {
            match c {
                Component::Normal(p) => rel.push(p),
                Component::CurDir => {}
                _ => return Err(ArchiveError::UnsafePath(shown)),
            }
        }
        if kind.is_dir() {
            if !rel.as_os_str().is_empty() {
                fs::create_dir_all(dest.join(&rel))?;
            }
            continue;
        }
        if !(kind.is_file()) || rel.as_os_str().is_empty() {
            return Err(ArchiveError::NotPlain(shown));
        }
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mode = entry.header().mode().unwrap_or(0o644);
        let mut out = fs::OpenOptions::new().write(true).create_new(true).open(&target).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                ArchiveError::Duplicate(shown.clone())
            } else {
                ArchiveError::Io(e)
            }
        })?;
        let budget = MAX_TOTAL_BYTES - total;
        let copied = io::copy(&mut (&mut entry).take(budget + 1), &mut out).map_err(invalid)?;
        if copied > budget {
            return Err(ArchiveError::TooLarge);
        }
        total += copied;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
            fs::set_permissions(&target, fs::Permissions::from_mode(m))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
    }
    Ok(())
}
