use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use pane_core::app_key;
use pane_core::manifest::parse_manifest;
use pane_host::bridge::{dispatch, require, AppContext, BridgeError, BridgeResult, Call, MessageSpec, OpenWindow, Permission, Ui};
use serde_json::{json, Value};

fn manifest(id: &str, permissions: &[&str]) -> pane_core::Manifest {
    let list = permissions.iter().map(|p| format!("\"{p}\"")).collect::<Vec<_>>().join(",");
    parse_manifest(&format!(
        r#"{{"id":"{id}","name":"Acme Notes","version":"1.0.0","publisher":{{"name":"Acme","domain":"acme.example"}},"permissions":[{list}]}}"#
    ))
    .unwrap()
}

/// Counts and answers permission prompts. Everything else is refused.
#[derive(Default)]
struct PromptUi {
    asked: Mutex<Vec<(String, Permission)>>,
    answer: Mutex<Option<bool>>,
    delay_ms: u64,
}

impl PromptUi {
    fn answering(answer: bool) -> Arc<PromptUi> {
        Arc::new(PromptUi { answer: Mutex::new(Some(answer)), ..Default::default() })
    }
    fn count(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

impl Ui for PromptUi {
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
    fn emit(&self, _: &str, _: Value) {}
    fn restart(&self) -> Result<(), BridgeError> {
        Ok(())
    }
    fn ask_permission(&self, app_name: &str, perm: Permission) -> Result<bool, BridgeError> {
        self.asked.lock().unwrap().push((app_name.to_string(), perm));
        thread::sleep(Duration::from_millis(self.delay_ms));
        self.answer.lock().unwrap().ok_or_else(|| BridgeError::failed("The window closed."))
    }
}

fn app(data: &Path, permissions: &[&str], ui: &Arc<PromptUi>) -> AppContext {
    AppContext::new(manifest("acme-notes", permissions), app_key("acme.example", "acme-notes"), data.join("acme-notes")).with_ui(ui.clone())
}

fn permissions_file(data: &Path) -> std::path::PathBuf {
    data.join("acme-notes").join("permissions.json")
}

fn call(method: &str, args: Value) -> Call {
    Call { id: 1, method: method.to_string(), args: args.as_array().unwrap().clone() }
}

#[test]
fn undeclared_permission_refused_without_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let ui = PromptUi::answering(true);
    let a = app(dir.path(), &["files"], &ui);
    let e = require(&a, Permission::Camera).unwrap_err();
    assert_eq!(e.code, "permission");
    assert!(e.message.contains("Acme Notes") && e.message.contains("camera"), "{}", e.message);
    assert_eq!(ui.count(), 0, "an undeclared permission never prompts");
    assert!(!permissions_file(dir.path()).exists());
}

#[test]
fn every_desktop_call_is_gated_by_require() {
    // Nothing declared: each call is refused with `permission`, and nothing is shown.
    let dir = tempfile::tempdir().unwrap();
    let ui = PromptUi::answering(true);
    let a = app(dir.path(), &[], &ui);
    let handle = json!({"handle": "00000000000000000000000000000000", "name": "x"});
    for (method, args) in [
        ("dialog.open", json!([])),
        ("dialog.save", json!([])),
        ("fs.read", json!([handle])),
        ("fs.write", json!([handle, "x"])),
        ("shell.showItemInFolder", json!([handle])),
        ("notify", json!([{"title": "Hi"}])),
        ("permission.require", json!(["geolocation"])),
    ] {
        let e = dispatch(&a, call(method, args)).unwrap_err();
        assert_eq!((method, e.code), (method, "permission"));
    }
    assert_eq!(ui.count(), 0);
}

#[test]
fn declared_but_denied_refused() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("acme-notes")).unwrap();
    fs::write(permissions_file(dir.path()), r#"{"camera": false}"#).unwrap();
    let ui = PromptUi::answering(true);
    let a = app(dir.path(), &["camera"], &ui);
    let e = require(&a, Permission::Camera).unwrap_err();
    assert_eq!(e.code, "permission");
    assert!(e.message.contains("not allowed"), "{}", e.message);
    assert_eq!(ui.count(), 0, "an earlier no is not asked again");
}

