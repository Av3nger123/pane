//! `pane.shell.showItemInFolder(file)`: shows a file the person picked in Finder.

use serde_json::Value;

use super::fs_handles::handle_arg;
use super::permissions::{require, Permission};
use super::{arity, AppContext, BridgeError, BridgeResult};

pub fn show_item_in_folder(app: &AppContext, args: &[Value]) -> BridgeResult {
    require(app, Permission::Files)?;
    arity(args, 1, 1, "pane.shell.showItemInFolder(file)")?;
    let path = handle_arg(app, args, 0)?;
    if !path.exists() {
        return Err(BridgeError::failed("That file is no longer there."));
    }
    app.ui.reveal(&path)?;
    Ok(Value::Bool(true))
}
