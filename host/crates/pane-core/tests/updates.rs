use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ed25519_dalek::{Signer as _, SigningKey};
use flate2::write::GzEncoder;
use flate2::Compression;
use pane_core::store::{Store, StoreError};
use pane_core::updates::{apply_staged, check, check_if_due, download, due_for_check, record_check, UpdateError};
use sha2::{Digest, Sha256};

const ID: &str = "upd-app";
const SPKI_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];

fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

struct Key(SigningKey);
impl Key {
    fn new(n: u8) -> Key {
        Key(SigningKey::from_bytes(&[n; 32]))
    }
    fn der(&self) -> Vec<u8> {
        let mut d = SPKI_PREFIX.to_vec();
        d.extend_from_slice(self.0.verifying_key().as_bytes());
        d
    }
    fn hex(&self) -> String {
        sha_hex(&self.der())
    }
}

#[derive(Default)]
struct State {
    keys: Vec<String>,
    latest: Option<String>,
    bundle: Vec<u8>,
}

/// One local server standing in for the publisher's domain, update file and download host.
struct Server {
    name: String,
    state: Arc<Mutex<State>>,
    domain_down: Arc<AtomicBool>,
}
impl Server {
    fn start(key: &Key) -> Server {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let state = Arc::new(Mutex::new(State { keys: vec![key.hex()], ..Default::default() }));
        let down = Arc::new(AtomicBool::new(false));
        let (s, d) = (state.clone(), down.clone());
        thread::spawn(move || {
            for req in server.incoming_requests() {
                let url = req.url().to_string();
                let st = s.lock().unwrap();
                let resp = match url.as_str() {
                    "/.well-known/pane.json" if d.load(Ordering::SeqCst) => tiny_http::Response::from_string("down").with_status_code(503).boxed(),
                    "/.well-known/pane.json" => {
                        let list = st.keys.iter().map(|k| format!("\"{k}\"")).collect::<Vec<_>>().join(",");
                        tiny_http::Response::from_string(format!("{{\"format\":1,\"keys\":[{list}]}}")).boxed()
                    }
                    "/latest.json" => match &st.latest {
                        Some(t) => tiny_http::Response::from_string(t.clone()).boxed(),
                        None => tiny_http::Response::from_string("none").with_status_code(404).boxed(),
                    },
                    "/app.paneapp" => tiny_http::Response::from_data(st.bundle.clone()).boxed(),
                    _ => tiny_http::Response::from_string("?").with_status_code(404).boxed(),
                };
                drop(st);
                let _ = req.respond(resp);
            }
        });
        Server { name: format!("127.0.0.1:{port}"), state, domain_down: down }
    }
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.name)
    }
    /// Publishes `bundle` and a latest.json for `version`.
    fn publish(&self, version: &str, bundle: Vec<u8>, sha: Option<String>) {
        let mut st = self.state.lock().unwrap();
        let sha = sha.map(|s| format!(",\"sha256\":\"{s}\"")).unwrap_or_default();
        st.latest = Some(format!("{{\"version\":\"{version}\",\"url\":\"{}\",\"notes\":\"Fixes.\"{sha}}}", self.url("/app.paneapp")));
        st.bundle = bundle;
    }
    fn set_latest(&self, text: &str) {
        self.state.lock().unwrap().latest = Some(text.to_string());
    }
}

fn make_bundle(dir: &Path, id: &str, domain: &str, updates: &str, version: &str, key: &Key) {
    fs::create_dir_all(dir).unwrap();
    let manifest = format!(
        "{{\"id\":\"{id}\",\"name\":\"Upd App\",\"version\":\"{version}\",\"start\":\"index.html\",\"updates\":\"{updates}\",\
         \"publisher\":{{\"name\":\"Upd Test\",\"domain\":\"{domain}\"}},\"connect\":[]}}"
    );
    fs::write(dir.join("pane.json"), manifest).unwrap();
    fs::write(dir.join("index.html"), "<!doctype html>\n").unwrap();
    let mut files = vec![];
    for name in ["index.html", "pane.json"] {
        files.push(serde_json::json!([name, format!("sha256:{}", sha_hex(&fs::read(dir.join(name)).unwrap()))]));
    }
    let signed = serde_json::json!({"format":1,"id":id,"version":version,"publisher":null,"files":files}).to_string();
    let record = serde_json::json!({
        "format": 1,
        "publicKey": STANDARD.encode(key.der()),
        "signed": signed,
        "signature": STANDARD.encode(key.0.sign(signed.as_bytes()).to_bytes()),
    });
    fs::write(dir.join(".pane-signature.json"), record.to_string()).unwrap();
}

