use std::path::Path;
use std::sync::{Arc, Mutex};

use pane_core::app_key;
use pane_core::manifest::parse_manifest;
use pane_host::bridge::{dispatch, parse_call, reply_script, AppContext, BridgeError, BridgeResult, Call, MessageSpec, OpenWindow, Runner, Ui};
use serde_json::{json, Value};

fn manifest(id: &str) -> pane_core::Manifest {
    parse_manifest(&format!(
        r#"{{"id":"{id}","name":"Bridge Test","version":"1.2.3","publisher":{{"name":"Acme","domain":"acme.example"}}}}"#
    ))
    .unwrap()
}

fn ctx(id: &str, data: &Path) -> AppContext {
    AppContext::new(manifest(id), app_key("acme.example", id), data.join(id))
}

fn call(method: &str, args: Value) -> Call {
    Call { id: 1, method: method.to_string(), args: args.as_array().unwrap().clone() }
}

fn run(app: &AppContext, method: &str, args: Value) -> BridgeResult {
    dispatch(app, call(method, args))
}

/// Records what the bridge asks the main thread to do.
#[derive(Default)]
struct RecordingUi {
    windows: Mutex<Vec<OpenWindow>>,
    opened: Mutex<Vec<String>>,
    messages: Mutex<Vec<MessageSpec>>,
    answer: Mutex<usize>,
}

impl Ui for RecordingUi {
    fn open_window(&self, req: OpenWindow) -> BridgeResult {
        self.windows.lock().unwrap().push(req);
        Ok(json!(2))
    }
    fn close_window(&self) -> Result<(), BridgeError> {
        Ok(())
    }
    fn open_external(&self, url: &str) -> Result<(), BridgeError> {
        self.opened.lock().unwrap().push(url.to_string());
        Ok(())
    }
    fn message(&self, spec: MessageSpec) -> Result<usize, BridgeError> {
        self.messages.lock().unwrap().push(spec);
        Ok(*self.answer.lock().unwrap())
    }
    fn emit(&self, _: &str, _: Value) {}
    fn restart(&self) -> Result<(), BridgeError> {
        Ok(())
    }
}

fn code(r: BridgeResult) -> &'static str {
    r.unwrap_err().code
}

// ---- the brief's tests ----

#[test]
fn unknown_method_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let e = run(&ctx("a", dir.path()), "nope.nothing", json!([])).unwrap_err();
    assert_eq!(e.code, "invalid");
    assert!(e.message.contains("nope.nothing"), "{}", e.message);
}

#[test]
fn store_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let app = ctx("a", dir.path());
    assert_eq!(run(&app, "store.get", json!(["k"])).unwrap(), Value::Null);
    assert_eq!(run(&app, "store.set", json!(["k", {"n": [1, 2, null]}])).unwrap(), json!(true));
    assert_eq!(run(&app, "store.get", json!(["k"])).unwrap(), json!({"v": {"n": [1, 2, null]}}));
    run(&app, "store.set", json!(["z", null])).unwrap();
    assert_eq!(run(&app, "store.get", json!(["z"])).unwrap(), json!({"v": null}));
    assert_eq!(run(&app, "store.keys", json!([])).unwrap(), json!(["k", "z"]));
    assert_eq!(run(&app, "store.all", json!([])).unwrap(), json!({"k": {"n": [1, 2, null]}, "z": null}));
    assert_eq!(run(&app, "store.delete", json!(["k"])).unwrap(), json!(true));
    assert_eq!(run(&app, "store.get", json!(["k"])).unwrap(), Value::Null);
    assert_eq!(run(&app, "store.keys", json!([])).unwrap(), json!(["z"]));
    // The file is plain JSON in data/<id>/store.json, with no leftover temporary files.
    let file = dir.path().join("a").join("store.json");
    assert_eq!(serde_json::from_slice::<Value>(&std::fs::read(&file).unwrap()).unwrap(), json!({"z": null}));
    let names: Vec<_> = std::fs::read_dir(dir.path().join("a")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 1, "{names:?}");
}

