//! Port of `parseUpdateFile` in `src/core/app-update.js`: the small `latest.json` an app's
//! `updates` address points to. The messages are identical to the JS side.
//!
//! ```json
//! { "version": "0.2.0", "url": "https://dl.example.com/notes-0.2.0.paneapp",
//!   "notes": "optional", "pane": ">=0.1.0", "sha256": "<64 hex>" }
//! ```
//!
//! `url` must be absolute (as in JS); a relative address is refused, not resolved.

use serde_json::Value;
use url::Url;

use crate::version;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UpdateFileError(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateFile {
    pub version: String,
    pub url: Url,
    pub notes: Option<String>,
    pub pane: Option<String>,
    pub sha256: Option<String>,
}

/// https, or a local test server (the network layer still decides whether localhost is allowed).
fn update_address(value: &Value) -> Option<Url> {
    let url = Url::parse(value.as_str()?).ok()?;
    let host = url.host_str()?;
    match url.scheme() {
        "https" => Some(url),
        "http" if host == "localhost" || host == "127.0.0.1" => Some(url),
        _ => None,
    }
}

fn present<'a>(data: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a Value> {
    data.get(key).filter(|v| !v.is_null())
}

pub fn parse_update_file(text: &str) -> Result<UpdateFile, UpdateFileError> {
    let data: Value = serde_json::from_str(text).map_err(|_| UpdateFileError("The update file is not valid JSON.".into()))?;
    let Some(data) = data.as_object() else {
        return Err(UpdateFileError("The update file must contain a JSON object.".into()));
    };
    let bad = |field: &str, what: &str| UpdateFileError(format!("The update file's \"{field}\" {what}"));

    let version = match data.get("version").and_then(Value::as_str) {
        Some(v) if version::parse(v).is_some() => v.to_string(),
        _ => return Err(bad("version", "must look like 1.0.0.")),
    };
    let url = data
        .get("url")
        .and_then(update_address)
        .ok_or_else(|| bad("url", "must be an https address of the .paneapp file."))?;
    let mut notes = None;
    if let Some(v) = present(data, "notes") {
        match v.as_str() {
            // JS counts UTF-16 code units.
            Some(s) if s.encode_utf16().count() <= 2000 => notes = Some(s.to_string()),
            _ => return Err(bad("notes", "must be text of at most 2000 characters.")),
        }
    }
    let mut pane = None;
    if let Some(v) = present(data, "pane") {
        match v.as_str() {
            Some(s) if version::is_valid_spec(s) => pane = Some(s.to_string()),
            _ => return Err(bad("pane", "must be a Pane version such as \">=0.1.0\".")),
        }
    }
    let mut sha256 = None;
    if let Some(v) = present(data, "sha256") {
        match v.as_str() {
            Some(s) if s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) => sha256 = Some(s.to_ascii_lowercase()),
            _ => return Err(bad("sha256", "must be 64 hexadecimal characters.")),
        }
    }
    Ok(UpdateFile { version, url, notes, pane, sha256 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(text: &str) -> String {
        parse_update_file(text).unwrap_err().to_string()
    }

    #[test]
    fn parses_full_and_minimal() {
        let f = parse_update_file(r#"{"version":"1.2.3","url":"https://a.example/x.paneapp","notes":"n","pane":">=0.1.0","sha256":"AB00000000000000000000000000000000000000000000000000000000000000"}"#).unwrap();
        assert_eq!(f.version, "1.2.3");
        assert_eq!(f.notes.as_deref(), Some("n"));
        assert_eq!(f.pane.as_deref(), Some(">=0.1.0"));
        assert!(f.sha256.unwrap().starts_with("ab00"));
        let m = parse_update_file(r#"{"version":"1","url":"http://127.0.0.1:9/x","notes":null}"#).unwrap();
        assert!(m.notes.is_none() && m.pane.is_none() && m.sha256.is_none());
    }

    #[test]
    fn messages_match_js() {
        assert_eq!(err("nope"), "The update file is not valid JSON.");
        assert_eq!(err("[]"), "The update file must contain a JSON object.");
        assert_eq!(err("null"), "The update file must contain a JSON object.");
        assert_eq!(err(r#"{"version":"x","url":"https://a.example/x"}"#), "The update file's \"version\" must look like 1.0.0.");
        assert_eq!(err(r#"{"version":"1.0.0","url":"http://evil.example/x"}"#), "The update file's \"url\" must be an https address of the .paneapp file.");
        assert_eq!(err(r#"{"version":"1.0.0","url":"x.paneapp"}"#), "The update file's \"url\" must be an https address of the .paneapp file.");
        let u = r#""version":"1.0.0","url":"https://a.example/x""#;
        assert_eq!(err(&format!("{{{u},\"notes\":5}}")), "The update file's \"notes\" must be text of at most 2000 characters.");
        assert_eq!(err(&format!("{{{u},\"notes\":\"{}\"}}", "a".repeat(2001))), "The update file's \"notes\" must be text of at most 2000 characters.");
        assert_eq!(err(&format!("{{{u},\"pane\":\"soon\"}}")), "The update file's \"pane\" must be a Pane version such as \">=0.1.0\".");
        assert_eq!(err(&format!("{{{u},\"sha256\":\"abc\"}}")), "The update file's \"sha256\" must be 64 hexadecimal characters.");
    }
}
