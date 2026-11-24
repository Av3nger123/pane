//! `pane.dialog`: native alerts (`message`, `confirm`) and the file pickers (`open`, `save`,
//! which need the "files" permission and answer with file handles, never paths).
//! The alerts and pickers are sheets on the window that asked.

use std::path::PathBuf;

use serde_json::Value;

use super::permissions::{require, Permission};
use super::{arity, opt_string, options_arg, string_arg, AppContext, BridgeError, BridgeResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    None,
    Info,
    Warning,
    Error,
    Question,
}

/// A checked alert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSpec {
    pub kind: Kind,
    pub title: Option<String>,
    pub message: String,
    pub detail: Option<String>,
    pub buttons: Vec<String>,
    pub default_id: usize,
    pub cancel_id: usize,
}

fn kind(opts: &serde_json::Map<String, Value>) -> Result<Kind, BridgeError> {
    Ok(match opt_string(opts, "type", 20)?.as_deref() {
        None | Some("none") => Kind::None,
        Some("info") => Kind::Info,
        Some("warning") => Kind::Warning,
        Some("error") => Kind::Error,
        Some("question") => Kind::Question,
        Some(_) => return Err(BridgeError::invalid("\"type\" must be none, info, warning, error or question.")),
    })
}

fn message_text(opts: &serde_json::Map<String, Value>) -> Result<String, BridgeError> {
    match opt_string(opts, "message", 2000)? {
        Some(m) if !m.is_empty() => Ok(m),
        _ => Err(BridgeError::invalid("A message dialog needs a \"message\".")),
    }
}

fn label(s: &str) -> bool {
    !s.is_empty() && s.chars().count() <= 40
}

/// `message({message, detail, type, buttons, defaultId, cancelId, title})` -> button index.
pub fn parse_message(args: &[Value]) -> Result<MessageSpec, BridgeError> {
    arity(args, 1, 1, "pane.dialog.message(options)")?;
    let opts = options_arg(args, 0, "The options")?.ok_or_else(|| BridgeError::invalid("The options must be an object."))?;
    let buttons: Vec<String> = match opts.get("buttons") {
        None | Some(Value::Null) => vec!["OK".to_string()],
        Some(Value::Array(list)) => {
            let labels: Option<Vec<String>> =
                list.iter().map(|b| b.as_str().filter(|s| label(s)).map(str::to_string)).collect();
            match labels {
                Some(l) if !l.is_empty() && l.len() <= 6 => l,
                _ => return Err(BridgeError::invalid("\"buttons\" must be a list of 1 to 6 short labels.")),
            }
        }
        Some(_) => return Err(BridgeError::invalid("\"buttons\" must be a list of 1 to 6 short labels.")),
    };
    // Missing or null: the default. Anything else must be a button number.
    let index = |name: &str| -> Result<Option<usize>, BridgeError> {
        match opts.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => match v.as_u64().filter(|n| (*n as usize) < buttons.len()) {
                Some(n) => Ok(Some(n as usize)),
                None => Err(BridgeError::invalid(format!(
                    "\"{name}\" must be the number of a button (0 to {}).",
                    buttons.len() - 1
                ))),
            },
        }
    };
    let default_id = index("defaultId")?.unwrap_or(0);
    let cancel_id = index("cancelId")?.unwrap_or(if buttons.len() > 1 { buttons.len() - 1 } else { 0 });
    Ok(MessageSpec {
        kind: kind(&opts)?,
        title: opt_string(&opts, "title", 200)?,
        message: message_text(&opts)?,
        detail: opt_string(&opts, "detail", 4000)?,
        default_id,
        cancel_id,
        buttons,
    })
}

/// `confirm(message, {detail, okLabel, cancelLabel, type})`.
pub fn parse_confirm(args: &[Value]) -> Result<MessageSpec, BridgeError> {
    arity(args, 1, 2, "pane.dialog.confirm(message, options)")?;
    let message = string_arg(args, 0, "The message", 2000)?;
    if message.is_empty() {
        return Err(BridgeError::invalid("A confirm dialog needs a message."));
    }
    let opts = options_arg(args, 1, "The options")?.unwrap_or_default();
    let ok = opt_string(&opts, "okLabel", 40)?.unwrap_or_else(|| "OK".into());
    let cancel = opt_string(&opts, "cancelLabel", 40)?.unwrap_or_else(|| "Cancel".into());
    if !label(&ok) || !label(&cancel) {
        return Err(BridgeError::invalid("The button labels must be 1 to 40 characters."));
    }
    let kind = if opts.contains_key("type") { kind(&opts)? } else { Kind::Question };
    Ok(MessageSpec {
        kind,
        title: None,
        message: message.to_string(),
        detail: opt_string(&opts, "detail", 4000)?,
        buttons: vec![ok, cancel],
        default_id: 0,
        cancel_id: 1,
    })
}

/// Asks the person, or (debug builds, dev apps) answers from `PANE_HOST_TEST_DIALOGS`.
fn ask(app: &AppContext, spec: MessageSpec) -> Result<usize, BridgeError> {
    #[cfg(debug_assertions)]
    if let Some(n) = super::test_answers::for_app(app).and_then(|a| a.message()) {
        return Ok(n.min(spec.buttons.len().saturating_sub(1)));
    }
    app.ui.message(spec)
}