#[test]
fn store_isolated_per_app() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (ctx("a", dir.path()), ctx("b", dir.path()));
    run(&a, "store.set", json!(["k", "from a"])).unwrap();
    assert_eq!(run(&b, "store.get", json!(["k"])).unwrap(), Value::Null);
    assert_eq!(run(&b, "store.keys", json!([])).unwrap(), json!([]));
    run(&b, "store.set", json!(["k", "from b"])).unwrap();
    assert_eq!(run(&a, "store.get", json!(["k"])).unwrap(), json!({"v": "from a"}));
}

#[test]
fn store_over_1mb_failed() {
    let dir = tempfile::tempdir().unwrap();
    let app = ctx("a", dir.path());
    run(&app, "store.set", json!(["small", "kept"])).unwrap();
    let big = "x".repeat(1024 * 1024 + 1);
    let e = run(&app, "store.set", json!(["big", big])).unwrap_err();
    assert_eq!(e.code, "failed");
    assert!(e.message.contains("1 MB"), "{}", e.message);
    // The refused write changed nothing.
    assert_eq!(run(&app, "store.keys", json!([])).unwrap(), json!(["small"]));
    // Just under the cap works.
    let fits = "x".repeat(1024 * 1024 - 200);
    run(&app, "store.set", json!(["big", fits])).unwrap();
}

#[test]
fn secrets_service_is_per_app() {
    assert_eq!(pane_host::bridge::secrets::service_name("notes"), "dev.pane.app.notes");
    assert_ne!(pane_host::bridge::secrets::service_name("a"), pane_host::bridge::secrets::service_name("b"));
}

