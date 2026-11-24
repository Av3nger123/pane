use std::thread;

use pane_core::domain::{check_domain_doc, verify_publisher_with, DomainError};
use pane_core::net::{self, NetError};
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
    let url = url::Url::parse(&format!("http://{d}/.well-known/pane.json")).unwrap();
    assert!(matches!(net::fetch_with(&url, 64 * 1024, true), Err(NetError::TooLarge(_))));
    let e = verify_publisher_with(&d, &signer(), "app", true).unwrap_err();
    assert!(matches!(&e, DomainError::Unreachable { reason, .. } if reason.contains("too much")), "{e}");
    assert!(e.to_string().contains(&d));
}

#[test]
fn oversize_without_content_length_rejected() {
    let port = serve(|r| {
        let data = std::io::Cursor::new(vec![b'x'; 200 * 1024]);
        r.respond(tiny_http::Response::new(tiny_http::StatusCode(200), vec![], data, None, None)).unwrap();
    });
    let url = url::Url::parse(&format!("http://127.0.0.1:{port}/x")).unwrap();
    assert!(matches!(net::fetch_with(&url, 64 * 1024, true), Err(NetError::TooLarge(_))));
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
    let body = doc(&[KEY], None);
    let port = serve(move |r| {
        if r.url() == "/.well-known/pane.json" {
            let h = tiny_http::Header::from_bytes("Location", "/moved.json").unwrap();
            r.respond(tiny_http::Response::empty(302).with_header(h)).unwrap();
        } else {
            r.respond(tiny_http::Response::from_string(body.clone())).unwrap();
        }
    });
    assert!(verify_publisher_with(&format!("127.0.0.1:{port}"), &signer(), "app", true).is_ok());
}

#[test]
fn too_many_redirects_rejected() {
    let port = serve(|r| {
        let h = tiny_http::Header::from_bytes("Location", "/again").unwrap();
        r.respond(tiny_http::Response::empty(302).with_header(h)).unwrap();
    });
    let url = url::Url::parse(&format!("http://127.0.0.1:{port}/x")).unwrap();
    let e = net::fetch_with(&url, 100, true).unwrap_err();
    assert!(matches!(e, NetError::TooManyRedirects), "{e}");
}

#[test]
fn https_to_http_is_not_same_origin() {
    let a = url::Url::parse("https://example.com/a").unwrap();
    assert!(!net::same_origin(&a, &url::Url::parse("http://example.com/a").unwrap()));
    assert!(!net::same_origin(&a, &url::Url::parse("https://example.com:8443/a").unwrap()));
    assert!(net::same_origin(&a, &url::Url::parse("https://example.com/b").unwrap()));
}

#[test]
fn empty_apps_list_excludes_everything() {
    let e = check_domain_doc(&doc(&[KEY], Some(&[])), KEY, "app").unwrap_err();
    assert!(matches!(e, DomainError::AppNotListed { .. }));
}

#[test]
fn bad_domains_rejected_without_network() {
    // A listener that fails the test if anything connects.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    l.set_nonblocking(true).unwrap();
    for d in ["evil.com/x", "a@b", "x:443", "evil.com#", "evil.com?x", "evil.com\\x", "a b.com", "Evil.com", "localhost", "a..com", "-a.com"] {
        let e = verify_publisher_with(d, &signer(), "app", false).unwrap_err();
        assert!(matches!(e, DomainError::Malformed { .. }), "{d}: {e}");
        assert!(e.to_string().contains(d), "{d}: {e}");
    }
    for d in [format!("127.0.0.1:{port}/x"), format!("a@127.0.0.1:{port}"), format!("localhost:{port}?x"), "localhost:abc".to_string(), "evil.com:80".to_string()] {
        let e = verify_publisher_with(&d, &signer(), "app", true).unwrap_err();
        assert!(matches!(e, DomainError::Malformed { .. }), "{d}: {e}");
    }
    assert!(l.accept().is_err(), "something connected");
}
