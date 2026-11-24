use std::thread;

use pane_core::domain::{check_domain_doc, verify_publisher_with, DomainError};
use pane_core::signature::Signer;

const KEY: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn doc(keys: &[&str], apps: Option<&[&str]>) -> String {
    let k: Vec<String> = keys.iter().map(|k| format!("\"{k}\"")).collect();
    let a = apps
        .map(|a| format!(",\"apps\":[{}]", a.iter().map(|x| format!("\"{x}\"")).collect::<Vec<_>>().join(",")))
        .unwrap_or_default();
    format!("{{\"format\":1,\"keys\":[{}]{a}}}", k.join(","))
}

#[test]
fn listed_key_ok() {
    assert!(check_domain_doc(&doc(&[OTHER, KEY], None), KEY, "app").is_ok());
}

#[test]
fn unlisted_key_not_listed() {
    let e = check_domain_doc(&doc(&[OTHER], None), KEY, "app").unwrap_err();
    assert!(matches!(e, DomainError::NotListed { .. }));
}

#[test]
fn apps_list_excludes_id() {
    let e = check_domain_doc(&doc(&[KEY], Some(&["other"])), KEY, "app").unwrap_err();
    assert!(matches!(e, DomainError::AppNotListed { .. }));
    assert!(check_domain_doc(&doc(&[KEY], Some(&["app"])), KEY, "app").is_ok());
}

#[test]
fn apps_absent_any_id_ok() {
    assert!(check_domain_doc(&doc(&[KEY], None), KEY, "whatever").is_ok());
}

#[test]
fn malformed_json() {
    let e = check_domain_doc("not json", KEY, "app").unwrap_err();
    assert!(matches!(e, DomainError::Malformed { .. }));
}

#[test]
fn format_2_malformed() {
    let e = check_domain_doc(&format!("{{\"format\":2,\"keys\":[\"{KEY}\"]}}"), KEY, "app").unwrap_err();
    assert!(matches!(e, DomainError::Malformed { .. }));
}

fn signer() -> Signer {
    Signer { public_key_der: vec![], fingerprint: "x".into(), key_sha256_hex: KEY.into() }
}

/// Serve `handler` for one request on a local port; returns the port.
fn serve(handler: impl Fn(tiny_http::Request) + Send + 'static) -> u16 {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let port = server.server_addr().to_ip().unwrap().port();
    thread::spawn(move || {
        for req in server.incoming_requests() {
            handler(req);
        }
    });
    port
}

#[test]
fn served_doc_verifies() {
    let body = doc(&[KEY], None);
    let port = serve(move |r| {
        assert_eq!(r.url(), "/.well-known/pane.json");
        r.respond(tiny_http::Response::from_string(body.clone())).unwrap();
    });
    assert!(verify_publisher_with(&format!("127.0.0.1:{port}"), &signer(), "app", true).is_ok());
}

#[test]
fn http_localhost_refused_without_flag() {
    let port = serve(|r| {
        r.respond(tiny_http::Response::from_string("{}")).unwrap();
    });
    let url = url::Url::parse(&format!("http://127.0.0.1:{port}/x")).unwrap();
    let e = pane_core::net::fetch_with(&url, 100, false).unwrap_err();
    assert!(matches!(e, pane_core::net::NetError::InsecureUrl(_)));
}

#[test]
fn unreachable_names_domain() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let d = format!("127.0.0.1:{port}");
    let e = verify_publisher_with(&d, &signer(), "app", true).unwrap_err();
    assert!(matches!(e, DomainError::Unreachable { .. }));
    assert!(e.to_string().contains(&d), "{e}");
}

#[test]
fn oversize_doc_rejected() {
    let port = serve(|r| {
        r.respond(tiny_http::Response::from_string("x".repeat(65 * 1024))).unwrap();
    });
    let d = format!("127.0.0.1:{port}");
    let e = verify_publisher_with(&d, &signer(), "app", true).unwrap_err();
    assert!(matches!(e, DomainError::Unreachable { .. } | DomainError::Malformed { .. }));
    assert!(e.to_string().contains(&d));
}

#[test]
fn cross_host_redirect_rejected() {
    let target = serve(|r| {
        r.respond(tiny_http::Response::from_string(doc(&[KEY], None))).unwrap();
    });
    // Same IP, different port = different origin.
    let port = serve(move |r| {
        let h = tiny_http::Header::from_bytes("Location", format!("http://127.0.0.1:{target}/.well-known/pane.json")).unwrap();
        r.respond(tiny_http::Response::empty(302).with_header(h)).unwrap();
    });
    let e = verify_publisher_with(&format!("127.0.0.1:{port}"), &signer(), "app", true).unwrap_err();
    assert!(matches!(e, DomainError::Unreachable { .. }));
}

#[test]
fn same_host_redirect_followed() {
    let port_cell = std::sync::Arc::new(std::sync::atomic::AtomicU16::new(0));
    let body = doc(&[KEY], None);
    let p2 = port_cell.clone();
    let port = serve(move |r| {
        if r.url() == "/.well-known/pane.json" {
            let h = tiny_http::Header::from_bytes("Location", "/moved.json").unwrap();
            r.respond(tiny_http::Response::empty(302).with_header(h)).unwrap();
        } else {
            let _ = p2.load(std::sync::atomic::Ordering::SeqCst);
            r.respond(tiny_http::Response::from_string(body.clone())).unwrap();
        }
    });
    port_cell.store(port, std::sync::atomic::Ordering::SeqCst);
    assert!(verify_publisher_with(&format!("127.0.0.1:{port}"), &signer(), "app", true).is_ok());
}
