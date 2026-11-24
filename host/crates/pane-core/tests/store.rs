use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ed25519_dalek::{Signer as _, SigningKey};
use flate2::write::GzEncoder;
use flate2::Compression;
use pane_core::store::{Store, StoreError};
use sha2::{Digest, Sha256};

const ID: &str = "store-app";
const SPKI_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];

fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

/// A signing key: `n` picks one of several fixed keys.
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

/// A local server standing in for the publisher's domain; `keys` can change between installs.
struct Domain {
    name: String,
    keys: Arc<Mutex<Vec<String>>>,
}
impl Domain {
    fn start(keys: &[&Key]) -> Domain {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let keys = Arc::new(Mutex::new(keys.iter().map(|k| k.hex()).collect::<Vec<_>>()));
        let shared = keys.clone();
        thread::spawn(move || {
            for req in server.incoming_requests() {
                let list = shared.lock().unwrap().iter().map(|k| format!("\"{k}\"")).collect::<Vec<_>>().join(",");
                let body = format!("{{\"format\":1,\"keys\":[{list}]}}");
                req.respond(tiny_http::Response::from_string(body)).unwrap();
            }
        });
        Domain { name: format!("127.0.0.1:{port}"), keys }
    }
    fn set_keys(&self, keys: &[&Key]) {
        *self.keys.lock().unwrap() = keys.iter().map(|k| k.hex()).collect();
    }
}

/// Writes a signed bundle (root layout) into `dir`.
fn make_bundle(dir: &Path, domain: &str, version: &str, key: Option<&Key>) {
    fs::create_dir_all(dir).unwrap();
    let manifest = format!(
        "{{\"id\":\"{ID}\",\"name\":\"Store App\",\"version\":\"{version}\",\"start\":\"index.html\",\
         \"publisher\":{{\"name\":\"Store Test\",\"domain\":\"{domain}\"}},\"connect\":[]}}"
    );
    fs::write(dir.join("pane.json"), manifest).unwrap();
    fs::write(dir.join("index.html"), "<!doctype html>\n").unwrap();
    if let Some(key) = key {
        sign(dir, version, key);
    }
}

fn sign(dir: &Path, version: &str, key: &Key) {
    let mut files = vec![];
    for name in ["index.html", "pane.json"] {
        files.push(serde_json::json!([name, format!("sha256:{}", sha_hex(&fs::read(dir.join(name)).unwrap()))]));
    }
    let signed = serde_json::json!({"format":1,"id":ID,"version":version,"publisher":null,"files":files}).to_string();
    let record = serde_json::json!({
        "format": 1,
        "publicKey": STANDARD.encode(key.der()),
        "signed": signed,
        "signature": STANDARD.encode(key.0.sign(signed.as_bytes()).to_bytes()),
    });
    fs::write(dir.join(".pane-signature.json"), record.to_string()).unwrap();
}

/// Packs `dir` into a .tar.gz at `out`, entries at the archive root.
fn pack(dir: &Path, out: &Path) {
    let gz = GzEncoder::new(fs::File::create(out).unwrap(), Compression::fast());
    let mut b = tar::Builder::new(gz);
    b.follow_symlinks(false);
    b.append_dir_all(".", dir).unwrap();
    b.into_inner().unwrap().finish().unwrap();
}

/// A raw tar entry with any name (the tar crate's builder refuses `..` and absolute paths).
fn raw_entry(b: &mut tar::Builder<GzEncoder<fs::File>>, name: &str, kind: tar::EntryType, link: Option<&str>, data: &[u8]) {
    let mut h = tar::Header::new_gnu();
    h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
    h.set_entry_type(kind);
    h.set_mode(0o644);
    h.set_size(data.len() as u64);
    if let Some(l) = link {
        h.set_link_name(l).unwrap();
    }
    h.set_cksum();
    b.append(&h, data).unwrap();
}