#[test]
fn granted_is_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let ui = PromptUi::answering(true);
    let a = app(dir.path(), &["microphone"], &ui);
    require(&a, Permission::Microphone).unwrap();
    require(&a, Permission::Microphone).unwrap();
    assert_eq!(ui.count(), 1);
    assert_eq!(ui.asked.lock().unwrap()[0], ("Acme Notes".to_string(), Permission::Microphone), "the prompt names the app");
    let saved: Value = serde_json::from_slice(&fs::read(permissions_file(dir.path())).unwrap()).unwrap();
    assert_eq!(saved, json!({"microphone": true}));

    // A new process (a fresh context) reads the answer from the file.
    let ui2 = PromptUi::answering(false);
    let relaunched = app(dir.path(), &["microphone"], &ui2);
    require(&relaunched, Permission::Microphone).unwrap();
    assert_eq!(ui2.count(), 0);
    // Nothing is left beside the file.
    let names: Vec<_> = fs::read_dir(dir.path().join("acme-notes")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert_eq!(names, vec!["permissions.json".to_string()]);
}

#[test]
fn a_no_is_remembered_too() {
    let dir = tempfile::tempdir().unwrap();
    let ui = PromptUi::answering(false);
    let a = app(dir.path(), &["geolocation"], &ui);
    assert_eq!(require(&a, Permission::Geolocation).unwrap_err().code, "permission");
    assert_eq!(require(&a, Permission::Geolocation).unwrap_err().code, "permission");
    assert_eq!(ui.count(), 1);
    assert_eq!(fs::read_to_string(permissions_file(dir.path())).unwrap().replace(char::is_whitespace, ""), r#"{"geolocation":false}"#);
}

#[test]
fn a_prompt_that_could_not_be_shown_is_not_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let ui = Arc::new(PromptUi::default()); // no answer: the window closed
    let a = app(dir.path(), &["files"], &ui);
    assert_eq!(require(&a, Permission::Files).unwrap_err().code, "failed");
    assert!(!permissions_file(dir.path()).exists());
    *ui.answer.lock().unwrap() = Some(true);
    require(&a, Permission::Files).unwrap();
}

