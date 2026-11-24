//! `pane.openExternal(url)`: http, https and mailto links go to the system; nothing else.

use serde_json::Value;
use url::Url;

use super::{arity, string_arg, AppContext, BridgeError, BridgeResult};
use crate::navigation::{decide, Nav};

/// The URL to hand over, or `invalid`. Uses the navigation policy that links in the page
/// follow, so the two cannot disagree.
pub fn check(app_key: &str, url: &str) -> Result<String, BridgeError> {
    let parsed = Url::parse(url).map_err(|_| BridgeError::invalid("pane.openExternal needs a full web or mail address."))?;
    if decide(url, app_key) != Nav::OpenExternal {
        return Err(BridgeError::invalid("pane.openExternal opens http, https and mailto links only."));
    }
    Ok(parsed.to_string())
}

pub fn open(app: &AppContext, args: &[Value]) -> BridgeResult {
    arity(args, 1, 1, "pane.openExternal(url)")?;
    let url = check(&app.app_key, string_arg(args, 0, "The address", 2048)?)?;
    app.ui.open_external(&url)?;
    Ok(Value::Bool(true))
}
