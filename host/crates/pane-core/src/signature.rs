//! App signatures, byte-compatible with `src/core/app-signature.js`.
//!
//! `.pane-signature.json` (format 1) holds `signed` (a JSON string with the app id,
//! version and every file's SHA-256), `publicKey` (base64 Ed25519 SPKI DER) and
//! `signature` (base64 Ed25519 over the exact bytes of `signed`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const SIGNATURE_FILE: &str = ".pane-signature.json";

/// Fixed DER prefix of an Ed25519 SubjectPublicKeyInfo; the 32 key bytes follow.
const SPKI_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signer {
    pub public_key_der: Vec<u8>,
    /// "3f9a 1c22 0b7e 91d4": the first 64 bits of the key's SHA-256.
    pub fingerprint: String,
    pub key_sha256_hex: String,
}

#[derive(Debug, thiserror::Error)]
pub enum SignatureError {
    #[error("The app is not signed.")]
    UnsignedApp,
    #[error("The app's signature file ({SIGNATURE_FILE}) is damaged.")]
    Damaged,
    #[error("The app is signed in a format this Pane does not know. Update Pane.")]
    UnknownFormat,
    #[error("The app's signature is not valid. It was changed after it was signed.")]
    Invalid,
    #[error("The signature is for {signed_id} {signed_version}, but this app is {id} {version} (its id or version was changed after signing).")]
    Mismatch { signed_id: String, signed_version: String, id: String, version: String },
    #[error("The app's files do not match its signature ({0}).")]
    FilesDiffer(String),
    #[error("{0} is a symbolic link, which apps may not contain.")]
    Symlink(String),
    #[error("{0} is not a file or folder, so it cannot be verified.")]
    NotAFile(String),
    #[error("Could not read the app: {0}")]
    Io(#[from] std::io::Error),
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// path -> "sha256:<hex>" | "dir". Sorted by path, byte-wise (BTreeMap on String).
fn hash_tree(dir: &Path) -> Result<BTreeMap<String, String>, SignatureError> {
    fn walk(root: &Path, rel: &str, out: &mut BTreeMap<String, String>) -> Result<(), SignatureError> {
        let path = if rel.is_empty() { root.to_path_buf() } else { root.join(rel) };
        let entries = fs::read_dir(&path)?.collect::<Result<Vec<_>, _>>()?;
        if !rel.is_empty() && entries.is_empty() {
            out.insert(rel.to_string(), "dir".into());
        }
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let child = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            if child == SIGNATURE_FILE {
                continue;
            }
            let ft = e.file_type()?; // does not follow links
            if ft.is_symlink() {
                return Err(SignatureError::Symlink(child));
            } else if ft.is_dir() {
                walk(root, &child, out)?;
            } else if ft.is_file() {
                let hash = sha256_hex(&fs::read(e.path())?);
                out.insert(child, format!("sha256:{hash}"));
            } else {
                return Err(SignatureError::NotAFile(child));
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(dir, "", &mut out)?;
    Ok(out)
}

pub fn verify_bundle(dir: &Path, id: &str, version: &str) -> Result<Signer, SignatureError> {
    let file = dir.join(SIGNATURE_FILE);
    if !file.exists() {
        return Err(SignatureError::UnsignedApp);
    }
    let record: Value = serde_json::from_slice(&fs::read(&file)?).map_err(|_| SignatureError::Damaged)?;
    let text = |k: &str| record.get(k).and_then(Value::as_str);
    let der = text("publicKey").and_then(|s| STANDARD.decode(s).ok()).ok_or(SignatureError::Damaged)?;
    let key = der
        .strip_prefix(&SPKI_PREFIX[..])
        .and_then(|k| <[u8; 32]>::try_from(k).ok())
        .and_then(|k| VerifyingKey::from_bytes(&k).ok())
        .ok_or(SignatureError::Damaged)?;
    let signed_text = text("signed").ok_or(SignatureError::Damaged)?;
    let signed: Value = serde_json::from_str(signed_text).map_err(|_| SignatureError::Damaged)?;

    if record.get("format") != Some(&Value::from(1)) || signed.get("format") != Some(&Value::from(1)) {
        return Err(SignatureError::UnknownFormat);
    }
    let sig = text("signature")
        .and_then(|s| STANDARD.decode(s).ok())
        .and_then(|b| Signature::from_slice(&b).ok())
        .ok_or(SignatureError::Invalid)?;
    key.verify_strict(signed_text.as_bytes(), &sig).map_err(|_| SignatureError::Invalid)?;

    let signed_id = signed.get("id").and_then(Value::as_str).unwrap_or("");
    let signed_version = signed.get("version").and_then(Value::as_str).unwrap_or("");
    if signed_id != id || signed_version != version {
        return Err(SignatureError::Mismatch {
            signed_id: signed_id.into(),
            signed_version: signed_version.into(),
            id: id.into(),
            version: version.into(),
        });
    }

    let mut expected: BTreeMap<String, String> = BTreeMap::new();
    for entry in signed.get("files").and_then(Value::as_array).ok_or(SignatureError::Damaged)? {
        match entry.as_array().map(Vec::as_slice) {
            Some([Value::String(p), Value::String(h)]) => {
                expected.insert(p.clone(), h.clone());
            }
            _ => return Err(SignatureError::Damaged),
        }
    }
    let actual = hash_tree(dir)?;
    let mut diffs = Vec::new();
    for (p, h) in &actual {
        match expected.get(p) {
            Some(e) if e == h => {}
            Some(_) => diffs.push(format!("changed: {p}")),
            None => diffs.push(format!("added: {p}")),
        }
    }
    for p in expected.keys().filter(|p| !actual.contains_key(*p)) {
        diffs.push(format!("missing: {p}"));
    }
    if !diffs.is_empty() {
        let more = if diffs.len() > 5 { format!(" and {} more", diffs.len() - 5) } else { String::new() };
        return Err(SignatureError::FilesDiffer(format!("{}{more}", diffs[..diffs.len().min(5)].join(", "))));
    }

    Ok(Signer {
        fingerprint: {
            let h = sha256_hex(&der);
            h[..16].as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(" ")
        },
        key_sha256_hex: sha256_hex(&der),
        public_key_der: der,
    })
}
