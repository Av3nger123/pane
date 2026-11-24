//! The decision behind the native camera, microphone and geolocation hooks. No camera or
//! location service is involved: only origins and `require()`.

use std::sync::{Arc, Mutex};

use pane_core::app_key;
use pane_core::manifest::parse_manifest;
use pane_host::bridge::native_gate::{allowed, is_own_origin};
use pane_host::bridge::{AppContext, BridgeError, BridgeResult, MessageSpec, OpenWindow, Permission, Ui};

struct Answer(Mutex<bool>, Mutex<usize>);
impl Ui for Answer {
    fn open_window(&self, _: OpenWindow) -> BridgeResult {
        Err(BridgeError::failed("no"))
    }
    fn close_window(&self) -> Result<(), BridgeError> {
        Ok(())
    }
    fn open_external(&self, _: &str) -> Result<(), BridgeError> {
        Ok(())
    }
    fn message(&self, _: MessageSpec) -> Result<usize, BridgeError> {
        Ok(0)
    }
    fn emit(&self, _: &str, _: serde_json::Value) {}
    fn restart(&self) -> Result<(), BridgeError> {
        Ok(())
    }
    fn ask_permission(&self, _app: &str, _perm: Permission) -> Result<bool, BridgeError> {
        *self.1.lock().unwrap() += 1;
        Ok(*self.0.lock().unwrap())
    }
}

fn app(permissions: &[&str], yes: bool) -> (AppContext, Arc<Answer>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let list = permissions.iter().map(|p| format!("\"{p}\"")).collect::<Vec<_>>().join(",");
    let m = parse_manifest(&format!(
        r#"{{"id":"acme-notes","name":"Acme Notes","version":"1.0.0","publisher":{{"name":"Acme","domain":"acme.example"}},"permissions":[{list}]}}"#
    ))
    .unwrap();
    let ui = Arc::new(Answer(Mutex::new(yes), Mutex::new(0)));
    let a = AppContext::new(m, app_key("acme.example", "acme-notes"), dir.path().join("acme-notes")).with_ui(ui.clone());
    (a, ui, dir)
}

#[test]
fn only_the_exact_own_origin_matches() {
    let key = "abc";
    assert!(is_own_origin(Some("pane-app"), Some("abc"), 0, key));
    assert!(!is_own_origin(Some("pane-app"), Some("other"), 0, key));
    assert!(!is_own_origin(Some("https"), Some("abc"), 0, key));
    assert!(!is_own_origin(Some("pane-app"), Some("abc"), 8080, key));
    assert!(!is_own_origin(None, Some("abc"), 0, key));
    assert!(!is_own_origin(Some("pane-app"), None, 0, key));
}

#[test]
fn another_origin_or_frame_is_denied_without_a_prompt() {
    for perm in [Permission::Geolocation, Permission::Camera, Permission::Microphone] {
        let (a, ui, _d) = app(&["geolocation", "camera", "microphone"], true);
        assert!(!allowed(&a, false, true, &[perm]), "foreign top-level origin");
        assert!(!allowed(&a, true, false, &[perm]), "foreign requesting frame");
        assert_eq!(*ui.1.lock().unwrap(), 0, "no prompt for a foreign origin");
    }
}

#[test]
fn undeclared_is_denied_without_a_prompt() {
    for perm in [Permission::Geolocation, Permission::Camera, Permission::Microphone] {
        let (a, ui, _d) = app(&["files"], true);
        assert!(!allowed(&a, true, true, &[perm]));
        assert_eq!(*ui.1.lock().unwrap(), 0);
    }
}

#[test]
fn declared_but_refused_is_denied_and_declared_and_allowed_is_granted() {
    for perm in [Permission::Geolocation, Permission::Camera, Permission::Microphone] {
        let (a, _ui, _d) = app(&["geolocation", "camera", "microphone"], false);
        assert!(!allowed(&a, true, true, &[perm]));
        let (a, ui, _d) = app(&["geolocation", "camera", "microphone"], true);
        assert!(allowed(&a, true, true, &[perm]));
        assert_eq!(*ui.1.lock().unwrap(), 1);
    }
}

#[test]
fn camera_and_microphone_together_need_both_and_nothing_wanted_is_denied() {
    let (a, _ui, _d) = app(&["camera"], true);
    assert!(!allowed(&a, true, true, &[Permission::Camera, Permission::Microphone]));
    let (a, _ui, _d) = app(&["camera", "microphone"], true);
    assert!(allowed(&a, true, true, &[Permission::Camera, Permission::Microphone]));
    assert!(!allowed(&a, true, true, &[]), "an unknown request type is denied");
}