#[cfg(target_os = "macos")]
#[test]
fn secrets_keychain_roundtrip() {
    if std::env::var_os("CI").is_some() {
        eprintln!("skipped: CI is set, no login Keychain");
        return;
    }
    // A throwaway id so nothing real is touched; removed at the end, pass or fail.
    let id = format!("bridge-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    struct Cleanup(AppContext);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = dispatch(&self.0, call("secrets.delete", json!(["token"])));
            let _ = dispatch(&self.0, call("secrets.delete", json!(["other"])));
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let guard = Cleanup(ctx(&id, dir.path()));
    let app = &guard.0;
    assert_eq!(run(app, "secrets.get", json!(["token"])).unwrap(), Value::Null);
    run(app, "secrets.set", json!(["token", "s3cret"])).unwrap();
    assert_eq!(run(app, "secrets.get", json!(["token"])).unwrap(), json!("s3cret"));
    run(app, "secrets.set", json!(["token", "changed"])).unwrap();
    assert_eq!(run(app, "secrets.get", json!(["token"])).unwrap(), json!("changed"));
    // Another app's context does not see it.
    let other = ctx(&format!("{id}-x"), dir.path());
    assert_eq!(run(&other, "secrets.get", json!(["token"])).unwrap(), Value::Null);
    run(app, "secrets.delete", json!(["token"])).unwrap();
    assert_eq!(run(app, "secrets.get", json!(["token"])).unwrap(), Value::Null);
    // Deleting what is not there is not an error.
    run(app, "secrets.delete", json!(["token"])).unwrap();
}

#[test]
fn open_external_rejects_file_scheme() {
    let dir = tempfile::tempdir().unwrap();
    let ui = Arc::new(RecordingUi::default());
    let app = ctx("a", dir.path()).with_ui(ui.clone());
    for bad in ["file:///Applications/Calculator.app", "javascript:alert(1)", "data:text/html,x", "pane-app://other/x", "tel:123", "ftp://x.test/", "not a url", &app.origin()] {
        assert_eq!(code(run(&app, "openExternal", json!([bad]))), "invalid", "{bad}");
    }
    assert_eq!(code(run(&app, "openExternal", json!([5]))), "invalid");
    assert_eq!(code(run(&app, "openExternal", json!([]))), "invalid");
    assert!(ui.opened.lock().unwrap().is_empty());
    for good in ["https://example.org/a?b=1", "http://example.org", "mailto:me@example.org"] {
        assert_eq!(run(&app, "openExternal", json!([good])).unwrap(), json!(true), "{good}");
    }
    assert_eq!(*ui.opened.lock().unwrap(), vec!["https://example.org/a?b=1", "http://example.org/", "mailto:me@example.org"]);
}

#[test]
fn window_open_rejects_other_origin_path() {
    let dir = tempfile::tempdir().unwrap();
    let ui = Arc::new(RecordingUi::default());
    let app = ctx("a", dir.path()).with_ui(ui.clone());
    let key = app.app_key.clone();
    for bad in ["https://x", "https://x/y.html", "//x/y", "pane-app://other/index.html", "file:///etc/passwd", "javascript:1", "data:text/html,x", "\\\\x\\y", "", "a\nb"] {
        assert_eq!(code(run(&app, "window.open", json!([bad]))), "invalid", "{bad:?}");
    }
    assert!(ui.windows.lock().unwrap().is_empty());
    assert_eq!(run(&app, "window.open", json!(["settings.html"])).unwrap(), json!(2));
    run(&app, "window.open", json!(["/pages/a b.html?x=1#top", {"width": 480, "height": 360.4, "key": "settings", "title": "Settings"}])).unwrap();
    let opened = ui.windows.lock().unwrap().clone();
    assert_eq!(opened[0].url, format!("pane-app://{key}/settings.html"));
    assert_eq!(
        opened[1],
        OpenWindow { url: format!("pane-app://{key}/pages/a%20b.html?x=1#top"), width: Some(480), height: Some(360), key: Some("settings".into()), title: Some("Settings".into()) }
    );
}

// ---- argument checks ----

#[test]
fn bad_arguments_are_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let ui = Arc::new(RecordingUi::default());
    let app = ctx("a", dir.path()).with_ui(ui.clone());
    let cases: Vec<(&str, Value)> = vec![
        ("store.get", json!([])),
        ("store.get", json!([1])),
        ("store.get", json!(["a b"])),
        ("store.get", json!(["../x"])),
        ("store.get", json!([""])),
        ("store.get", json!(["k".repeat(201)])),
        ("store.get", json!(["k", "extra"])),
        ("store.set", json!(["k"])),
        ("store.delete", json!([{}])),
        ("store.keys", json!([1])),
        ("secrets.get", json!(["bad name"])),
        ("secrets.set", json!(["n", 5])),
        ("secrets.set", json!(["n", "x".repeat(64 * 1024 + 1)])),
        ("secrets.delete", json!([])),
        ("window.open", json!([])),
        ("window.open", json!(["a.html", "opts"])),
        ("window.open", json!(["a.html", {"width": "wide"}])),
        ("window.open", json!(["a.html", {"width": 5}])),
        ("window.open", json!(["a.html", {"height": 1e9}])),
        ("window.open", json!(["a.html", {"key": "has space"}])),
        ("window.open", json!(["a.html", {"key": 5}])),
        ("window.open", json!(["a.html", {"title": 5}])),
        ("window.close", json!([1])),
        ("onOpen", json!([1])),
        ("dialog.message", json!([])),
        ("dialog.message", json!(["text"])),
        ("dialog.message", json!([{}])),
        ("dialog.message", json!([{"message": "m", "buttons": []}])),
        ("dialog.message", json!([{"message": "m", "buttons": ["a", 1]}])),
        ("dialog.message", json!([{"message": "m", "buttons": ["1", "2", "3", "4", "5", "6", "7"]}])),
        ("dialog.message", json!([{"message": "m", "type": "loud"}])),
        ("dialog.confirm", json!([])),
        ("dialog.confirm", json!([""])),
        ("dialog.confirm", json!([5])),
        ("dialog.confirm", json!(["m", "opts"])),
        ("dialog.confirm", json!(["m", {"okLabel": ""}])),
        ("updates.check", json!([1])),
        ("updates.download", json!([1])),
        ("updates.restartToUpdate", json!([1])),
    ];
    for (method, args) in cases {
        assert_eq!(code(run(&app, method, args.clone())), "invalid", "{method} {args}");
    }
    assert!(ui.windows.lock().unwrap().is_empty() && ui.messages.lock().unwrap().is_empty());
}

#[test]
fn damaged_store_file_fails_and_is_not_reset() {
    let dir = tempfile::tempdir().unwrap();
    let app = ctx("a", dir.path());
    let file = dir.path().join("a").join("store.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    for junk in ["{not json", "[1,2]", "\"text\""] {
        std::fs::write(&file, junk).unwrap();
        for (method, args) in [("store.get", json!(["k"])), ("store.set", json!(["k", 1])), ("store.delete", json!(["k"])), ("store.keys", json!([])), ("store.all", json!([]))] {
            let e = run(&app, method, args).unwrap_err();
            assert_eq!(e.code, "failed", "{junk} {method}");
            assert!(e.message.contains("damaged") && e.message.contains("store.json"), "{}", e.message);
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), junk, "the damaged file was left alone");
    }
}

