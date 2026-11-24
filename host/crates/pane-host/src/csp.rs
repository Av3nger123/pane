//! The Content-Security-Policy every `pane-app://` response carries. Pages may load only
//! their own files (no remote scripts, no `eval`) and talk only to the manifest's `connect`
//! origins.

use pane_core::manifest::Origin;

/// `dev` is the dev server's origin (`http://localhost:<port>`, Task 12): its http origin and
/// its WebSocket (hot reload) are added to `connect-src`.
pub fn csp(connect: &[Origin], dev: Option<&Origin>) -> String {
    let mut sources = vec!["'self'".to_string()];
    sources.extend(connect.iter().map(|o| o.as_str().to_string()));
    if let Some(d) = dev {
        sources.push(d.as_str().to_string());
        if let Some(rest) = d.as_str().strip_prefix("http://") {
            sources.push(format!("ws://{rest}"));
        } else if let Some(rest) = d.as_str().strip_prefix("https://") {
            sources.push(format!("wss://{rest}"));
        }
    }
    format!(
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
         font-src 'self' data:; connect-src {}; frame-src 'none'; object-src 'none'; base-uri 'none'",
        sources.join(" ")
    )
}