#[test]
fn concurrent_calls_for_one_permission_share_one_answer() {
    let dir = tempfile::tempdir().unwrap();
    let ui = Arc::new(PromptUi { answer: Mutex::new(Some(true)), delay_ms: 150, ..Default::default() });
    let a = app(dir.path(), &["camera"], &ui);
    let ok = Arc::new(AtomicUsize::new(0));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let (a, ok) = (a.clone(), ok.clone());
            thread::spawn(move || {
                if require(&a, Permission::Camera).is_ok() {
                    ok.fetch_add(1, Ordering::SeqCst);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(ok.load(Ordering::SeqCst), 8);
    assert_eq!(ui.count(), 1, "eight callers, one prompt");
}

#[test]
fn prompts_for_different_permissions_never_overlap() {
    struct Overlap {
        open: AtomicUsize,
        worst: AtomicUsize,
    }
    struct SlowUi(Arc<Overlap>);
    impl Ui for SlowUi {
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
        fn emit(&self, _: &str, _: Value) {}
        fn restart(&self) -> Result<(), BridgeError> {
            Ok(())
        }
        fn ask_permission(&self, _: &str, _: Permission) -> Result<bool, BridgeError> {
            let now = self.0.open.fetch_add(1, Ordering::SeqCst) + 1;
            self.0.worst.fetch_max(now, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(60));
            self.0.open.fetch_sub(1, Ordering::SeqCst);
            Ok(true)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let overlap = Arc::new(Overlap { open: AtomicUsize::new(0), worst: AtomicUsize::new(0) });
    let a = AppContext::new(manifest("acme-notes", &["camera", "microphone", "files"]), app_key("acme.example", "acme-notes"), dir.path().join("acme-notes"))
        .with_ui(Arc::new(SlowUi(overlap.clone())));
    let threads: Vec<_> = [Permission::Camera, Permission::Microphone, Permission::Files]
        .into_iter()
        .map(|p| {
            let a = a.clone();
            thread::spawn(move || require(&a, p).unwrap())
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(overlap.worst.load(Ordering::SeqCst), 1);
    let saved: Value = serde_json::from_slice(&fs::read(permissions_file(dir.path())).unwrap()).unwrap();
    assert_eq!(saved, json!({"camera": true, "microphone": true, "files": true}), "no answer overwrote another");
}

#[test]
fn damaged_permissions_file_fails_and_never_grants() {
    for damaged in ["not json", "[]", r#"{"camera": "yes"}"#, r#"{"camera": 1}"#, "", r#"{"camera": true"#] {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("acme-notes")).unwrap();
        fs::write(permissions_file(dir.path()), damaged).unwrap();
        let ui = PromptUi::answering(true);
        let a = app(dir.path(), &["camera"], &ui);
        let e = require(&a, Permission::Camera).unwrap_err();
        assert_eq!((damaged, e.code), (damaged, "failed"));
        assert_eq!(ui.count(), 0, "a damaged file does not prompt over it");
        assert_eq!(fs::read_to_string(permissions_file(dir.path())).unwrap(), damaged, "and is not overwritten");
    }
}

#[test]
fn clipboard_needs_the_declaration_only() {
    let dir = tempfile::tempdir().unwrap();
    let ui = PromptUi::answering(false);
    let a = app(dir.path(), &["clipboard"], &ui);
    require(&a, Permission::Clipboard).unwrap();
    assert_eq!(ui.count(), 0);
    assert_eq!(require(&app(dir.path(), &[], &ui), Permission::Clipboard).unwrap_err().code, "permission");
}

#[test]
fn prompt_wording_names_the_app() {
    use pane_host::bridge::permissions::prompt_text;
    assert_eq!(prompt_text("Acme Notes", Permission::Camera).0, "\u{201c}Acme Notes\u{201d} wants to use the camera");
    assert_eq!(prompt_text("Acme Notes", Permission::Notifications).0, "\u{201c}Acme Notes\u{201d} wants to show notifications");
}

// Test answers (PANE_HOST_TEST_DIALOGS) are for dev apps only, as in today's runtime.
#[cfg(debug_assertions)]
#[test]
fn test_dialogs_ignored_when_not_dev() {
    use pane_host::bridge::test_answers::parse;
    let raw = r#"{"message":1,"open":["/tmp/in.md"],"save":"/tmp/out.md","permission":true}"#;
    assert!(parse(raw, false).is_none(), "an installed app takes no test answers");
    let dev = parse(raw, true).expect("a dev app does");
    assert_eq!(dev.message(), Some(1));
    assert_eq!(dev.permission("camera"), Some(true));
    assert_eq!(dev.open(), Some(Some(vec!["/tmp/in.md".into()])));
    assert_eq!(dev.save(), Some(Some("/tmp/out.md".into())));
    assert!(parse("not json", true).is_none());
    assert_eq!(parse(r#"{"permission":{"camera":false}}"#, true).unwrap().permission("files"), None);
}

#[cfg(debug_assertions)]
#[test]
fn test_answers_reach_a_prompt_only_through_a_dev_app() {
    // The environment is process-wide, so this is the only test that sets it.
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("PANE_HOST_TEST_DIALOGS", r#"{"permission": true}"#);
    let ui = PromptUi::answering(false);
    let installed = app(dir.path(), &["camera"], &ui);
    assert_eq!(require(&installed, Permission::Camera).unwrap_err().code, "permission", "an installed app is asked for real (the Ui said no)");
    assert_eq!(ui.count(), 1);

    let dir2 = tempfile::tempdir().unwrap();
    let ui2 = PromptUi::answering(false);
    let dev = app(dir2.path(), &["camera"], &ui2).with_dev(true);
    require(&dev, Permission::Camera).unwrap();
    assert_eq!(ui2.count(), 0, "a dev app is answered by the test hook");
    std::env::remove_var("PANE_HOST_TEST_DIALOGS");
}
