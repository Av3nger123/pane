use std::fs;

use pane_host::protocol::{respond, serve};

fn app() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("index.html"), "<!doctype html><p>hi</p>").unwrap();
    fs::write(dir.path().join("app.js"), "console.log(1)").unwrap();
    fs::write(dir.path().join("mod.wasm"), b"\0asm").unwrap();
    fs::create_dir(dir.path().join("assets")).unwrap();
    fs::write(dir.path().join("assets").join("my file.css"), "p{}").unwrap();
    dir
}

fn content_type(r: &wry::http::Response<Vec<u8>>) -> &str {
    r.headers().get("content-type").unwrap().to_str().unwrap()
}

#[test]
fn serve_blocks_dotdot() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("app");
    fs::create_dir(&dir).unwrap();
    fs::write(root.path().join("x"), "secret").unwrap();
    fs::write(root.path().join("index.html"), "outside").unwrap();
    for path in ["/../x", "/%2e%2e/x", "/assets/../../x", "/..%2fx", "/..\\x", "//etc/passwd", "/%2fetc%2fpasswd"] {
        let r = serve(&dir, path);
        assert_eq!(r.status(), 404, "{path}");
        assert!(!String::from_utf8_lossy(r.body()).contains("secret"), "{path}");
    }
}

#[cfg(unix)]
#[test]
fn serve_blocks_symlink_escape() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("app");
    fs::create_dir(&dir).unwrap();
    fs::write(root.path().join("secret.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(root.path().join("secret.txt"), dir.join("link.txt")).unwrap();
    std::os::unix::fs::symlink(root.path(), dir.join("up")).unwrap();
    assert_eq!(serve(&dir, "/link.txt").status(), 404);
    assert_eq!(serve(&dir, "/up/secret.txt").status(), 404);
}

#[test]
fn serve_mime_types() {
    let dir = app();
    let js = serve(dir.path(), "/app.js");
    assert_eq!(js.status(), 200);
    assert_eq!(content_type(&js), "text/javascript");
    assert_eq!(js.body(), b"console.log(1)");
    let wasm = serve(dir.path(), "/mod.wasm");
    assert_eq!(wasm.status(), 200);
    assert_eq!(content_type(&wasm), "application/wasm");
    assert!(content_type(&serve(dir.path(), "/index.html")).starts_with("text/html"));
    let css = serve(dir.path(), "/assets/my%20file.css");
    assert_eq!(css.status(), 200);
    assert!(content_type(&css).starts_with("text/css"));
}

#[test]
fn serve_missing_404() {
    let dir = app();
    for path in ["/nope.html", "/assets", "/assets/", "/"] {
        let r = serve(dir.path(), path);
        assert_eq!(r.status(), 404, "{path}");
        assert!(content_type(&r).starts_with("text/html"), "{path}");
        assert!(String::from_utf8_lossy(r.body()).contains("not part of this app"), "{path}");
    }
}

#[test]
fn respond_sets_csp_on_every_response() {
    let dir = app();
    let policy = "default-src 'self'";
    for (path, status) in [("/index.html", 200), ("/missing.js", 404), ("/../x", 404)] {
        let r = respond(dir.path(), path, "index.html", policy);
        assert_eq!(r.status(), status, "{path}");
        assert_eq!(r.headers().get("content-security-policy").unwrap(), policy, "{path}");
        assert_eq!(r.headers().get("x-content-type-options").unwrap(), "nosniff", "{path}");
    }
    // "/" is the start page.
    let root = respond(dir.path(), "/", "index.html", policy);
    assert_eq!(root.status(), 200);
    assert!(String::from_utf8_lossy(root.body()).contains("hi"));
}
