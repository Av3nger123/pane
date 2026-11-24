use pane_host::isolation::{data_store_id, uuid_string};
use pane_host::navigation::{decide, Nav};

const KEY: &str = "wbmbn44sertmcosk26sn3q3ixyobyyra";

#[test]
fn own_origin_stays_in_window() {
    assert_eq!(decide(&format!("pane-app://{KEY}/index.html"), KEY), Nav::Allow);
    assert_eq!(decide(&format!("pane-app://{KEY}/a/b.html?x=1#y"), KEY), Nav::Allow);
    assert_eq!(decide(&format!("pane-app://{KEY}/"), KEY), Nav::Allow);
    assert_eq!(decide("about:blank", KEY), Nav::Allow);
}

#[test]
fn web_links_open_in_browser() {
    assert_eq!(decide("https://example.org/", KEY), Nav::OpenExternal);
    assert_eq!(decide("http://example.org/x", KEY), Nav::OpenExternal);
    assert_eq!(decide("mailto:someone@example.org", KEY), Nav::OpenExternal);
}

#[test]
fn other_apps_and_schemes_are_blocked() {
    // Another app's origin, a look-alike, userinfo or a port on our scheme.
    assert_eq!(decide("pane-app://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/index.html", KEY), Nav::Block);
    assert_eq!(decide(&format!("pane-app://{KEY}.evil/index.html"), KEY), Nav::Block);
    assert_eq!(decide(&format!("pane-app://x@{KEY}/index.html"), KEY), Nav::Block);
    assert_eq!(decide(&format!("pane-app://{KEY}:8080/index.html"), KEY), Nav::Block);
    for url in ["file:///Applications/Calculator.app", "javascript:alert(1)", "data:text/html,hi", "ssh://x", "not a url"] {
        assert_eq!(decide(url, KEY), Nav::Block, "{url}");
    }
}

#[test]
fn data_store_id_is_sha256_prefix() {
    let id = data_store_id(KEY);
    assert_eq!(uuid_string(&id), "4C10EB57-1ED1-2707-CB74-22AC0C72A5EA");
    assert_ne!(data_store_id("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"), id);
}