fn pack_with_extra(dir: &Path, out: &Path, extra: impl FnOnce(&mut tar::Builder<GzEncoder<fs::File>>)) {
    let gz = GzEncoder::new(fs::File::create(out).unwrap(), Compression::fast());
    let mut b = tar::Builder::new(gz);
    b.append_dir_all(".", dir).unwrap();
    extra(&mut b);
    b.into_inner().unwrap().finish().unwrap();
}

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    store: Store,
}
fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let store = Store::open_at(root.join("home")).unwrap().allow_localhost(true);
    Env { _tmp: tmp, root, store }
}
impl Env {
    /// Builds and packs a signed bundle; returns the archive path.
    fn archive(&self, name: &str, domain: &str, version: &str, key: Option<&Key>) -> PathBuf {
        let dir = self.root.join(format!("src-{name}"));
        make_bundle(&dir, domain, version, key);
        let out = self.root.join(format!("{name}.paneapp"));
        pack(&dir, &out);
        out
    }
    fn install(&self, archive: &Path) -> Result<pane_core::store::InstalledApp, StoreError> {
        let p = self.store.inspect(archive)?;
        self.store.install(p)
    }
    fn publishers(&self) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(self.root.join("home/publishers.json")).unwrap()).unwrap()
    }
}

#[test]
fn installs_good() {
    let e = env();
    let k = Key::new(1);
    let d = Domain::start(&[&k]);
    let a = e.archive("v1", &d.name, "1.0.0", Some(&k));
    let app = e.install(&a).unwrap();
    assert_eq!(app.manifest.id, ID);
    assert_eq!(app.publisher_domain, d.name);
    assert_eq!(app.app_key, pane_core::app_key::app_key(&d.name, ID));
    assert!(app.dir.ends_with("apps/store-app/1.0.0"));
    assert!(app.dir.join("index.html").is_file());
    let home = e.root.join("home");
    assert_eq!(fs::read_to_string(home.join("apps/store-app/current")).unwrap().trim(), "1.0.0");
    let p = e.publishers();
    assert_eq!(p[ID]["key"], k.hex());
    assert_eq!(p[ID]["domain"], d.name);
    assert_eq!(p[ID]["name"], "Store Test");
    assert!(p[ID]["since"].as_str().unwrap().ends_with('Z'));
    assert_eq!(e.store.list().len(), 1);
    assert_eq!(e.store.get(ID).unwrap().manifest.version, app.manifest.version);
    assert!(e.store.get("nope").is_none());
    assert!(e.store.get("../etc").is_none());
}

#[test]
fn refuses_unsigned() {
    let e = env();
    let k = Key::new(1);
    let d = Domain::start(&[&k]);
    let a = e.archive("u", &d.name, "1.0.0", None);
    let err = e.install(&a).unwrap_err();
    assert!(matches!(err, StoreError::Signature(_)), "{err}");
    assert!(e.store.list().is_empty());
}

#[test]
fn refuses_dotdot_entry() {
    let e = env();
    let k = Key::new(1);
    let d = Domain::start(&[&k]);
    let dir = e.root.join("src");
    make_bundle(&dir, &d.name, "1.0.0", Some(&k));
    let out = e.root.join("bad.paneapp");
    pack_with_extra(&dir, &out, |b| raw_entry(b, "../evil.txt", tar::EntryType::Regular, None, b"x"));
    let err = e.store.inspect(&out).unwrap_err();
    assert!(matches!(err, StoreError::Archive(_)), "{err}");
    assert!(!e.root.join("home/evil.txt").exists() && !e.root.join("home/tmp/../evil.txt").exists());
}

#[test]
fn refuses_absolute_entry() {
    let e = env();
    let k = Key::new(1);
    let d = Domain::start(&[&k]);
    let dir = e.root.join("src");
    make_bundle(&dir, &d.name, "1.0.0", Some(&k));
    let target = e.root.join("abs-target.txt");
    let out = e.root.join("bad.paneapp");
    let name = target.to_str().unwrap().to_string();
    pack_with_extra(&dir, &out, |b| raw_entry(b, &name, tar::EntryType::Regular, None, b"x"));
    let err = e.store.inspect(&out).unwrap_err();
    assert!(matches!(err, StoreError::Archive(_)), "{err}");
    assert!(!target.exists());
}