pub fn message(app: &AppContext, args: &[Value]) -> BridgeResult {
    let spec = parse_message(args)?;
    Ok(Value::from(ask(app, spec)?))
}

/// `true` when the first button was pressed.
pub fn confirm(app: &AppContext, args: &[Value]) -> BridgeResult {
    let spec = parse_confirm(args)?;
    Ok(Value::Bool(ask(app, spec)? == 0))
}

// ---- open and save ----

/// `{name, extensions}`: extensions without the dot, or `*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFilter {
    pub name: String,
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenSpec {
    pub title: Option<String>,
    pub filters: Vec<FileFilter>,
    pub multiple: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveSpec {
    pub title: Option<String>,
    /// A file name, with no folder.
    pub default_name: Option<String>,
    pub filters: Vec<FileFilter>,
}

fn filters(opts: &serde_json::Map<String, Value>) -> Result<Vec<FileFilter>, BridgeError> {
    let bad = || BridgeError::invalid("\"filters\" must be a list like [{ name: \"Text\", extensions: [\"txt\", \"md\"] }].");
    let list = match opts.get("filters") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(l)) if l.len() <= 30 => l,
        Some(_) => return Err(bad()),
    };
    list.iter()
        .map(|f| {
            let name = f.get("name").and_then(Value::as_str).ok_or_else(bad)?;
            let exts = f.get("extensions").and_then(Value::as_array).filter(|e| !e.is_empty() && e.len() <= 100).ok_or_else(bad)?;
            let extensions = exts
                .iter()
                .map(|e| {
                    let e = e.as_str().ok_or_else(bad)?.trim_start_matches('.');
                    let ok = e == "*" || ((1..=16).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
                    if ok {
                        Ok(e.to_string())
                    } else {
                        Err(BridgeError::invalid(format!("\"{e}\" is not a file extension.")))
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(FileFilter { name: name.chars().take(80).collect(), extensions })
        })
        .collect()
}

fn bool_opt(opts: &serde_json::Map<String, Value>, key: &str) -> Result<bool, BridgeError> {
    match opts.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(BridgeError::invalid(format!("\"{key}\" must be true or false."))),
    }
}

pub fn parse_open(args: &[Value]) -> Result<OpenSpec, BridgeError> {
    arity(args, 0, 1, "pane.dialog.open(options)")?;
    let opts = options_arg(args, 0, "The options")?.unwrap_or_default();
    Ok(OpenSpec { title: opt_string(&opts, "title", 200)?, filters: filters(&opts)?, multiple: bool_opt(&opts, "multiple")? })
}

pub fn parse_save(args: &[Value]) -> Result<SaveSpec, BridgeError> {
    arity(args, 0, 1, "pane.dialog.save(options)")?;
    let opts = options_arg(args, 0, "The options")?.unwrap_or_default();
    let default_name = opt_string(&opts, "defaultName", 255)?;
    if let Some(n) = &default_name {
        if n.is_empty() || n == "." || n == ".." || n.contains(['/', '\\', ':']) || n.chars().any(char::is_control) {
            return Err(BridgeError::invalid("\"defaultName\" must be a file name, without a folder."));
        }
    }
    Ok(SaveSpec { title: opt_string(&opts, "title", 200)?, default_name, filters: filters(&opts)? })
}

/// `open({title, filters, multiple})` -> `[{handle, name}]`, or `null` when cancelled.
pub fn open(app: &AppContext, args: &[Value]) -> BridgeResult {
    require(app, Permission::Files)?;
    let spec = parse_open(args)?;
    #[cfg(debug_assertions)]
    let answer = match super::test_answers::for_app(app).and_then(|a| a.open()) {
        Some(paths) => Ok(paths),
        None => app.ui.pick_files(spec),
    };
    #[cfg(not(debug_assertions))]
    let answer = app.ui.pick_files(spec);
    match answer? {
        Some(paths) if !paths.is_empty() => grant_all(app, paths),
        _ => Ok(Value::Null),
    }
}

fn grant_all(app: &AppContext, paths: Vec<PathBuf>) -> BridgeResult {
    let refs = paths.into_iter().map(|p| app.handles.grant(p).map(|r| r.to_json())).collect::<Result<Vec<_>, _>>()?;
    Ok(Value::Array(refs))
}

/// `save({title, defaultName, filters})` -> `{handle, name}`, or `null` when cancelled.
pub fn save(app: &AppContext, args: &[Value]) -> BridgeResult {
    require(app, Permission::Files)?;
    let spec = parse_save(args)?;
    #[cfg(debug_assertions)]
    let answer = match super::test_answers::for_app(app).and_then(|a| a.save()) {
        Some(path) => Ok(path),
        None => app.ui.pick_save(spec),
    };
    #[cfg(not(debug_assertions))]
    let answer = app.ui.pick_save(spec);
    match answer? {
        Some(path) => Ok(app.handles.grant(path)?.to_json()),
        None => Ok(Value::Null),
    }
}
