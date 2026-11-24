use pane_core::manifest::Origin;
use pane_host::csp::csp;

fn directive<'a>(policy: &'a str, name: &str) -> &'a str {
    policy
        .split(';')
        .map(str::trim)
        .find(|d| d.split_whitespace().next() == Some(name))
        .unwrap_or_else(|| panic!("no {name} directive in {policy:?}"))
}

#[test]
fn csp_is_pinned_without_connect() {
    assert_eq!(
        csp(&[], None),
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
         font-src 'self' data:; connect-src 'self'; frame-src 'none'; object-src 'none'; base-uri 'none'"
    );
}

#[test]
fn csp_includes_connect_origins() {
    let connect = [Origin("https://api.example.com".into()), Origin("https://acme.strings.example:8443".into())];
    let policy = csp(&connect, None);
    assert_eq!(
        directive(&policy, "connect-src"),
        "connect-src 'self' https://api.example.com https://acme.strings.example:8443"
    );
    // Connect origins widen connect-src only.
    assert_eq!(directive(&policy, "script-src"), "script-src 'self'");
    assert_eq!(directive(&policy, "default-src"), "default-src 'self'");
}

#[test]
fn csp_dev_adds_localhost_ws() {
    let dev = Origin("http://localhost:5173".into());
    let policy = csp(&[Origin("https://api.example.com".into())], Some(&dev));
    let connect = directive(&policy, "connect-src");
    assert!(connect.split_whitespace().any(|s| s == "ws://localhost:5173"), "{connect}");
    assert!(connect.split_whitespace().any(|s| s == "http://localhost:5173"), "{connect}");
    assert!(connect.split_whitespace().any(|s| s == "https://api.example.com"), "{connect}");
    assert_eq!(directive(&policy, "script-src"), "script-src 'self'");
    assert!(!csp(&[], None).contains("ws://"));
}
