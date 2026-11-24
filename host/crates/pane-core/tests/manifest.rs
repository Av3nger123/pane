use pane_core::manifest::{parse_manifest, parse_manifest_dev};

fn json(extra: &str) -> String {
    let sep = if extra.is_empty() { "" } else { "," };
    format!(
        r#"{{"id":"hello","name":"Hello","version":"1.2.3","pane":">=0.1.0",
        "publisher":{{"name":"Acme","domain":"acme.com"}}{sep}{extra}}}"#
    )
}

fn err(json: &str) -> String {
    parse_manifest(json).unwrap_err().to_string()
}

#[test]
fn valid_minimal() {
    let m = parse_manifest(&json("")).unwrap();
    assert_eq!(m.id, "hello");
    assert_eq!(m.name, "Hello");
    assert_eq!((m.version.major, m.version.minor, m.version.patch), (1, 2, 3));
    assert_eq!(m.publisher.name, "Acme");
    assert_eq!(m.publisher.domain, "acme.com");
    assert_eq!(m.start, "index.html");
    assert!(m.connect.is_empty() && m.permissions.is_empty());
}

#[test]
fn rejects_backend() {
    assert!(err(&json(r#""backend":"backend/main.js""#)).contains("\"backend\" is not supported"));
}

#[test]
fn rejects_publisher_string() {
    let e = err(r#"{"id":"a","name":"A","publisher":"Acme"}"#);
    assert!(e.contains("\"publisher\""), "{e}");
}

#[test]
fn rejects_connect_with_path() {
    assert!(err(&json(r#""connect":["https://a.com/x"]"#)).contains("\"connect\""));
}

#[test]
fn rejects_http_connect_unless_dev() {
    let j = json(r#""connect":["http://localhost:5173"]"#);
    assert!(err(&j).contains("\"connect\""));
    assert!(parse_manifest_dev(&j, true).is_ok());
    assert!(parse_manifest_dev(&json(r#""connect":["http://evil.com"]"#), true).is_err());
}

#[test]
fn rejects_unknown_permission() {
    assert!(err(&json(r#""permissions":["root"]"#)).contains("Unknown permission \"root\""));
}

#[test]
fn accepts_files_permission() {
    let m = parse_manifest(&json(r#""permissions":["files"]"#)).unwrap();
    assert_eq!(m.permissions.len(), 1);
}

#[test]
fn rejects_bad_id_and_start_escape() {
    assert!(err(&json(r#""id":"Bad""#)).contains("\"id\""));
    assert!(err(&json(r#""start":"../x.html""#)).contains("\"start\""));
}

#[test]
fn window_and_updates() {
    let m = parse_manifest(&json(
        r#""updates":"https://dl.acme.com/l.json","window":{"width":800,"titleBar":"hidden"}"#,
    ))
    .unwrap();
    assert_eq!(m.window.width, 800);
    assert_eq!(m.window.title_bar, "hidden");
    assert!(m.updates.is_some());
    assert!(err(&json(r#""window":{"width":5}"#)).contains("window.width"));
}