fn pack(dir: &Path) -> Vec<u8> {
    let mut b = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    b.append_dir_all(".", dir).unwrap();
    b.into_inner().unwrap().finish().unwrap()
}

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    srv: Server,
    key: Key,
}
fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let store = Store::open_at(root.join("home")).unwrap().allow_localhost(true);
    let key = Key::new(1);
    let srv = Server::start(&key);
    Env { _tmp: tmp, root, store, srv, key }
}
impl Env {
    fn bundle_for(&self, id: &str, version: &str) -> Vec<u8> {
        let dir = self.root.join(format!("src-{id}-{version}"));
        make_bundle(&dir, id, &self.srv.name, &self.srv.url("/latest.json"), version, &self.key);
        pack(&dir)
    }
    fn bundle(&self, version: &str) -> Vec<u8> {
        self.bundle_for(ID, version)
    }
    /// Installs `version` directly from an archive.
    fn install(&self, version: &str) {
        let f = self.root.join(format!("install-{version}.paneapp"));
        fs::write(&f, self.bundle(version)).unwrap();
        let p = self.store.inspect(&f).unwrap();
        self.store.install(p).unwrap();
    }
    fn app_dir(&self) -> PathBuf {
        self.root.join("home/apps").join(ID)
    }
    fn staged_version(&self) -> Option<String> {
        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(self.app_dir().join("staged/pane.json")).ok()?).ok()?;
        Some(v["version"].as_str().unwrap().to_string())
    }
    fn installed_version(&self) -> String {
        self.store.get(ID).unwrap().manifest.version.to_string()
    }
    fn tmp_is_clean(&self) -> bool {
        match fs::read_dir(self.root.join("home/tmp")) {
            Ok(rd) => rd.count() == 0,
            Err(_) => true,
        }
    }
}

#[test]
fn no_update_when_same_version() {
    let e = env();
    e.install("1.0.0");
    e.srv.publish("1.0.0", e.bundle("1.0.0"), None);
    let info = check(&e.store, ID).unwrap();
    assert!(!info.available);
    assert_eq!(info.version, "1.0.0");
}

#[test]
fn update_available() {
    let e = env();
    e.install("1.0.0");
    e.srv.publish("1.1.0", e.bundle("1.1.0"), None);
    let info = check(&e.store, ID).unwrap();
    assert!(info.available);
    assert_eq!(info.version, "1.1.0");
    assert_eq!(info.notes.as_deref(), Some("Fixes."));
}

#[test]
fn bad_update_file_messages_surface() {
    let e = env();
    e.install("1.0.0");
    e.srv.set_latest("[]");
    let err = check(&e.store, ID).unwrap_err();
    assert!(err.to_string().contains("The update file must contain a JSON object."), "{err}");
    let e2 = env();
    e2.install("1.0.0");
    let err = check(&e2.store, ID).unwrap_err(); // latest.json answers 404
    assert!(matches!(err, UpdateError::Net(_)), "{err}");
}

#[test]
fn download_stages_and_apply_installs() {
    let e = env();
    e.install("1.0.0");
    let bundle = e.bundle("1.1.0");
    e.srv.publish("1.1.0", bundle.clone(), Some(sha_hex(&bundle)));
    assert!(!apply_staged(&e.store, ID).unwrap(), "nothing staged yet");
    let seen = Mutex::new(vec![]);
    download(&e.store, ID, |f| seen.lock().unwrap().push(f)).unwrap();
    assert_eq!(e.staged_version().as_deref(), Some("1.1.0"));
    assert_eq!(e.installed_version(), "1.0.0", "installed untouched until apply");
    let seen = seen.into_inner().unwrap();
    assert!(seen.last() == Some(&1.0) && seen.iter().all(|f| (0.0..=1.0).contains(f)), "{seen:?}");
    assert!(e.tmp_is_clean(), "no downloads or unpacks left in tmp");

    assert!(apply_staged(&e.store, ID).unwrap());
    assert_eq!(e.installed_version(), "1.1.0");
    assert!(!e.app_dir().join("staged").exists());
    assert!(e.app_dir().join("1.0.0").is_dir(), "previous version kept");
    assert!(!apply_staged(&e.store, ID).unwrap(), "applied once");
}

#[test]
fn sha256_mismatch_refused() {
    let e = env();
    e.install("1.0.0");
    e.srv.publish("1.1.0", e.bundle("1.1.0"), Some("0".repeat(64)));
    let err = download(&e.store, ID, |_| {}).unwrap_err();
    assert!(matches!(err, UpdateError::HashMismatch), "{err}");
    assert!(e.staged_version().is_none());
    assert_eq!(e.installed_version(), "1.0.0");
    assert!(e.tmp_is_clean());
}

#[test]
fn domain_unreachable_keeps_installed_and_staged_empty() {
    let e = env();
    e.install("1.0.0");
    e.srv.publish("1.1.0", e.bundle("1.1.0"), None);
    e.srv.domain_down.store(true, Ordering::SeqCst);
    let err = download(&e.store, ID, |_| {}).unwrap_err();
    assert!(matches!(err, UpdateError::Store(StoreError::Domain(_))), "{err}");
    assert!(e.staged_version().is_none());
    assert!(!e.app_dir().join("staged").exists());
    assert_eq!(e.installed_version(), "1.0.0");
    assert!(e.tmp_is_clean());
    // The update waits and is retried: once the domain is back it stages.
    e.srv.domain_down.store(false, Ordering::SeqCst);
    download(&e.store, ID, |_| {}).unwrap();
    assert_eq!(e.staged_version().as_deref(), Some("1.1.0"));
}

