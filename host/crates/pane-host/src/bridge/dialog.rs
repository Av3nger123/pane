//! `pane.dialog.confirm` and `pane.dialog.message`: native alerts attached to the window.
//! (Open and save, with file handles, come with the desktop tier.)

use serde_json::Value;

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
    let index = |name: &str| opts.get(name).and_then(Value::as_u64).map(|n| n as usize).filter(|n| *n < buttons.len());
    Ok(MessageSpec {
        kind: kind(&opts)?,
        title: opt_string(&opts, "title", 200)?,
        message: message_text(&opts)?,
        detail: opt_string(&opts, "detail", 4000)?,
        default_id: index("defaultId").unwrap_or(0),
        cancel_id: index("cancelId").unwrap_or(if buttons.len() > 1 { buttons.len() - 1 } else { 0 }),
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

pub fn message(app: &AppContext, args: &[Value]) -> BridgeResult {
    let spec = parse_message(args)?;
    Ok(Value::from(app.ui.message(spec)?))
}

/// `true` when the first button was pressed.
pub fn confirm(app: &AppContext, args: &[Value]) -> BridgeResult {
    let spec = parse_confirm(args)?;
    Ok(Value::Bool(app.ui.message(spec)? == 0))
}
