//! `pane.json` for the Pane host. Rules follow `src/core/manifest.js`, with the
//! host's extras: `publisher` is `{ name, domain }`, `connect` lists https
//! origins, `backend` is refused. `dev` and `build` are ignored.

use crate::version::{self, Version, VersionSpec};
use serde_json::{Map, Value};
use std::fmt;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestError {
    pub messages: Vec<String>,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let [one] = self.messages.as_slice() {
            return write!(f, "pane.json has a problem:\n- {one}");
        }
        write!(f, "pane.json has problems:\n- {}", self.messages.join("\n- "))
    }
}

impl std::error::Error for ManifestError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publisher {
    pub name: String,
    pub domain: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Permission {
    Notifications,
    Camera,
    Microphone,
    Clipboard,
    Geolocation,
    Files,
}

const PERMISSIONS: [(&str, Permission); 6] = [
    ("notifications", Permission::Notifications),
    ("camera", Permission::Camera),
    ("microphone", Permission::Microphone),
    ("clipboard", Permission::Clipboard),
    ("geolocation", Permission::Geolocation),
    ("files", Permission::Files),
];

/// An `https://host[:port]` origin (or `http://localhost[:port]` in dev).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin(pub String);

impl Origin {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowSpec {
    pub width: u32,
    pub height: u32,
    pub min_width: u32,
    pub min_height: u32,
    /// "default" or "hidden".
    pub title_bar: String,
    pub background_light: String,
    pub background_dark: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileType {
    pub name: String,
    pub extensions: Vec<String>,
    /// "editor" or "viewer".
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: Version,
    /// Pane versions the app works with; `>=0.0.0` when the manifest has no "pane".
    pub pane: VersionSpec,
    /// First page, relative to the bundle root.
    pub start: String,
    pub icon: Option<String>,
    pub publisher: Publisher,
    pub updates: Option<Url>,
    pub window: WindowSpec,
    pub permissions: Vec<Permission>,
    pub connect: Vec<Origin>,
    pub protocols: Vec<String>,
    pub file_types: Vec<FileType>,
}

pub fn parse_manifest(json: &str) -> Result<Manifest, ManifestError> {
    parse_manifest_dev(json, false)
}

/// `dev: true` also allows `http://localhost[:port]` in "connect".
pub fn parse_manifest_dev(json: &str, dev: bool) -> Result<Manifest, ManifestError> {
    parse_manifest_opts(json, dev, false)
}

/// `local_publisher: true` also allows a publisher domain of `localhost:<port>` or
/// `127.0.0.1:<port>`; only for hosts running with the localhost switch on (dev and tests).
pub fn parse_manifest_opts(json: &str, dev: bool, local_publisher: bool) -> Result<Manifest, ManifestError> {
    let fail = |m: String| ManifestError { messages: vec![m] };
    let value: Value =
        serde_json::from_str(json).map_err(|e| fail(format!("pane.json is not valid JSON: {e}")))?;
    let Value::Object(data) = value else {
        return Err(fail("pane.json must contain a JSON object.".into()));
    };
    let mut errors = Vec::new();
    let manifest = build(&data, dev, local_publisher, &mut errors);
    match manifest {
        Some(m) if errors.is_empty() => Ok(m),
        _ => Err(ManifestError { messages: errors }),
    }
}

fn text<'a>(data: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    data.get(key)?.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn present<'a>(data: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    data.get(key).filter(|v| !v.is_null())
}

fn build(data: &Map<String, Value>, dev: bool, local_publisher: bool, errors: &mut Vec<String>) -> Option<Manifest> {
    if data.contains_key("backend") {
        errors.push(
            "\"backend\" is not supported by the Pane host: move this logic to your server.".into(),
        );
    }

    let id = text(data, "id").unwrap_or("");
    if !valid_id(id) {
        errors.push("\"id\" must be lowercase letters, digits and dashes, for example \"invoices\".".into());
    }

    let name = text(data, "name").unwrap_or("");
    if name.is_empty() {
        errors.push("\"name\" is required.".into());
    } else if name.chars().count() > 60 {
        errors.push("\"name\" must be 60 characters or fewer.".into());
    }

    let version = match data.get("version") {
        None => version::parse("0.1.0"),
        Some(_) => text(data, "version").map_or(Some(Version { major: 0, minor: 1, patch: 0 }), version::parse),
    };
    if version.is_none() {
        errors.push("\"version\" must look like 1.0.0.".into());
    }

    let pane = match data.get("pane") {
        None => version::parse_spec(">=0.0.0"),
        Some(_) => text(data, "pane").and_then(version::parse_spec),
    };
    if pane.is_none() {
        errors.push("\"pane\" must be a Pane version such as \">=0.1.0\".".into());
    }

    let start = start_page(data, errors);
    let icon = icon(data, errors);
    let window = window(data.get("window"), errors);
    let permissions = permissions(data.get("permissions"), errors);
    let publisher = publisher(data.get("publisher"), local_publisher, errors);
    let connect = connect(data.get("connect"), dev, errors);

    let mut updates = None;
    if let Some(v) = present(data, "updates") {
        match v.as_str().and_then(update_address) {
            Some(u) => updates = Some(u),
            None => errors.push("\"updates\" must be an https address of your update file, such as \"https://example.com/hello/latest.json\".".into()),
        }
    }

    let protocols = protocols(data.get("protocols"), errors);
    let file_types = file_types(data.get("fileTypes"), errors);

    Some(Manifest {
        id: id.to_string(),
        name: name.to_string(),
        version: version?,
        pane: pane?,
        start: start?,
        icon,
        publisher: publisher?,
        updates,
        window: window?,
        permissions,
        connect,
        protocols,
        file_types,
    })
}

fn valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    let ok = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    !b.is_empty() && b.len() <= 63 && ok(&b[0]) && b.iter().all(|c| ok(c) || *c == b'-')
}

/// Relative path inside the bundle: no leading slash, no "..", no drive letters.
fn bundle_path(raw: &str) -> Option<String> {
    let p = raw.replace('\\', "/");
    if p.is_empty() || p.starts_with('/') || p.contains('\0') || p.contains(':') {
        return None;
    }
    let parts: Vec<&str> = p.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    if parts.is_empty() || parts.contains(&"..") {
        return None;
    }
    Some(parts.join("/"))
}

fn start_page(data: &Map<String, Value>, errors: &mut Vec<String>) -> Option<String> {
    let raw = match data.get("start") {
        None => "index.html",
        Some(_) => text(data, "start").unwrap_or(""),
    };
    let r = bundle_path(raw);
    if r.is_none() {
        errors.push("\"start\" must be a file inside the app bundle.".into());
    }
    r
}

fn icon(data: &Map<String, Value>, errors: &mut Vec<String>) -> Option<String> {
    let v = present(data, "icon")?;
    match v.as_str().and_then(bundle_path) {
        Some(p) if p.to_ascii_lowercase().ends_with(".png") => Some(p),
        _ => {
            errors.push("\"icon\" must be a .png file inside the app.".into());
            None
        }
    }
}

fn size(v: Option<&Value>, fallback: u32, label: &str, errors: &mut Vec<String>) -> u32 {
    let Some(v) = v else { return fallback };
    match v.as_u64() {
        Some(n) if (100..=10000).contains(&n) => n as u32,
        _ => {
            errors.push(format!("\"{label}\" must be a whole number of pixels between 100 and 10000."));
            fallback
        }
    }
}

fn is_color(c: &str) -> bool {
    c.strip_prefix('#')
        .is_some_and(|h| matches!(h.len(), 3 | 6) && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn window(v: Option<&Value>, errors: &mut Vec<String>) -> Option<WindowSpec> {
    let empty = Map::new();
    let w = match v {
        None => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => {
            errors.push("\"window\" must be an object.".into());
            &empty
        }
    };
    let title_bar = match w.get("titleBar") {
        None => "default".to_string(),
        Some(Value::String(s)) if s == "default" || s == "hidden" => s.clone(),
        Some(_) => {
            errors.push("\"window.titleBar\" must be one of: default, hidden.".into());
            "default".into()
        }
    };
    let (light, dark) = match w.get("background") {
        None => ("#ffffff".to_string(), "#1e1e1e".to_string()),
        Some(Value::String(c)) if is_color(c) => (c.clone(), c.clone()),
        Some(Value::Object(m))
            if m.get("light").and_then(Value::as_str).is_some_and(is_color)
                && m.get("dark").and_then(Value::as_str).is_some_and(is_color) =>
        {
            (m["light"].as_str()?.to_string(), m["dark"].as_str()?.to_string())
        }
        Some(_) => {
            errors.push("\"window.background\" must be a hex colour such as \"#ffffff\", or { \"light\": \"#ffffff\", \"dark\": \"#1e1e1e\" }.".into());
            ("#ffffff".into(), "#1e1e1e".into())
        }
    };
    Some(WindowSpec {
        width: size(w.get("width"), 1024, "window.width", errors),
        height: size(w.get("height"), 700, "window.height", errors),
        min_width: size(w.get("minWidth"), 320, "window.minWidth", errors),
        min_height: size(w.get("minHeight"), 240, "window.minHeight", errors),
        title_bar,
        background_light: light,
        background_dark: dark,
    })
}

fn permissions(v: Option<&Value>, errors: &mut Vec<String>) -> Vec<Permission> {
    let mut out = Vec::new();
    let Some(v) = v else { return out };
    let Value::Array(list) = v else {
        errors.push("\"permissions\" must be a list.".into());
        return out;
    };
    for p in list {
        let known = p.as_str().and_then(|s| PERMISSIONS.iter().find(|(n, _)| *n == s));
        match known {
            Some((_, perm)) => {
                if !out.contains(perm) {
                    out.push(*perm);
                }
            }
            None => {
                let shown = p.as_str().map_or_else(|| p.to_string(), str::to_string);
                let names: Vec<&str> = PERMISSIONS.iter().map(|(n, _)| *n).collect();
                errors.push(format!("Unknown permission \"{shown}\". Known: {}.", names.join(", ")));
            }
        }
    }
    out
}

fn plain_text(s: &str) -> bool {
    let n = s.chars().count();
    (1..=100).contains(&n) && !s.chars().any(|c| c.is_control())
}

/// Lowercase DNS name: 2+ labels of [a-z0-9-], no leading/trailing dash, no scheme, port or path.
fn valid_domain(d: &str) -> bool {
    if d.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = d.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| {
            let b = l.as_bytes();
            !b.is_empty()
                && b.len() <= 63
                && b[0] != b'-'
                && b[b.len() - 1] != b'-'
                && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        })
}

fn valid_local_domain(d: &str) -> bool {
    match d.split_once(':') {
        Some((h, port)) => {
            (h == "localhost" || h == "127.0.0.1")
                && !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok()
        }
        None => false,
    }
}

fn publisher(v: Option<&Value>, local: bool, errors: &mut Vec<String>) -> Option<Publisher> {
    match v {
        Some(Value::Object(p)) => {
            let name = p.get("name").and_then(Value::as_str).filter(|s| plain_text(s));
            let domain = p.get("domain").and_then(Value::as_str).filter(|s| valid_domain(s) || (local && valid_local_domain(s)));
            if name.is_none() {
                errors.push("\"publisher.name\" must be text of 1–100 characters.".into());
            }
            if domain.is_none() {
                errors.push("\"publisher.domain\" must be a lowercase domain name such as \"acme.com\", with no scheme, port or path.".into());
            }
            Some(Publisher { name: name?.into(), domain: domain?.into() })
        }
        Some(Value::String(_)) => {
            errors.push("\"publisher\" must be an object like { \"name\": \"Acme\", \"domain\": \"acme.com\" }.".into());
            None
        }
        _ => {
            errors.push("\"publisher\" is required: { \"name\": \"Acme\", \"domain\": \"acme.com\" }.".into());
            None
        }
    }
}

/// `https://host[:port]` with nothing after it; `http://localhost[:port]` only in dev.
fn valid_origin(s: &str, dev: bool) -> bool {
    let (https, rest) = match (s.strip_prefix("https://"), s.strip_prefix("http://")) {
        (Some(r), _) => (true, r),
        (_, Some(r)) if dev => (false, r),
        _ => return false,
    };
    let (host, port) = match rest.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    if let Some(p) = port {
        if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    if !https && host != "localhost" {
        return false;
    }
    let b = host.as_bytes();
    !b.is_empty()
        && b[0] != b'.'
        && b[0] != b'-'
        && b[b.len() - 1] != b'.'
        && b[b.len() - 1] != b'-'
        && !host.contains("..")
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-' || *c == b'.')
}

fn connect(v: Option<&Value>, dev: bool, errors: &mut Vec<String>) -> Vec<Origin> {
    let mut out = Vec::new();
    let Some(v) = v.filter(|v| !v.is_null()) else { return out };
    let Value::Array(list) = v else {
        errors.push("\"connect\" must be a list of origins such as \"https://api.example.com\".".into());
        return out;
    };
    if list.len() > 16 {
        errors.push("\"connect\" can have at most 16 origins.".into());
        return out;
    }
    for o in list {
        match o.as_str().filter(|s| valid_origin(s, dev)) {
            Some(s) => out.push(Origin(s.to_string())),
            None => errors.push(format!(
                "\"connect\" entry {o} must be an https origin such as \"https://api.example.com\", with no path."
            )),
        }
    }
    out
}

fn update_address(s: &str) -> Option<Url> {
    let url = Url::parse(s).ok()?;
    let host = url.host_str()?;
    match url.scheme() {
        "https" => Some(url),
        "http" if host == "localhost" || host == "127.0.0.1" => Some(url),
        _ => None,
    }
}

fn is_scheme(p: &str) -> bool {
    let b = p.as_bytes();
    (2..=32).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'+' | b'.' | b'-'))
}

const RESERVED: [&str; 16] = [
    "http", "https", "file", "ftp", "mailto", "data", "blob", "about", "javascript", "ws", "wss",
    "chrome", "devtools", "pane-app", "pane", "view-source",
];

fn protocols(v: Option<&Value>, errors: &mut Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Some(v) = v else { return out };
    let Value::Array(list) = v else {
        errors.push("\"protocols\" must be a list like [\"notes\"].".into());
        return out;
    };
    for p in list {
        match p.as_str() {
            Some(s) if is_scheme(s) => {
                if RESERVED.contains(&s) {
                    errors.push(format!("The protocol \"{s}\" belongs to the system or browser; choose another."));
                } else if !out.iter().any(|o| o == s) {
                    out.push(s.to_string());
                }
            }
            _ => {
                let shown = p.as_str().map_or_else(|| p.to_string(), str::to_string);
                errors.push(format!("\"{shown}\" is not a valid protocol name (lowercase letters and digits, like \"notes\")."));
            }
        }
    }
    out
}

fn file_types(v: Option<&Value>, errors: &mut Vec<String>) -> Vec<FileType> {
    let mut out = Vec::new();
    let Some(v) = v else { return out };
    let Value::Array(list) = v else {
        errors.push("\"fileTypes\" must be a list like [{ \"name\": \"Markdown\", \"extensions\": [\"md\"] }].".into());
        return out;
    };
    for (i, t) in list.iter().enumerate() {
        let name = t.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let exts = t.get("extensions").and_then(Value::as_array).filter(|a| !a.is_empty());
        let (Some(name), Some(exts)) = (name, exts) else {
            errors.push(format!("\"fileTypes\" entry {} needs a \"name\" and a list of \"extensions\".", i + 1));
            continue;
        };
        let mut extensions = Vec::new();
        for e in exts {
            let raw = e.as_str().map_or_else(|| e.to_string(), str::to_string);
            let ext = raw.strip_prefix('.').unwrap_or(&raw).to_lowercase();
            if !(1..=16).contains(&ext.len()) || !ext.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
                errors.push(format!("\"{ext}\" is not a file extension."));
            }
            extensions.push(ext);
        }
        let role = match t.get("role") {
            None => "editor".to_string(),
            Some(Value::String(r)) if r == "editor" || r == "viewer" => r.clone(),
            Some(_) => {
                errors.push("\"fileTypes\" role must be \"editor\" or \"viewer\".".into());
                "editor".into()
            }
        };
        out.push(FileType { name: name.chars().take(80).collect(), extensions, role });
    }
    out
}