#[test]
fn failed_download_keeps_previous_staged() {
    let e = env();
    e.install("1.0.0");
    e.srv.publish("1.1.0", e.bundle("1.1.0"), None);
    download(&e.store, ID, |_| {}).unwrap();
    e.srv.publish("1.2.0", e.bundle("1.2.0"), Some("f".repeat(64)));
    assert!(download(&e.store, ID, |_| {}).is_err());
    assert_eq!(e.staged_version().as_deref(), Some("1.1.0"), "previous staged update untouched");
    e.srv.publish("1.2.0", e.bundle("1.2.0"), None);
    download(&e.store, ID, |_| {}).unwrap();
    assert_eq!(e.staged_version().as_deref(), Some("1.2.0"), "newer staged replaces older");
    assert!(apply_staged(&e.store, ID).unwrap());
    assert_eq!(e.installed_version(), "1.2.0");
}

#[test]
fn update_for_other_id_refused() {
    let e = env();
    e.install("1.0.0");
    // latest.json is fine, but the bundle it points to is another app.
    e.srv.publish("1.1.0", e.bundle_for("other-app", "1.1.0"), None);
    let err = download(&e.store, ID, |_| {}).unwrap_err();
    assert!(matches!(err, UpdateError::WrongApp { .. }), "{err}");
    assert!(e.staged_version().is_none() && !e.app_dir().join("staged").exists());
    assert!(e.tmp_is_clean());
    assert_eq!(e.installed_version(), "1.0.0");
    // A bundle whose version differs from what latest.json promised is refused too.
    e.srv.publish("1.1.0", e.bundle("1.5.0"), None);
    let err = download(&e.store, ID, |_| {}).unwrap_err();
    assert!(matches!(err, UpdateError::VersionMismatch { .. }), "{err}");
    assert!(!e.app_dir().join("staged").exists());
}

#[test]
fn download_refuses_when_not_newer() {
    let e = env();
    e.install("1.0.0");
    e.srv.publish("1.0.0", e.bundle("1.0.0"), None);
    let err = download(&e.store, ID, |_| {}).unwrap_err();
    assert!(matches!(err, UpdateError::UpToDate(_)), "{err}");
}

#[test]
fn daily_check_gate() {
    let e = env();
    e.install("1.0.0");
    e.srv.publish("1.1.0", e.bundle("1.1.0"), None);
    let t0 = 1_800_000_000u64;
    assert!(due_for_check(&e.store, ID, t0), "never checked");
    let info = check_if_due(&e.store, ID, t0).unwrap().expect("ran");
    assert!(info.available);
    assert!(!due_for_check(&e.store, ID, t0 + 3600));
    assert!(check_if_due(&e.store, ID, t0 + 3600).unwrap().is_none(), "gated");
    assert!(!due_for_check(&e.store, ID, t0 + 86_399));
    assert!(due_for_check(&e.store, ID, t0 + 86_400));
    assert!(due_for_check(&e.store, "other", t0 + 3600), "per app");
    assert!(due_for_check(&e.store, ID, t0 - 10), "clock went backwards: due");
    assert!(e.root.join("home/update-state.json").is_file());
}

#[test]
fn failed_check_does_not_record() {
    let e = env();
    e.install("1.0.0"); // latest.json answers 404
    let t0 = 1_800_000_000u64;
    assert!(check_if_due(&e.store, ID, t0).is_err());
    assert!(due_for_check(&e.store, ID, t0 + 1), "a check that failed does not count");
}

#[test]
fn damaged_state_file_is_due() {
    let e = env();
    e.install("1.0.0");
    let t0 = 1_800_000_000u64;
    fs::write(e.root.join("home/update-state.json"), "{not json").unwrap();
    assert!(due_for_check(&e.store, ID, t0));
    record_check(&e.store, ID, t0).unwrap();
    assert!(!due_for_check(&e.store, ID, t0 + 5), "rewritten cleanly");
}

#[test]
fn unparsable_current_stops_install_and_apply() {
    let e = env();
    e.install("1.0.0");
    let bundle = e.bundle("1.1.0");
    e.srv.publish("1.1.0", bundle.clone(), None);
    download(&e.store, ID, |_| {}).unwrap();
    fs::write(e.app_dir().join("current"), "garbage\n").unwrap();
    let err = apply_staged(&e.store, ID).unwrap_err();
    assert!(matches!(err, UpdateError::Store(StoreError::CurrentUnreadable { .. })), "{err}");
    assert!(e.app_dir().join("1.0.0").is_dir(), "live version folder untouched");
    assert!(e.app_dir().join("staged").is_dir(), "staged kept");
    // The same through a plain install.
    let f = e.root.join("again.paneapp");
    fs::write(&f, bundle).unwrap();
    let err = e.store.inspect(&f).unwrap_err();
    assert!(matches!(err, StoreError::CurrentUnreadable { .. }), "{err}");
    // A missing `current` still means "no installed version".
    fs::remove_file(e.app_dir().join("current")).unwrap();
    let p = e.store.inspect(&f).unwrap();
    e.store.discard(p);
}