#[test]
fn dialogs_are_checked_and_mapped() {
    let dir = tempfile::tempdir().unwrap();
    let ui = Arc::new(RecordingUi::default());
    let app = ctx("a", dir.path()).with_ui(ui.clone());
    *ui.answer.lock().unwrap() = 0;
    assert_eq!(run(&app, "dialog.confirm", json!(["Delete?", {"okLabel": "Delete", "detail": "Gone for good."}])).unwrap(), json!(true));
    *ui.answer.lock().unwrap() = 1;
    assert_eq!(run(&app, "dialog.confirm", json!(["Delete?"])).unwrap(), json!(false));
    *ui.answer.lock().unwrap() = 2;
    assert_eq!(run(&app, "dialog.message", json!([{"message": "Pick", "buttons": ["A", "B", "C"], "type": "warning"}])).unwrap(), json!(2));
    let seen = ui.messages.lock().unwrap().clone();
    assert_eq!(seen[0].buttons, ["Delete", "Cancel"]);
    assert_eq!((seen[0].default_id, seen[0].cancel_id), (0, 1));
    assert_eq!(seen[0].detail.as_deref(), Some("Gone for good."));
    assert_eq!(seen[2].buttons, ["A", "B", "C"]);
    assert_eq!(seen[2].cancel_id, 2);
}

#[test]
fn onopen_has_nothing_waiting_yet() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(run(&ctx("a", dir.path()), "onOpen", json!([])).unwrap(), json!([]));
}

#[test]
fn updates_need_an_installed_app() {
    let dir = tempfile::tempdir().unwrap();
    let app = ctx("a", dir.path());
    for m in ["updates.check", "updates.download", "updates.restartToUpdate"] {
        let e = run(&app, m, json!([])).unwrap_err();
        assert_eq!(e.code, "failed", "{m}");
        assert!(e.message.contains("installed apps"), "{}", e.message);
    }
    let store = pane_core::store::Store::open_at(dir.path().join("home")).unwrap();
    let app = ctx("a", dir.path()).with_store(store.clone());
    // Not installed in the store: pane-core's own message comes through.
    assert!(run(&app, "updates.check", json!([])).unwrap_err().message.contains("not installed"));
    // Installed-looking but nothing staged: restart is refused, and nothing is relaunched.
    assert!(run(&app, "updates.restartToUpdate", json!([])).unwrap_err().message.contains("no downloaded update"));
    // Under dev the call is refused before touching the store.
    let dev = ctx("a", dir.path()).with_store(store).with_dev(true);
    assert!(run(&dev, "updates.check", json!([])).unwrap_err().message.contains("pane dev"));
}

#[test]
fn restart_relaunches_when_an_update_is_staged() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join("apps").join("a").join("staged")).unwrap();
    let ui = Arc::new(RestartUi::default());
    let app = ctx("a", dir.path()).with_store(pane_core::store::Store::open_at(home).unwrap()).with_ui(ui.clone());
    assert_eq!(run(&app, "updates.restartToUpdate", json!([])).unwrap(), Value::Null);
    assert_eq!(*ui.restarts.lock().unwrap(), 1);

    #[derive(Default)]
    struct RestartUi {
        restarts: Mutex<usize>,
    }
    impl Ui for RestartUi {
        fn open_window(&self, _: OpenWindow) -> BridgeResult {
            unreachable!()
        }
        fn close_window(&self) -> Result<(), BridgeError> {
            unreachable!()
        }
        fn open_external(&self, _: &str) -> Result<(), BridgeError> {
            unreachable!()
        }
        fn message(&self, _: MessageSpec) -> Result<usize, BridgeError> {
            unreachable!()
        }
        fn emit(&self, _: &str, _: Value) {}
        fn restart(&self) -> Result<(), BridgeError> {
            *self.restarts.lock().unwrap() += 1;
            Ok(())
        }
    }
}

// ---- wire format ----

