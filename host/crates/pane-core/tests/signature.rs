use pane_core::signature::{verify_bundle, SignatureError};
use std::path::{Path, PathBuf};

fn vector(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors").join(name)
}

fn expected() -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(vector("expected.json")).unwrap()).unwrap()
}

const ID: &str = "com.vectors.app";

fn err_text(name: &str, version: &str) -> String {
    verify_bundle(&vector(name), ID, version).unwrap_err().to_string()
}

#[test]
fn good_verifies() {
    let s = verify_bundle(&vector("good"), ID, "0.1.0").unwrap();
    let e = expected();
    assert_eq!(s.fingerprint, e["fingerprint"].as_str().unwrap());
    assert_eq!(s.key_sha256_hex, e["keySha256Hex"].as_str().unwrap());
    assert_eq!(s.public_key_der.len(), 44);
}

#[test]
fn tampered_file_fails() {
    assert!(err_text("tampered-file", "0.1.0").contains("changed: app.js"));
}

#[test]
fn added_file_fails() {
    assert!(err_text("added-file", "0.1.0").contains("added: extra.js"));
}

#[test]
fn missing_file_fails() {
    assert!(err_text("missing-file", "0.1.0").contains("missing: assets/data.txt"));
}

#[test]
fn wrong_version_fails() {
    let m = err_text("wrong-version", "0.2.0");
    assert!(m.contains("0.1.0") && m.contains("0.2.0"), "{m}");
}

#[test]
fn unsigned_is_error() {
    assert!(matches!(
        verify_bundle(&vector("unsigned"), ID, "0.1.0"),
        Err(SignatureError::UnsignedApp)
    ));
}

#[cfg(unix)]
#[test]
fn symlink_in_tree_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let dst = tmp.path().join("b");
    std::fs::create_dir(&dst).unwrap();
    for f in ["pane.json", "index.html", "app.js", ".pane-signature.json"] {
        std::fs::copy(vector("good").join(f), dst.join(f)).unwrap();
    }
    std::fs::create_dir(dst.join("assets")).unwrap();
    std::os::unix::fs::symlink("/etc/hosts", dst.join("assets/data.txt")).unwrap();
    let e = verify_bundle(&dst, ID, "0.1.0").unwrap_err();
    assert!(matches!(e, SignatureError::Symlink(_)), "{e}");
}

#[test]
fn tampered_signature_record_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let dst = tmp.path().join("b");
    std::fs::create_dir(&dst).unwrap();
    let rec = std::fs::read_to_string(vector("good").join(".pane-signature.json")).unwrap();
    // Change the signed text (id) without re-signing.
    std::fs::write(dst.join(".pane-signature.json"), rec.replace("com.vectors.app", "com.vectors.evil")).unwrap();
    let e = verify_bundle(&dst, ID, "0.1.0").unwrap_err();
    assert!(e.to_string().contains("not valid"), "{e}");
}
