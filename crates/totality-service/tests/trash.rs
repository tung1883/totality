//! Deleting and bringing back through the service: Mac disk image, FAT / exFAT / APFS vaults, PNG store. The Mac and
//! APFS-vault parts need `d_default.img` in APFS_TEST_DIR (default D:\VM) and are skipped without it.
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use totality_service::*;

struct Env {
    dir: PathBuf,
    svc: Service,
    /// jobs that ended otherwise than well
    failed: Arc<Mutex<Vec<Value>>>,
}

impl Env {
    fn new(tag: &str) -> Env {
        let dir = std::env::temp_dir().join(format!("totality-trash-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let failed: Arc<Mutex<Vec<Value>>> = Arc::default();
        let log = failed.clone();
        let svc = Service::new(
            dir.join("app"),
            Arc::new(move |name: &str, v: Value| {
                if name == "job:update" && matches!(v["phase"].as_str(), Some("failed" | "cancelled")) {
                    log.lock().unwrap().push(v);
                }
            }),
        );
        Env { dir, svc, failed }
    }
    /// Copy PC files into `location` and wait for it.
    fn put(&self, files: &[(&str, &str)], location: &str, path: &str) {
        let src = self.dir.join("src");
        let _ = std::fs::remove_dir_all(&src);
        let mut top: Vec<String> = Vec::new();
        for (name, text) in files {
            let p = src.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
            let first = name.split('/').next().unwrap().to_string();
            if !top.contains(&first) {
                top.push(first);
            }
        }
        // a vault does not make the folder a copy goes into
        if !path.is_empty() && self.svc.list_dir(location, path).is_err() {
            self.svc.new_folder(location, "", path).unwrap();
        }
        let t = src.to_string_lossy().replace('\\', "/");
        let (drive, rest) = t.split_at(2);
        let from = PathRef { location: format!("pc:{drive}"), path: rest.trim_start_matches('/').to_string() };
        let id = self.svc.start_transfer(TransferReq { src: from, names: top, dst: PathRef { location: location.into(), path: path.into() }, policy: None }).unwrap();
        for _ in 0..2400 {
            if !self.svc.is_running(id) {
                std::thread::sleep(std::time::Duration::from_millis(25)); // the last event follows the end of the job
                assert!(self.failed.lock().unwrap().is_empty(), "{location} {path}: {:?}", self.failed.lock().unwrap());
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        panic!("the copy did not finish");
    }
    fn names(&self, location: &str, path: &str) -> Vec<String> {
        let mut v: Vec<String> = self.svc.list_dir(location, path).unwrap().into_iter().map(|e| e.name).collect();
        v.sort();
        v
    }
    fn text(&self, location: &str, path: &str) -> String {
        String::from_utf8(self.svc.read_bytes(location, path, 1000).unwrap_or_else(|e| panic!("{location} {path}: {e:?}; here: {:?}", self.names(location, "in")))).unwrap()
    }
    /// The id of the one listed item with this name.
    fn id(&self, name: &str) -> u64 {
        let all = self.svc.app_trash();
        let found: Vec<&Value> = all.iter().filter(|i| i["name"] == name).collect();
        assert_eq!(found.len(), 1, "{name}: {all:?}");
        found[0]["app_id"].as_u64().unwrap()
    }
    /// Nothing readable of the deleted files may be left on the PC.
    fn no_copy_on_the_pc(&self) {
        assert!(!self.dir.join("app/disk-trash").exists(), "a copy was made on the PC");
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

/// The same life for every kind of place: delete, see it listed, bring it back, delete for good.
fn round_trip(env: &Env, loc: &str) {
    env.put(&[("doc.txt", "first"), ("proj/a.txt", "alpha"), ("proj/sub/b.txt", "beta"), ("keep.txt", "kept")], loc, "in");
    assert_eq!(env.names(loc, "in"), ["doc.txt", "keep.txt", "proj"], "{loc}");
    env.svc.delete(loc, "in", &["doc.txt".into(), "proj".into()]).unwrap();
    assert_eq!(env.names(loc, "in"), ["keep.txt"], "{loc}");
    env.no_copy_on_the_pc();
    assert_eq!(env.svc.app_trash().len(), 2);
    assert!(env.names(loc, "").iter().all(|n| !n.contains("rash")), "the trash folder is not browsed: {:?}", env.names(loc, ""));

    // a folder comes back whole, to where it was
    env.svc.app_trash_restore(env.id("proj")).unwrap();
    assert_eq!(env.text(loc, "in/proj/sub/b.txt"), "beta");
    assert_eq!(env.text(loc, "in/proj/a.txt"), "alpha");

    // its name has been taken meanwhile: it comes back beside the new one
    env.put(&[("doc.txt", "second")], loc, "in");
    env.svc.app_trash_restore(env.id("doc.txt")).unwrap();
    assert_eq!(env.text(loc, "in/doc.txt"), "second");
    assert_eq!(env.text(loc, "in/doc (2).txt"), "first");
    assert!(env.svc.app_trash().is_empty());

    // the same name deleted twice stays two items; the folder it came from may be gone when it comes back
    env.svc.delete(loc, "in", &["doc.txt".into()]).unwrap();
    env.put(&[("doc.txt", "third")], loc, "in");
    env.svc.delete(loc, "in", &["doc.txt".into()]).unwrap();
    assert_eq!(env.svc.app_trash().iter().filter(|i| i["name"] == "doc.txt").count(), 2);
    env.svc.delete(loc, "", &["in".into()]).unwrap();
    let newest_doc = env.svc.app_trash().into_iter().find(|i| i["name"] == "doc.txt").unwrap()["app_id"].as_u64().unwrap();
    env.svc.app_trash_restore(newest_doc).unwrap();
    assert_eq!(env.text(loc, "in/doc.txt"), "third");

    // for good: gone from the list and from the place
    for item in env.svc.app_trash() {
        env.svc.app_trash_erase(item["app_id"].as_u64().unwrap()).unwrap();
    }
    assert!(env.svc.app_trash().is_empty());
    assert!(env.svc.app_trash_restore(newest_doc).is_err());
    assert_eq!(env.text(loc, "in/doc.txt"), "third", "what was brought back stays");
    env.no_copy_on_the_pc();
}

fn base_image() -> Option<PathBuf> {
    let p = Path::new(&std::env::var("APFS_TEST_DIR").unwrap_or_else(|_| r"D:\VM".into())).join("d_default.img");
    p.exists().then_some(p)
}

#[test]
fn a_mac_disk() {
    let Some(base) = base_image() else { return };
    let env = Env::new("mac");
    let img = env.dir.join("a.img");
    std::fs::copy(base, &img).unwrap();
    let id = env.svc.open_image(&img.to_string_lossy()).unwrap();
    env.svc.connect(&id, true).unwrap();
    assert!(env.svc.delete_note(&id).contains("Trash on this disk"));
    round_trip(&env, &id);
    // read-only: nothing changes, and the list still knows
    env.put(&[("ro.txt", "x")], &id, "");
    env.svc.delete(&id, "", &["ro.txt".into()]).unwrap();
    env.svc.connect(&id, false).unwrap();
    assert!(env.svc.app_trash_restore(env.id("ro.txt")).is_err());
    assert!(env.svc.app_trash_erase(env.id("ro.txt")).is_err());
    // not connected: says so, keeps the item
    env.svc.disconnect(&id).unwrap();
    assert_eq!(env.svc.app_trash_restore(env.id("ro.txt")).unwrap_err().kind, "NotConnected");
    env.svc.connect(&id, true).unwrap();
    env.svc.app_trash_restore(env.id("ro.txt")).unwrap();
    assert_eq!(env.text(&id, "ro.txt"), "x");
    env.svc.disconnect(&id).unwrap();
}

fn vault(env: &Env, fs: &str, size: u64) -> (String, String) {
    let path = env.dir.join(format!("{fs}.hc")).to_string_lossy().into_owned();
    let req = serde_json::from_value(json!({"path": path, "size": size, "algo": "AES", "prf": "SHA-512", "password": "test1234", "pim": 1, "fs": fs, "quick": true})).unwrap();
    env.svc.vera_create(&req).unwrap();
    (format!("vera:{path}"), path)
}

#[test]
fn fat_and_exfat_vaults() {
    for fs in ["fat", "exfat"] {
        let env = Env::new(fs);
        let (id, path) = vault(&env, fs, 40 << 20);
        env.svc.vera_open(&path, "test1234", 1, &[], true, None, false).unwrap();
        assert!(env.svc.delete_note(&id).contains("inside the vault"));
        round_trip(&env, &id);
        env.svc.disconnect(&id).unwrap();
    }
}

#[test]
fn an_apfs_vault() {
    use std::io::{Read, Write};
    let Some(base) = base_image() else { return };
    let env = Env::new("apfsvault");
    let size = std::fs::metadata(&base).unwrap().len();
    let (id, path) = vault(&env, "none", size + (4 << 20));
    {
        let io = totality_vera::FileIo::open(&path, true).unwrap();
        let v = totality_vera::Volume::open(Box::new(io), &{
            let mut c = totality_vera::Credentials::new("test1234");
            c.pim = 1;
            c
        })
        .unwrap();
        let mut to = totality_vera::VolStream::new(v);
        let mut from = std::fs::File::open(base).unwrap();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = from.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            to.write_all(&buf[..n]).unwrap();
        }
        to.flush().unwrap();
    }
    assert_eq!(env.svc.vera_open(&path, "test1234", 1, &[], true, None, false).unwrap(), "APFS");
    round_trip(&env, &id);
    env.svc.disconnect(&id).unwrap();
}

#[test]
fn a_png_store() {
    let env = Env::new("png");
    let store = env.dir.join("store");
    std::fs::create_dir_all(&store).unwrap();
    env.svc.pngstore_add("t", "Test store", &store.to_string_lossy(), "local").unwrap();
    let id = "pngstore:t";
    env.put(&[("doc.txt", "first"), ("proj/a.txt", "alpha"), ("keep.txt", "kept")], id, "in");
    env.svc.delete(id, "in", &["doc.txt".into(), "proj".into()]).unwrap();
    assert_eq!(env.names(id, "in"), ["keep.txt"]);
    env.svc.app_trash_restore(env.id("proj")).unwrap();
    assert_eq!(env.text(id, "in/proj/a.txt"), "alpha");
    env.svc.app_trash_erase(env.id("doc.txt")).unwrap();
    assert!(env.svc.app_trash().is_empty());
    assert_eq!(env.names(id, "in"), ["keep.txt", "proj"]);
}

/// A list that was edited by hand must not make the app delete anything outside a trash folder.
#[test]
fn erase_stays_inside_the_trash_folders() {
    let env = Env::new("guard");
    let (id, path) = vault(&env, "exfat", 40 << 20);
    env.svc.vera_open(&path, "test1234", 1, &[], true, None, false).unwrap();
    env.put(&[("precious/a.txt", "a")], &id, "");
    for at in ["precious", "precious/a.txt", "", ".totality-trash-not/x", ".Trashes", ".totality-trash/../precious"] {
        let list = json!([{"id": 1, "kind": "vault", "location": id, "volume": "?", "label": "v", "folder": "", "name": "precious", "at": at, "is_dir": true, "size": 0, "deleted": 0}]);
        std::fs::write(env.dir.join("app/trash.json"), serde_json::to_vec(&list).unwrap()).unwrap();
        assert!(env.svc.app_trash_erase(1).is_err(), "{at:?}");
        assert_eq!(env.text(&id, "precious/a.txt"), "a", "{at:?}");
    }
    env.svc.disconnect(&id).unwrap();
}
