//! Debug builds only (the module is `#[cfg(debug_assertions)]`): `PANE_HOST_TEST_DIALOGS`
//! answers native dialogs and permission prompts, so end-to-end tests need no one to click.
//! It is today's `PANE_TEST_DIALOGS` (src/runtime/ipc/dialogs.js) for the Rust host, and
//! like it, it applies to dev apps only (`pane.app.dev`).
//!
//!   PANE_HOST_TEST_DIALOGS='{"message":0,"open":["/tmp/in.md"],"save":"/tmp/out.md","permission":true}'
//!
//! - `message`: the button index `dialog.message` and `dialog.confirm` answer with.
//! - `open`: the paths `dialog.open` answers with (`null` or `[]`: cancelled).
//! - `save`: the path `dialog.save` answers with (`null`: cancelled).
//! - `permission`: `true` or `false` for every prompt, or `{"camera": true, "files": false}`.

use std::path::PathBuf;

use serde_json::Value;

use super::AppContext;

#[derive(Debug, Clone, PartialEq)]
pub struct TestAnswers(serde_json::Map<String, Value>);

/// Reads the answers from a JSON text. `None` for an app that is not a dev app, whatever
/// the text says, and for text that is not a JSON object.
pub fn parse(raw: &str, dev: bool) -> Option<TestAnswers> {
    if !dev {
        return None;
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(m)) => Some(TestAnswers(m)),
        _ => {
            eprintln!("[pane] PANE_HOST_TEST_DIALOGS is not a JSON object; showing real dialogs");
            None
        }
    }
}

/// The answers for this app, from the environment.
pub fn for_app(app: &AppContext) -> Option<TestAnswers> {
    if !app.dev {
        return None;
    }
    parse(&std::env::var("PANE_HOST_TEST_DIALOGS").ok()?, true)
}

impl TestAnswers {
    pub fn message(&self) -> Option<usize> {
        self.0.get("message")?.as_u64().map(|n| n as usize)
    }

    /// `Some(None)`: the dialog is answered with "cancelled".
    pub fn open(&self) -> Option<Option<Vec<PathBuf>>> {
        match self.0.get("open")? {
            Value::Array(list) if list.is_empty() => Some(None),
            Value::Array(list) => Some(Some(list.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect())),
            _ => Some(None),
        }
    }

    pub fn save(&self) -> Option<Option<PathBuf>> {
        Some(self.0.get("save")?.as_str().map(PathBuf::from))
    }

    pub fn permission(&self, name: &str) -> Option<bool> {
        match self.0.get("permission")? {
            Value::Bool(b) => Some(*b),
            Value::Object(m) => m.get(name)?.as_bool(),
            _ => None,
        }
    }
}
