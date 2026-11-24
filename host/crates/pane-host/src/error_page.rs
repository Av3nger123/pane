//! Shown when the page's web content process ends (a crash, or macOS reclaiming memory).

fn escape(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&#39;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// `reload_url` is the app's start page on its own origin; the Reload button is a link to it,
/// so the page needs no script.
pub fn error_page(app_name: &str, reload_url: &str) -> String {
    let name = escape(app_name);
    let url = escape(reload_url);
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{name}</title><style>\
:root{{color-scheme:light dark}}\
body{{font:14px/1.5 -apple-system,system-ui,sans-serif;margin:0;height:100vh;display:grid;place-items:center;text-align:center}}\
h1{{font-size:17px;font-weight:600;margin:0 0 6px}}p{{margin:0 0 18px;opacity:.75}}\
a.reload{{display:inline-block;padding:6px 16px;border-radius:6px;background:#0a64d8;color:#fff;text-decoration:none;font-weight:500}}\
</style></head><body><main><h1>{name} stopped working</h1>\
<p>Something went wrong in this window. Reload to start it again.</p>\
<a class=\"reload\" id=\"pane-reload\" role=\"button\" href=\"{url}\">Reload</a></main></body></html>"
    )
}
