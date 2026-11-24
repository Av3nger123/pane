//! Serves an installed app's files on its `pane-app://<app-key>` origin: a safe join inside
//! the app folder (no `..`, no absolute paths, no links that lead outside), the MIME type from
//! the extension, and a 404 page for everything else.

use std::fs;
use std::path::{Path, PathBuf};

use wry::http::{header, Response, StatusCode};

pub type Body = Vec<u8>;

const NOT_FOUND: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Not found</title>\
<style>body{font:14px/1.5 -apple-system,system-ui,sans-serif;color:#555;display:grid;place-items:center;\
height:90vh;margin:0}</style></head><body><p>This page is not part of this app.</p></body></html>";

pub fn mime_type(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "txt" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "xml" => "application/xml",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decodes one path segment. `None` for bad escapes or non-UTF-8.
fn decode(seg: &str) -> Option<String> {
    let b = seg.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let (h, l) = (hex(*b.get(i + 1)?)?, hex(*b.get(i + 2)?)?);
            out.push(h << 4 | l);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The file for a request path, or `None` if it is not a plain file inside `app_dir`.
pub fn resolve(app_dir: &Path, req_path: &str) -> Option<PathBuf> {
    let rest = req_path.strip_prefix('/')?;
    let mut rel = PathBuf::new();
    for raw in rest.split('/') {
        let seg = decode(raw)?;
        // Empty (`//`, trailing `/`), `.` and `..` segments, and anything that decodes to a
        // separator or NUL, are refused rather than normalised.
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains(['/', '\\', '\0']) {
            return None;
        }
        rel.push(seg);
    }
    if rel.as_os_str().is_empty() || rel.is_absolute() {
        return None;
    }
    // Links may not lead outside the app folder.
    let root = fs::canonicalize(app_dir).ok()?;
    let file = fs::canonicalize(root.join(&rel)).ok()?;
    if !file.starts_with(&root) || !fs::metadata(&file).ok()?.is_file() {
        return None;
    }
    Some(file)
}

fn response(status: StatusCode, mime: &str, body: Body) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(body)
        .expect("static headers are valid")
}

pub fn not_found() -> Response<Body> {
    response(StatusCode::NOT_FOUND, "text/html; charset=utf-8", NOT_FOUND.as_bytes().to_vec())
}

pub fn serve(app_dir: &Path, req_path: &str) -> Response<Body> {
    let Some(file) = resolve(app_dir, req_path) else { return not_found() };
    match fs::read(&file) {
        Ok(bytes) => response(StatusCode::OK, mime_type(&file), bytes),
        Err(_) => not_found(),
    }
}

/// What the `pane-app` scheme handler returns: `serve`, with `/` meaning the start page, and
/// the CSP header on every response, 404s included.
pub fn respond(app_dir: &Path, req_path: &str, start: &str, csp: &str) -> Response<Body> {
    let path = if req_path.is_empty() || req_path == "/" { format!("/{start}") } else { req_path.to_string() };
    let mut r = serve(app_dir, &path);
    match header::HeaderValue::from_str(csp) {
        Ok(v) => {
            r.headers_mut().insert(header::CONTENT_SECURITY_POLICY, v);
        }
        // A policy that is not a valid header value cannot happen (it is built from checked
        // origins); if it did, refuse the response rather than serve it without a policy.
        Err(_) => {
            let mut nf = not_found();
            *nf.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            nf.headers_mut().insert(header::CONTENT_SECURITY_POLICY, header::HeaderValue::from_static("default-src 'none'"));
            return nf;
        }
    }
    r
}
