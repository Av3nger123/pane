//! `pane.notify({title, body, silent, id})`: a system notification.

use serde_json::Value;

use super::permissions::{require, Permission};
use super::{arity, opt_string, options_arg, AppContext, BridgeError, BridgeResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub title: String,
    pub body: String,
    pub silent: bool,
    pub id: Option<String>,
}

pub fn parse(args: &[Value]) -> Result<Notification, BridgeError> {
    arity(args, 1, 1, "pane.notify({ title, body })")?;
    let opts = options_arg(args, 0, "pane.notify() needs { title, body }; it")?.ok_or_else(|| BridgeError::invalid("pane.notify() needs { title, body }."))?;
    let title = match opt_string(&opts, "title", 200)? {
        Some(t) if !t.is_empty() => t,
        _ => return Err(BridgeError::invalid("A notification needs a \"title\".")),
    };
    let silent = match opts.get("silent") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(BridgeError::invalid("\"silent\" must be true or false.")),
    };
    Ok(Notification { title, body: opt_string(&opts, "body", 1000)?.unwrap_or_default(), silent, id: opt_string(&opts, "id", 100)? })
}

/// `true` when the system took it; `false` where notifications are not available.
pub fn notify(app: &AppContext, args: &[Value]) -> BridgeResult {
    require(app, Permission::Notifications)?;
    let n = parse(args)?;
    Ok(Value::Bool(app.ui.notify(&n)?))
}
