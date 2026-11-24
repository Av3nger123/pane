use pane_core::{app_key, app_origin};
use std::path::Path;

#[test]
fn same_domain_same_id_stable() {
    assert_eq!(app_key("a.example", "x"), app_key("a.example", "x"));
}

#[test]
fn same_domain_different_id_differs() {
    assert_ne!(app_key("a.example", "x"), app_key("a.example", "y"));
}

#[test]
fn different_domain_same_id_differs() {
    assert_ne!(app_key("a.example", "x"), app_key("b.example", "x"));
}

#[test]
fn is_32_lowercase_base32() {
    let k = app_key("a.example", "x");
    assert_eq!(k.len(), 32);
    assert!(k.chars().all(|c| matches!(c, 'a'..='z' | '2'..='7')));
}

#[test]
fn origin_prefixes_key() {
    assert_eq!(app_origin("abc"), "pane-app://abc");
}

#[test]
fn known_answer() {
    assert_eq!(app_key("acme.example", "acme-procure"), "wbmbn44sertmcosk26sn3q3ixyobyyra");
}

#[test]
fn matches_vector() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/expected.json");
    let e: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    assert_eq!(app_key("vectors.example", "com.vectors.app"), e["appKey"].as_str().unwrap());
}
