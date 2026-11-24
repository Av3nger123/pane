//! Where a page may go. Its own origin stays in the window; web and mail links open in the
//! default browser; everything else (other apps' origins, `file:`, `javascript:`, unknown
//! schemes) is cancelled.

use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Nav {
    Allow,
    OpenExternal,
    Block,
}

/// True for `pane-app://<app_key>/...` exactly: no userinfo, no port.
pub fn is_app_url(url: &Url, app_key: &str) -> bool {
    url.scheme() == "pane-app"
        && url.host_str() == Some(app_key)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

pub fn decide(url: &str, app_key: &str) -> Nav {
    let Ok(u) = Url::parse(url) else { return Nav::Block };
    if is_app_url(&u, app_key) {
        return Nav::Allow;
    }
    match u.scheme() {
        // The error page and empty documents.
        "about" if matches!(u.path(), "blank" | "srcdoc") => Nav::Allow,
        "https" | "http" | "mailto" => Nav::OpenExternal,
        _ => Nav::Block,
    }
}