#[test]
fn refuses_symlink_entry() {
    let e = env();
    let k = Key::new(1);
    let d = Domain::start(&[&k]);
    let dir = e.root.join("src");
    make_bundle(&dir, &d.name, "1.0.0", Some(&k));
    for (name, kind) in [("link", tar::EntryType::Symlink), ("hard", tar::EntryType::Link), ("dev", tar::EntryType::Char)] {
        let out = e.root.join(format!("bad-{name}.paneapp"));
        pack_with_extra(&dir, &out, |b| raw_entry(b, name, kind, Some("index.html"), b""));
        let err = e.store.inspect(&out).unwrap_err();
        assert!(matches!(err, StoreError::Archive(_)), "{name}: {err}");
    }
}

#[test]
fn refuses_symlinked_signature_file() {
    let e = env();
    let k = Key::new(1);
    let d = Domain::start(&[&k]);
    let dir = e.root.join("src");
    make_bundle(&dir, &d.name, "1.0.0", None);
    let sig = e.root.join("real-sig.json");
    sign(&dir, "1.0.0", &k);
    fs::rename(dir.join(".pane-signature.json"), &sig).unwrap();
    std::os::unix::fs::symlink(&sig, dir.join(".pane-signature.json")).unwrap();
    let out = e.root.join("bad.paneapp");
    let gz = GzEncoder::new(fs::File::create(&out).unwrap(), Compression::fast());
    let mut b = tar::Builder::new(gz);
    b.follow_symlinks(false);
    b.append_dir_all(".", &dir).unwrap();
    b.into_inner().unwrap().finish().unwrap();
    let err = e.store.inspect(&out).unwrap_err();
    assert!(matches!(err, StoreError::Archive(_)), "{err}");
}

#[test]
fn refuses_older_version() {
    let e = env();
    let k = Key::new(1);
    let d = Domain::start(&[&k]);
    e.install(&e.archive("v2", &d.name, "2.0.0", Some(&k))).unwrap();
    for v in ["1.9.0", "2.0.0"] {
        let err = e.install(&e.archive("old", &d.name, v, Some(&k))).unwrap_err();
        assert!(matches!(err, StoreError::NotNewer { .. }), "{err}");
    }
    e.install(&e.archive("v3", &d.name, "2.1.0", Some(&k))).unwrap();
    let home = e.root.join("home/apps/store-app");
    assert_eq!(fs::read_to_string(home.join("current")).unwrap().trim(), "2.1.0");
    assert!(home.join("2.0.0").is_dir(), "previous version kept");
}

#[test]
fn refuses_other_domain_same_id() {
    let e = env();
    let k = Key::new(1);
    let d1 = Domain::start(&[&k]);
    let d2 = Domain::start(&[&k]); // lists the same key, but is a different domain
    e.install(&e.archive("a", &d1.name, "1.0.0", Some(&k))).unwrap();
    let err = e.install(&e.archive("b", &d2.name, "1.1.0", Some(&k))).unwrap_err();
    assert!(matches!(err, StoreError::DomainChanged { .. }), "{err}");
    assert_eq!(e.publishers()[ID]["domain"], d1.name);
}

#[test]
fn allows_rotated_key_listed_by_domain() {
    let e = env();
    let (k1, k2) = (Key::new(1), Key::new(2));
    let d = Domain::start(&[&k1]);
    e.install(&e.archive("a", &d.name, "1.0.0", Some(&k1))).unwrap();
    d.set_keys(&[&k1, &k2]);
    let app = e.install(&e.archive("b", &d.name, "1.1.0", Some(&k2))).unwrap();
    assert_eq!(e.publishers()[ID]["key"], k2.hex());
    assert_eq!(app.app_key, pane_core::app_key::app_key(&d.name, ID), "origin survives rotation");
}

#[test]
fn refuses_rotated_key_not_listed() {
    let e = env();
    let (k1, k2) = (Key::new(1), Key::new(2));
    let d = Domain::start(&[&k1]);
    e.install(&e.archive("a", &d.name, "1.0.0", Some(&k1))).unwrap();
    let err = e.install(&e.archive("b", &d.name, "1.1.0", Some(&k2))).unwrap_err();
    assert!(matches!(err, StoreError::Domain(_)), "{err}");
    assert_eq!(e.publishers()[ID]["key"], k1.hex());
    assert_eq!(e.store.get(ID).unwrap().manifest.version.to_string(), "1.0.0");
}

