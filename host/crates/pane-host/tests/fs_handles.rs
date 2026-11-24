use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use pane_core::app_key;
use pane_core::manifest::parse_manifest;
use pane_host::bridge::fs_handles::{FileHandles, MAX_FILE_BYTES};
use pane_host::bridge::{dispatch, AppContext, BridgeError, BridgeResult, Call, MessageSpec, OpenWindow, Permission, Ui};
use serde_json::{json, Value};

/// A person who says yes to everything.
struct Yes;
impl Ui for Yes {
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
        Ok(true)
    }
}

fn app(data: &Path, id: &str) -> AppContext {
    let m = parse_manifest(&format!(
        r#"{{"id":"{id}","name":"App {id}","version":"1.0.0","publisher":{{"name":"Acme","domain":"acme.example"}},"permissions":["files"]}}"#
    ))
    .unwrap();
    AppContext::new(m, app_key("acme.example", id), data.join(id)).with_ui(Arc::new(Yes))
}

fn run(app: &AppContext, method: &str, args: Value) -> BridgeResult {
    dispatch(app, Call { id: 1, method: method.to_string(), args: args.as_array().unwrap().clone() })
}

fn picked(app: &AppContext, path: &Path) -> Value {
    app.handles.grant(path.to_path_buf()).unwrap().to_json()
}

#[test]
fn forged_handle_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let a = app(dir.path(), "a");
    let real = dir.path().join("note.txt");
    fs::write(&real, "secret").unwrap();
    let _legit = picked(&a, &real);
    for forged in [
        json!({"handle": "0123456789abcdef0123456789abcdef", "name": "note.txt"}),
        json!({"handle": "", "name": "x"}),
        json!({"handle": 12, "name": "x"}),
        json!({"name": "note.txt"}),
        json!({"handle": real.to_string_lossy(), "name": "x"}),
        json!({"path": real.to_string_lossy()}),
        json!("0123456789abcdef0123456789abcdef"),
        json!(null),
    ] {
        for method in ["fs.read", "fs.write"] {
            let args = if method == "fs.read" { json!([forged]) } else { json!([forged, "overwritten"]) };
            let e = run(&a, method, args).unwrap_err();
            assert_eq!((method, &forged, e.code), (method, &forged, "invalid"));
        }
    }
    assert_eq!(fs::read_to_string(&real).unwrap(), "secret");
    assert_eq!(run(&a, "shell.showItemInFolder", json!([{"handle": "00112233445566778899aabbccddeeff"}])).unwrap_err().code, "invalid");
}

#[test]
fn handle_from_app_a_invalid_in_app_b() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (app(dir.path(), "a"), app(dir.path(), "b"));
    let file = dir.path().join("only-for-a.txt");
    fs::write(&file, "a's file").unwrap();
    let handle = picked(&a, &file);
    assert_eq!(run(&a, "fs.read", json!([handle])).unwrap(), json!("a's file"));
    assert_eq!(run(&b, "fs.read", json!([handle])).unwrap_err().code, "invalid");
    assert_eq!(run(&b, "fs.write", json!([handle, "taken"])).unwrap_err().code, "invalid");
    assert_eq!(fs::read_to_string(&file).unwrap(), "a's file");
}

#[test]
fn write_over_100mb_failed() {
    let dir = tempfile::tempdir().unwrap();
    let a = app(dir.path(), "a");
    let file = dir.path().join("out.txt");
    fs::write(&file, "before").unwrap();
    let handle = picked(&a, &file);
    let big = "x".repeat(MAX_FILE_BYTES as usize + 1);
    let e = run(&a, "fs.write", json!([handle, big])).unwrap_err();
    assert_eq!(e.code, "failed");
    assert!(e.message.contains("100 MB"), "{}", e.message);
    assert_eq!(fs::read_to_string(&file).unwrap(), "before", "a refused write leaves the file alone");
    // Bytes, too: refused from the size of the base64 text, before decoding.
    let bytes = STANDARD.encode(vec![0u8; MAX_FILE_BYTES as usize + 1]);
    assert_eq!(run(&a, "fs.write", json!([handle, {"base64": bytes}])).unwrap_err().code, "failed");
}