#[test]
fn parse_call_reads_the_pinned_format() {
    let c = parse_call(r#"{"id": 7, "method": "store.get", "args": ["k"]}"#).unwrap();
    assert_eq!(c, Call { id: 7, method: "store.get".into(), args: vec![json!("k")] });
    assert_eq!(parse_call(r#"{"id":1,"method":"onOpen"}"#).unwrap().args, Vec::<Value>::new());
    // No usable id: dropped (no way to answer). Usable id but bad rest: rejected with it.
    for junk in ["", "[]", "{", r#"{"method":"x"}"#, r#"{"id":-1,"method":"x"}"#, r#"{"id":1.5,"method":"x"}"#, r#"{"id":"1","method":"x"}"#, r#"{"id":9007199254740993,"method":"x"}"#] {
        assert_eq!(parse_call(junk).unwrap_err().0, None, "{junk}");
    }
    for junk in [r#"{"id":4}"#, r#"{"id":4,"method":5}"#, r#"{"id":4,"method":"x","args":{}}"#] {
        let (id, e) = parse_call(junk).unwrap_err();
        assert_eq!((id, e.code), (Some(4), "invalid"), "{junk}");
    }
    assert!(parse_call(&format!(r#"{{"id":1,"method":"x","args":["{}"]}}"#, "a".repeat(5 * 1024 * 1024))).is_err());
}

#[test]
fn reply_scripts_use_resolve_and_reject() {
    assert_eq!(reply_script(3, &Ok(json!({"a": [1]}))), r#"window.__pane.resolve(3,{"a":[1]})"#);
    let s = reply_script(4, &Err(BridgeError::invalid("no \"way\"\n</script>")));
    assert_eq!(s, r#"window.__pane.reject(4,{"code":"invalid","message":"no \"way\"\n</script>"})"#);
}

#[test]
fn runner_runs_calls_in_order_off_the_caller() {
    let dir = tempfile::tempdir().unwrap();
    let app = ctx("a", dir.path());
    let runner = Runner::new();
    let (tx, rx) = std::sync::mpsc::channel();
    for i in 0..20u64 {
        let tx = tx.clone();
        runner.submit(app.clone(), Call { id: i, method: "store.set".into(), args: vec![json!("k"), json!(i)] }, move |id, r| {
            tx.send((id, r)).unwrap();
        });
    }
    runner.submit(app.clone(), Call { id: 99, method: "store.get".into(), args: vec![json!("k")] }, move |id, r| tx.send((id, r)).unwrap());
    let got: Vec<_> = (0..21).map(|_| rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap()).collect();
    assert_eq!(got.iter().map(|(id, _)| *id).collect::<Vec<_>>(), (0..20).chain([99]).collect::<Vec<_>>());
    assert_eq!(got[20].1, Ok(json!({"v": 19})), "the last set was seen by the get that followed it");
}

// ---- origin check, init script, bounds, relaunch ----

#[test]
fn only_the_apps_own_page_may_call() {
    let key = app_key("acme.example", "a");
    let own = format!("pane-app://{key}/index.html");
    assert!(pane_host::bridge::is_app_page(&own, &key));
    assert!(pane_host::bridge::is_app_page(&format!("pane-app://{key}/"), &key));
    for other in [
        "about:blank".to_string(),
        "about:srcdoc".to_string(),
        "https://example.org/".to_string(),
        "pane-app://otherkey/index.html".to_string(),
        format!("pane-app://user@{key}/index.html"),
        format!("pane-app://{key}:8080/index.html"),
        format!("https://{key}/"),
        "data:text/html,x".to_string(),
        "javascript:1".to_string(),
        "not a url".to_string(),
        String::new(),
    ] {
        assert!(!pane_host::bridge::is_app_page(&other, &key), "{other}");
    }
}

#[test]
fn init_script_names_the_origin_and_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let app = ctx("a", dir.path());
    let js = pane_host::bridge::init_script(&app);
    assert!(js.contains(&format!("const ORIGIN = \"pane-app://{}\";", app.app_key)), "{}", &js[..400]);
    assert!(js.contains("\"id\":\"a\"") && js.contains("\"name\":\"Bridge Test\"") && js.contains("\"dev\":false"));
    assert!(!js.contains("__PANE_ORIGIN__") && !js.contains("__PANE_APP__"));
    assert!(js.contains("if (location.origin !== ORIGIN) return;"));
    assert!(js.contains("writable: false, configurable: false"));
    for absent in ["pane.call", "call:", "send:", " on:"] {
        assert!(!js.contains(absent), "{absent}");
    }
}

#[test]
fn bounds_are_remembered_by_key() {
    use pane_host::bridge::window::{save_bounds, saved_bounds, Bounds};
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("a");
    assert_eq!(saved_bounds(&data, "settings"), None);
    let b = Bounds { x: 10, y: -20, width: 480, height: 360 };
    save_bounds(&data, "settings", b).unwrap();
    save_bounds(&data, "other", Bounds { x: 0, y: 0, width: 900, height: 700 }).unwrap();
    assert_eq!(saved_bounds(&data, "settings"), Some(b));
    assert_eq!(saved_bounds(&data, "missing"), None);
    // Nonsense sizes in the file are ignored, and a damaged file just means nothing is remembered.
    std::fs::write(data.join("windows.json"), r#"{"tiny":{"x":0,"y":0,"width":1,"height":1}}"#).unwrap();
    assert_eq!(saved_bounds(&data, "tiny"), None);
    std::fs::write(data.join("windows.json"), "{oops").unwrap();
    assert_eq!(saved_bounds(&data, "settings"), None);
    save_bounds(&data, "settings", b).unwrap();
    assert_eq!(saved_bounds(&data, "settings"), Some(b));
}

#[test]
fn relaunch_waits_for_the_old_process() {
    let cmd = pane_host::bridge::updates::relaunch_command(4242, "/x/pane-host", &["run".into(), "notes".into()]);
    assert_eq!(&cmd[..2], ["/bin/sh", "-c"]);
    assert!(cmd[2].contains("kill -0") && cmd[2].ends_with("exec \"$@\""));
    assert_eq!(&cmd[3..], ["sh", "4242", "/x/pane-host", "run", "notes"]);
}

#[test]
fn emit_script_is_safe_without_the_bridge() {
    assert_eq!(pane_host::bridge::emit_script("pane:update-progress", &json!(0.5)), r#"window.__pane&&window.__pane.emit("pane:update-progress",0.5)"#);
}

#[test]
fn oversize_and_unparsable_calls_are_rejected_with_their_id() {
    // Over 4 MB: the id is still read from the front, so the page's promise settles.
    let big = format!(r#"{{"id":12,"method":"store.set","args":["k","{}"]}}"#, "x".repeat(5 * 1024 * 1024));
    let (id, e) = parse_call(&big).unwrap_err();
    assert_eq!((id, e.code), (Some(12), "invalid"));
    assert!(e.message.contains("too large"), "{}", e.message);
    // Nested deeper than serde_json reads (128 levels).
    let deep = format!(r#"{{"id":13,"method":"store.set","args":["k",{}1{}]}}"#, "[".repeat(200), "]".repeat(200));
    let (id, e) = parse_call(&deep).unwrap_err();
    assert_eq!((id, e.code), (Some(13), "invalid"));
    assert!(e.message.contains("nested"), "{}", e.message);
    // Whitespace before the id is fine; a missing or wild id is still dropped.
    assert_eq!(parse_call(r#"  { "id" : 5, "method": 1"#).unwrap_err().0, Some(5));
    assert_eq!(parse_call(r#"{"method":"x","id":5, bad"#).unwrap_err().0, None);
    assert_eq!(parse_call(r#"{"id":99999999999999999999, bad"#).unwrap_err().0, None);
}

// ---- Task 9 carry-ins and the desktop tier's checks ----

#[test]
fn dialog_default_and_cancel_ids_are_checked_not_coerced() {
    use pane_host::bridge::dialog::parse_message;
    let spec = |opts: Value| parse_message(&[opts]);
    let ok = spec(json!({"message": "m", "buttons": ["A", "B", "C"], "defaultId": 1, "cancelId": 2})).unwrap();
    assert_eq!((ok.default_id, ok.cancel_id), (1, 2));
    let defaults = spec(json!({"message": "m", "buttons": ["A", "B", "C"]})).unwrap();
    assert_eq!((defaults.default_id, defaults.cancel_id), (0, 2));
    let with_null = spec(json!({"message": "m", "defaultId": null, "cancelId": null})).unwrap();
    assert_eq!((with_null.default_id, with_null.cancel_id), (0, 0));
    for bad in [json!(3), json!(-1), json!(1.5), json!("1"), json!(true), json!([0])] {
        for field in ["defaultId", "cancelId"] {
            let mut opts = json!({"message": "m", "buttons": ["A", "B", "C"]});
            opts[field] = bad.clone();
            let e = spec(opts).unwrap_err();
            assert_eq!((field, &bad, e.code), (field, &bad, "invalid"));
            assert!(e.message.contains(field), "{}", e.message);
        }
    }
}

#[test]
fn call_ids_may_be_any_number_below_2_pow_53() {
    // The page starts each document at a random id, so a reply meant for the page before a
    // reload does not settle a call of the page after it.
    let big = (1u64 << 53) - 1;
    let c = parse_call(&format!(r#"{{"id":{big},"method":"store.keys","args":[]}}"#)).unwrap();
    assert_eq!(c.id, big);
    assert_eq!(reply_script(big, &Ok(json!(true))), format!("window.__pane.resolve({big},true)"));
    assert!(parse_call(&format!(r#"{{"id":{},"method":"store.keys"}}"#, big + 1)).is_err());
}

#[test]
fn only_a_write_may_be_larger_than_4_mb() {
    let pad = "a".repeat(5 * 1024 * 1024);
    let write = format!(r#"{{"id":5,"method":"fs.write","args":[{{"handle":"x"}},"{pad}"]}}"#);
    assert_eq!(parse_call(&write).unwrap().method, "fs.write");
    // The method is read from the front; a message that says otherwise is refused after parsing.
    let sneaky = format!(r#"{{"id":6,"method":"fs.write","method":"store.set","args":["k","{pad}"]}}"#);
    let (id, e) = parse_call(&sneaky).unwrap_err();
    assert_eq!(id, Some(6));
    assert!(e.message.contains("too large"));
    let other = format!(r#"{{"id":7,"method":"store.set","args":["k","{pad}"]}}"#);
    assert_eq!(parse_call(&other).unwrap_err().0, Some(7));
    let huge = format!(r#"{{"id":8,"method":"fs.write","args":["{}"]}}"#, "a".repeat(141 * 1024 * 1024));
    assert_eq!(parse_call(&huge).unwrap_err().0, Some(8));
}

#[test]
fn menus_are_checked() {
    use pane_host::bridge::menus::{check_shortcut, parse_items, parse_menus, MenuNode};
    let menus = parse_menus(&json!([
        {"label": "File", "items": [
            {"label": "New", "id": "new", "shortcut": "CmdOrCtrl+N"},
            {"type": "separator"},
            {"label": "Export", "items": [{"label": "PDF", "id": "pdf", "enabled": false}, {"label": "Wrap", "id": "wrap", "checked": true}]}
        ]},
        {"label": "Tools", "items": []}
    ]))
    .unwrap();
    assert_eq!(menus.len(), 2);
    assert!(matches!(menus[0].items[1], MenuNode::Separator));
    for bad in [
        json!({"label": "x"}),
        json!([{"label": "File"}]),
        json!([{"label": "File", "items": [{"label": "No id"}]}]),
        json!([{"label": "File", "items": [{"label": "A", "id": ""}]}]),
        json!([{"label": "File", "items": [{"label": "A", "id": "a", "shortcut": "Hyper+Q"}]}]),
        json!([{"label": "File", "items": [{"label": "A", "id": "a", "enabled": "no"}]}]),
        json!([{"label": " ", "items": []}]),
        json!([{"type": "separator"}]),
        json!([{"label": "File", "items": "x"}]),
    ] {
        assert_eq!(parse_menus(&bad).unwrap_err().code, "invalid", "{bad}");
    }
    // Depth and count caps.
    let mut deep = json!([{"label": "L", "id": "x"}]);
    for _ in 0..5 {
        deep = json!([{"label": "S", "items": deep}]);
    }
    assert_eq!(parse_items(&deep, "The menu").unwrap_err().code, "invalid");
    let many: Vec<Value> = (0..301).map(|i| json!({"label": "i", "id": format!("i{i}")})).collect();
    assert_eq!(parse_items(&json!(many), "The menu").unwrap_err().code, "invalid");
    for ok in ["CmdOrCtrl+Shift+E", "F5", "Alt+F4", "CmdOrCtrl++", "Ctrl+,", "Shift+Up"] {
        check_shortcut(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    for bad in ["", "Ctrl+", "Ctrl+Ab", "F0", "F25", "Banana+A"] {
        assert!(check_shortcut(bad).is_err(), "{bad}");
    }
}

#[test]
fn menu_and_window_calls_reach_the_ui_after_their_checks() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Spy {
        sets: AtomicUsize,
        popups: Mutex<Vec<Option<(f64, f64)>>>,
        window_calls: AtomicUsize,
    }
    impl Ui for Spy {
        fn open_window(&self, _: OpenWindow) -> BridgeResult {
            Ok(json!(2))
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
        fn set_menus(&self, _: Vec<pane_host::bridge::AppMenu>) -> Result<(), BridgeError> {
            self.sets.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn popup_menu(&self, _: Vec<pane_host::bridge::MenuNode>, at: Option<(f64, f64)>) -> Result<Option<String>, BridgeError> {
            self.popups.lock().unwrap().push(at);
            Ok(Some("chosen".into()))
        }
        fn minimize(&self) -> Result<(), BridgeError> {
            self.window_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn toggle_maximize(&self) -> Result<(), BridgeError> {
            self.window_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let spy = Arc::new(Spy::default());
    let app = ctx("a", dir.path()).with_ui(spy.clone());
    assert_eq!(run(&app, "menu.set", json!([[{"label": "File", "items": [{"label": "New", "id": "new"}]}]])).unwrap(), json!(true));
    assert_eq!(run(&app, "menu.set", json!([[{"label": "File"}]])).unwrap_err().code, "invalid");
    assert_eq!(spy.sets.load(Ordering::SeqCst), 1);
    assert_eq!(run(&app, "menu.popup", json!([[{"label": "A", "id": "a"}], {"x": 10, "y": 20.5}])).unwrap(), json!("chosen"));
    assert_eq!(run(&app, "menu.popup", json!([[{"label": "A", "id": "a"}]])).unwrap(), json!("chosen"));
    assert_eq!(*spy.popups.lock().unwrap(), vec![Some((10.0, 20.5)), None]);
    assert_eq!(run(&app, "menu.popup", json!([[{"label": "A", "id": "a"}], {"x": 1}])).unwrap_err().code, "invalid");
    assert_eq!(run(&app, "menu.popup", json!([[{"label": "A", "id": "a"}], {"x": "1", "y": 2}])).unwrap_err().code, "invalid");
    assert_eq!(run(&app, "window.minimize", json!([])).unwrap(), json!(true));
    assert_eq!(run(&app, "window.toggleMaximize", json!([])).unwrap(), json!(true));
    assert_eq!(run(&app, "window.minimize", json!([1])).unwrap_err().code, "invalid");
    assert_eq!(spy.window_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn notify_is_checked_after_the_permission() {
    use pane_host::bridge::notify::parse;
    let n = parse(&[json!({"title": "Hi", "body": "there", "silent": true, "id": "n1"})]).unwrap();
    assert_eq!((n.title.as_str(), n.body.as_str(), n.silent, n.id.as_deref()), ("Hi", "there", true, Some("n1")));
    for bad in [json!({}), json!({"title": ""}), json!({"title": 5}), json!({"title": "x", "silent": "yes"}), json!({"title": "x".repeat(201)}), json!("Hi")] {
        assert_eq!(parse(std::slice::from_ref(&bad)).unwrap_err().code, "invalid", "{bad}");
    }
    // Declared and allowed, but this Ui cannot show one.
    let dir = tempfile::tempdir().unwrap();
    let m = parse_manifest(r#"{"id":"n","name":"N","version":"1.0.0","publisher":{"name":"Acme","domain":"acme.example"},"permissions":["notifications"]}"#).unwrap();
    std::fs::create_dir_all(dir.path().join("n")).unwrap();
    std::fs::write(dir.path().join("n").join("permissions.json"), r#"{"notifications": true}"#).unwrap();
    let app = AppContext::new(m, app_key("acme.example", "n"), dir.path().join("n"));
    assert_eq!(run(&app, "notify", json!([{"title": "Hi"}])).unwrap_err().code, "failed");
}