#[test]
fn uninstall_keeps_data_unless_purge() {
    let e = env();
    let k = Key::new(1);
    let d = Domain::start(&[&k]);
    e.install(&e.archive("a", &d.name, "1.0.0", Some(&k))).unwrap();
    let data = e.root.join("home/data").join(ID);
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("db"), "x").unwrap();
    e.store.uninstall(ID, false).unwrap();
    assert!(e.store.get(ID).is_none());
    assert!(data.join("db").exists());
    assert!(e.publishers().get(ID).is_some(), "publisher kept so the id stays bound");
    e.install(&e.archive("b", &d.name, "1.0.0", Some(&k))).unwrap();
    e.store.uninstall(ID, true).unwrap();
    assert!(!data.exists());
    assert!(e.publishers().get(ID).is_none(), "purge forgets the publisher");
}

#[test]
fn inspect_writes_nothing_outside_tmp() {
    let e = env();
    let k = Key::new(1);
    let d = Domain::start(&[&k]);
    let a = e.archive("a", &d.name, "1.0.0", Some(&k));
    let p = e.store.inspect(&a).unwrap();
    assert!(p.dir.starts_with(e.root.join("home/tmp")));
    let names: Vec<_> = fs::read_dir(e.root.join("home")).unwrap().map(|x| x.unwrap().file_name()).collect();
    assert_eq!(names, vec![std::ffi::OsString::from("tmp")]);
    // A refused archive leaves nothing behind either.
    let bad = e.archive("bad", &d.name, "1.0.0", None);
    assert!(e.store.inspect(&bad).is_err());
    assert_eq!(fs::read_dir(e.root.join("home/tmp")).unwrap().count(), 1);
}

#[test]
fn damaged_publishers_json_stops_install() {
    let e = env();
    let k = Key::new(1);
    let d = Domain::start(&[&k]);
    let home = e.root.join("home");
    fs::create_dir_all(&home).unwrap();
    let a = e.archive("a", &d.name, "1.0.0", Some(&k));
    for bad in ["not json", "[]", "{\"store-app\":{\"key\":1}}"] {
        fs::write(home.join("publishers.json"), bad).unwrap();
        let err = e.install(&a).unwrap_err();
        assert!(matches!(err, StoreError::PublishersDamaged(_)), "{bad}: {err}");
        assert!(e.store.list().is_empty());
        assert_eq!(fs::read_to_string(home.join("publishers.json")).unwrap(), bad, "file left alone");
    }
}

#[test]
fn prune_old_versions_keeps_current_and_staged() {
    let e = env();
    let k = Key::new(1);
    let d = Domain::start(&[&k]);
    e.install(&e.archive("v1", &d.name, "1.0.0", Some(&k))).unwrap();
    e.install(&e.archive("v2", &d.name, "1.1.0", Some(&k))).unwrap();
    e.install(&e.archive("v3", &d.name, "2.0.0", Some(&k))).unwrap();
    let app_dir = e.root.join("home/apps").join(ID);
    // Things that are not old versions stay: a staged update, its marker, other names.
    fs::create_dir_all(app_dir.join("staged")).unwrap();
    fs::write(app_dir.join("staged.json"), "{}").unwrap();
    fs::create_dir_all(app_dir.join("notes")).unwrap();
    // A link named like a version is removed as a link only; its target is untouched.
    let outside = e.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "x").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, app_dir.join("0.9.0")).unwrap();

    let mut removed = e.store.prune_old_versions(ID).unwrap();
    removed.sort();
    #[cfg(unix)]
    assert_eq!(removed, ["0.9.0", "1.0.0", "1.1.0"]);
    assert!(!app_dir.join("1.0.0").exists() && !app_dir.join("1.1.0").exists());
    assert!(app_dir.join("2.0.0/index.html").is_file());
    assert!(app_dir.join("staged").is_dir() && app_dir.join("staged.json").is_file() && app_dir.join("notes").is_dir());
    assert!(outside.join("keep.txt").is_file());
    assert_eq!(e.store.get(ID).unwrap().manifest.version.to_string(), "2.0.0");
    // Nothing installed, an unsafe id, or nothing to prune: no error, nothing removed.
    assert!(e.store.prune_old_versions(ID).unwrap().is_empty());
    assert!(e.store.prune_old_versions("nope").unwrap().is_empty());
    assert!(e.store.prune_old_versions("../x").unwrap().is_empty());
}