#[test]
fn read_over_100mb_failed_before_reading_it() {
    let dir = tempfile::tempdir().unwrap();
    let a = app(dir.path(), "a");
    // A sparse file: the size is there, the data is not on disk. Reading it would take 100 MB of memory.
    let file = dir.path().join("huge.bin");
    fs::File::create(&file).unwrap().set_len(MAX_FILE_BYTES + 1).unwrap();
    let e = run(&a, "fs.read", json!([picked(&a, &file), {"as": "bytes"}])).unwrap_err();
    assert_eq!(e.code, "failed");
    assert!(e.message.contains("100 MB"), "{}", e.message);
    // Exactly at the cap is fine.
    fs::File::create(&file).unwrap().set_len(1024).unwrap();
    assert_eq!(run(&a, "fs.read", json!([picked(&a, &file), {"as": "bytes"}])).unwrap().as_str().unwrap().len(), 1024 / 3 * 4 + 4);
}

#[test]
fn the_read_is_bounded_even_when_the_size_lies() {
    // /dev/zero is "a file" with size 0 to some checks; it is not a regular file here.
    let dir = tempfile::tempdir().unwrap();
    let a = app(dir.path(), "a");
    let e = run(&a, "fs.read", json!([picked(&a, Path::new("/dev/zero"))])).unwrap_err();
    assert_eq!(e.code, "failed");
    let e = run(&a, "fs.read", json!([picked(&a, dir.path())])).unwrap_err();
    assert_eq!(e.code, "failed");
    assert_eq!(pane_host::bridge::fs_handles::read_limited(Path::new("/dev/zero"), 10).unwrap_err().code, "failed");
}

#[test]
fn text_and_bytes_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let a = app(dir.path(), "a");
    let file = dir.path().join("note.md");
    let h = picked(&a, &file);
    assert_eq!(run(&a, "fs.write", json!([h, "h\u{e9}llo \u{1f600}"])).unwrap(), json!(true));
    assert_eq!(run(&a, "fs.read", json!([h])).unwrap(), json!("h\u{e9}llo \u{1f600}"));
    assert_eq!(run(&a, "fs.read", json!([h, {"as": "text"}])).unwrap(), json!("h\u{e9}llo \u{1f600}"));
    let raw = [0u8, 255, 254, 1, 2];
    run(&a, "fs.write", json!([h, {"base64": STANDARD.encode(raw)}])).unwrap();
    assert_eq!(fs::read(&file).unwrap(), raw);
    assert_eq!(run(&a, "fs.read", json!([h, {"as": "bytes"}])).unwrap(), json!(STANDARD.encode(raw)));
    assert_eq!(run(&a, "fs.read", json!([h])).unwrap_err().code, "failed", "not UTF-8 text");
    assert_eq!(run(&a, "fs.read", json!([h, {"as": "hex"}])).unwrap_err().code, "invalid");
    assert_eq!(run(&a, "fs.write", json!([h, {"base64": "***"}])).unwrap_err().code, "invalid");
    assert_eq!(run(&a, "fs.write", json!([h, 5])).unwrap_err().code, "invalid");
}

#[test]
fn writes_are_atomic_and_keep_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let a = app(dir.path(), "a");
    let file = dir.path().join("keep.txt");
    fs::write(&file, "old").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    run(&a, "fs.write", json!([picked(&a, &file), "new"])).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
    let names: Vec<String> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert!(!names.iter().any(|n| n.contains(".tmp")), "{names:?}");
    // A symlink is written through, not replaced.
    let link = dir.path().join("link.txt");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    run(&a, "fs.write", json!([picked(&a, &link), "via link"])).unwrap();
    assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(&file).unwrap(), "via link");
    // A folder is not a file.
    assert_eq!(run(&a, "fs.write", json!([picked(&a, dir.path()), "x"])).unwrap_err().code, "failed");
}

