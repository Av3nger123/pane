//! `pane.app`: what the page knows about its app, injected as a frozen object at load.

use serde_json::{json, Value};

use super::AppContext;

/// The host's own version (`pane.app.pane`).
pub const PANE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// `{id, name, version, dev, pane}`.
pub fn info(app: &AppContext) -> Value {
    json!({
        "id": app.manifest.id,
        "name": app.manifest.name,
        "version": app.manifest.version.to_string(),
        "dev": app.dev,
        "pane": PANE_VERSION,
    })
}