#[test]
fn handles_are_128_random_bits_and_never_repeat() {
    let handles = FileHandles::default();
    let mut seen = HashSet::new();
    for i in 0..2000 {
        let r = handles.grant(PathBuf::from(format!("/tmp/f{i}"))).unwrap();
        assert_eq!(r.handle.len(), 32, "128 bits as hex");
        assert!(r.handle.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{}", r.handle);
        assert_eq!(r.name, format!("f{i}"));
        assert!(seen.insert(r.handle));
    }
    // Not a counter: ids do not share a long prefix.
    let prefixes: HashSet<_> = seen.iter().map(|h| &h[..8]).collect();
    assert!(prefixes.len() > 1900, "{} distinct 32-bit prefixes", prefixes.len());
    assert_eq!(handles.grant(PathBuf::from("relative/path")).unwrap_err().code, "failed");
}

#[test]
fn files_need_the_permission() {
    let dir = tempfile::tempdir().unwrap();
    let m = parse_manifest(r#"{"id":"c","name":"C","version":"1.0.0","publisher":{"name":"Acme","domain":"acme.example"}}"#).unwrap();
    let c = AppContext::new(m, app_key("acme.example", "c"), dir.path().join("c")).with_ui(Arc::new(Yes));
    let file = dir.path().join("f.txt");
    fs::write(&file, "x").unwrap();
    let h = picked(&c, &file);
    assert_eq!(run(&c, "fs.read", json!([h])).unwrap_err().code, "permission");
    assert_eq!(run(&c, "fs.write", json!([h, "y"])).unwrap_err().code, "permission");
    assert_eq!(fs::read_to_string(&file).unwrap(), "x");
}

#[test]
fn dialog_open_and_save_hand_out_handles_not_paths() {
    use std::sync::Mutex;
    struct Picker(PathBuf, Mutex<Vec<String>>);
    impl Ui for Picker {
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
            Ok(true)
        }
        fn pick_files(&self, spec: pane_host::bridge::OpenSpec) -> Result<Option<Vec<PathBuf>>, BridgeError> {
            self.1.lock().unwrap().push(format!("{:?} {}", spec.filters, spec.multiple));
            Ok(Some(vec![self.0.clone()]))
        }
        fn pick_save(&self, spec: pane_host::bridge::SaveSpec) -> Result<Option<PathBuf>, BridgeError> {
            self.1.lock().unwrap().push(format!("{:?}", spec.default_name));
            Ok(Some(self.0.clone()))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("picked.txt");
    fs::write(&file, "from the picker").unwrap();
    let ui = Arc::new(Picker(file.clone(), Mutex::new(Vec::new())));
    let a = app(dir.path(), "a").with_ui(ui.clone());
    let opened = run(&a, "dialog.open", json!([{"filters": [{"name": "Text", "extensions": ["txt", ".md"]}], "multiple": true}])).unwrap();
    assert_eq!(opened[0]["name"], "picked.txt");
    assert!(!opened.to_string().contains(dir.path().to_str().unwrap()), "the page never sees the folder: {opened}");
    assert_eq!(run(&a, "fs.read", json!([opened[0]])).unwrap(), json!("from the picker"));
    let saved = run(&a, "dialog.save", json!([{"defaultName": "out.txt"}])).unwrap();
    assert_eq!(saved["name"], "picked.txt");
    assert_eq!(run(&a, "fs.write", json!([saved, "written"])).unwrap(), json!(true));
    assert_eq!(fs::read_to_string(&file).unwrap(), "written");
    assert_eq!(ui.1.lock().unwrap()[0], "[FileFilter { name: \"Text\", extensions: [\"txt\", \"md\"] }] true");
    // Bad options are refused before any panel opens.
    for bad in [json!([{"filters": "txt"}]), json!([{"filters": [{"name": "x", "extensions": ["../x"]}]}]), json!([{"multiple": "yes"}]), json!([5])] {
        assert_eq!(run(&a, "dialog.open", bad).unwrap_err().code, "invalid");
    }
    for bad in [json!([{"defaultName": "../x"}]), json!([{"defaultName": "a/b"}]), json!([{"defaultName": ".."}])] {
        assert_eq!(run(&a, "dialog.save", bad).unwrap_err().code, "invalid");
    }
    assert_eq!(ui.1.lock().unwrap().len(), 2);
}
