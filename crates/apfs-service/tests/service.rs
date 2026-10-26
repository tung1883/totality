//! Service-level tests on image copies: transfers in every direction, conflict policies, delete + trash,
//! cancel, sync through the service, error kinds. (PC side uses a temp folder on a lettered drive.)
use apfs_service::*;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Events = Arc<Mutex<Vec<(String, Value)>>>;

struct Env {
    dir: PathBuf,
    svc: Service,
    events: Events,
    img: String,
    img2: String,
}

fn setup(tag: &str) -> Option<Env> {
    let base = Path::new(&std::env::var("APFS_TEST_DIR").unwrap_or_else(|_| r"D:\VM".into())).join("d_default.img");
    if !base.exists() {
        return None;
    }
    let dir = std::env::temp_dir().join(format!("apfs-svc-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (a, b) = (dir.join("a.img"), dir.join("b.img"));
    std::fs::copy(&base, &a).unwrap();
    std::fs::copy(&base, &b).unwrap();
    let events: Events = Arc::default();
    let ev = events.clone();
    let svc = Service::new(dir.join("app"), Arc::new(move |n, v| ev.lock().unwrap().push((n.to_string(), v))));
    let img = a.to_string_lossy().into_owned();
    let img2 = b.to_string_lossy().into_owned();
    Some(Env { dir, svc, events, img, img2 })
}

impl Drop for Env {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn pc(env: &Env, sub: &str) -> PathRef {
    // the temp dir lives on a lettered drive: split it into location + relative path
    let t = env.dir.to_string_lossy().replace('\\', "/");
    let (drive, rest) = t.split_at(2);
    PathRef { location: format!("pc:{drive}"), path: format!("{}/{sub}", rest.trim_start_matches('/')).trim_end_matches('/').to_string() }
}

fn finished(v: &Value, id: u64) -> bool {
    v["id"] == id && matches!(v["phase"].as_str(), Some("done" | "failed" | "cancelled"))
}

fn run(env: &Env, req: TransferReq) -> Value {
    let id = env.svc.start_transfer(req).unwrap();
    for _ in 0..600 {
        std::thread::sleep(Duration::from_millis(50));
        let ev = env.events.lock().unwrap();
        if let Some((_, v)) = ev.iter().rev().find(|(n, v)| n == "job:update" && finished(v, id)) {
            return v.clone();
        }
    }
    panic!("job {id} did not finish");
}

fn names(env: &Env, loc: &PathRef) -> Vec<String> {
    env.svc.list_dir(&loc.location, &loc.path).unwrap().into_iter().map(|e| e.name).collect()
}

fn write(p: &Path, data: &[u8]) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, data).unwrap();
}

fn req(src: PathRef, names: &[&str], dst: PathRef, policy: Option<&str>) -> TransferReq {
    TransferReq { src, names: names.iter().map(|s| s.to_string()).collect(), dst, policy: policy.map(String::from) }
}

#[test]
fn transfers_in_every_direction() {
    let Some(env) = setup("dirs") else { return };
    write(&env.dir.join("src/proj/a.txt"), b"alpha");
    write(&env.dir.join("src/proj/sub/b.bin"), &vec![7u8; 300_000]);
    write(&env.dir.join("src/single.txt"), b"single");
    let id1 = format!("img:{}", env.img);
    let id2 = format!("img:{}", env.img2);
    assert_eq!(env.svc.open_image(&env.img).unwrap(), id1);
    env.svc.open_image(&env.img2).unwrap();
    // not connected yet
    assert_eq!(env.svc.list_dir(&id1, "").unwrap_err().kind, "NotConnected");
    env.svc.connect(&id1, true).unwrap();
    env.svc.connect(&id2, true).unwrap();

    // PC -> APFS (folder + file), with progress phases and a verified commit
    let dst = PathRef { location: id1.clone(), path: "in".into() };
    let r = run(&env, req(pc(&env, "src"), &["proj", "single.txt"], dst.clone(), None));
    assert_eq!(r["phase"], "done", "{r}");
    let phases: Vec<String> = env.events.lock().unwrap().iter().filter(|(n, _)| n == "job:update").map(|(_, v)| v["phase"].as_str().unwrap().to_string()).collect();
    for p in ["preparing", "copying", "committing", "verifying", "done"] {
        assert!(phases.iter().any(|x| x == p), "missing phase {p}: {phases:?}");
    }
    let mut got = names(&env, &PathRef { location: id1.clone(), path: "in/proj".into() });
    got.sort();
    assert_eq!(got, ["a.txt", "sub"]);

    // conflict detection + keep both
    assert_eq!(env.svc.check_conflicts(&dst, &["proj".into(), "other".into()]).unwrap(), ["proj"]);
    let r = run(&env, req(pc(&env, "src"), &["proj"], dst.clone(), Some("keep")));
    assert_eq!(r["phase"], "done", "{r}");
    assert!(names(&env, &dst).contains(&"proj (2)".to_string()));
    assert_eq!(names(&env, &PathRef { location: id1.clone(), path: "in/proj (2)/sub".into() }), ["b.bin"]);

    // skip: nothing happens, still done
    let r = run(&env, req(pc(&env, "src"), &["proj"], dst.clone(), Some("skip")));
    assert_eq!(r["phase"], "done");

    // APFS -> PC
    let r = run(&env, req(dst.clone(), &["proj", "single.txt"], pc(&env, "out"), None));
    assert_eq!(r["phase"], "done", "{r}");
    assert_eq!(std::fs::read(env.dir.join("out/proj/sub/b.bin")).unwrap().len(), 300_000);
    assert_eq!(std::fs::read(env.dir.join("out/single.txt")).unwrap(), b"single");

    // APFS -> APFS across two disks (staged on the PC)
    let r = run(&env, req(dst.clone(), &["proj"], PathRef { location: id2.clone(), path: "copy".into() }, None));
    assert_eq!(r["phase"], "done", "{r}");
    let mut got = names(&env, &PathRef { location: id2.clone(), path: "copy/proj".into() });
    got.sort();
    assert_eq!(got, ["a.txt", "sub"]);

    // PC -> PC
    let r = run(&env, req(pc(&env, "src"), &["proj"], pc(&env, "pcpc"), None));
    assert_eq!(r["phase"], "done", "{r}");
    assert_eq!(std::fs::read(env.dir.join("pcpc/proj/a.txt")).unwrap(), b"alpha");

    // delete on APFS keeps a copy on the PC, then removes it
    env.svc.delete(&id1, "in", &["proj".into(), "single.txt".into()]).unwrap();
    assert_eq!(names(&env, &dst), ["proj (2)"]);
    let kept: Vec<_> = std::fs::read_dir(env.dir.join("app/disk-trash")).unwrap().collect();
    assert_eq!(kept.len(), 1);
    let stamp = kept[0].as_ref().unwrap().path();
    assert_eq!(std::fs::read(stamp.join("proj/sub/b.bin")).unwrap().len(), 300_000);
    assert_eq!(std::fs::read(stamp.join("single.txt")).unwrap(), b"single");

    // new folder on both kinds
    env.svc.new_folder(&id1, "in", "fresh").unwrap();
    assert!(names(&env, &dst).contains(&"fresh".to_string()));
    let root = pc(&env, "");
    env.svc.new_folder(&root.location, &root.path, "made").unwrap();
    assert!(env.dir.join("made").is_dir());
    assert!(env.svc.new_folder(&id1, "in", "a/b").is_err());

    // locations report both images as connected
    let locs = env.svc.list_locations();
    assert!(locs.iter().filter(|l| l.kind == "apfs" && l.connected && l.free.is_some()).count() >= 2, "{locs:?}");
}

#[test]
fn read_only_cancel_and_errors() {
    let Some(env) = setup("ro") else { return };
    write(&env.dir.join("src/big.bin"), &vec![1u8; 6_000_000]);
    let id = format!("img:{}", env.img);
    env.svc.open_image(&env.img).unwrap();
    env.svc.connect(&id, false).unwrap();
    let dst = PathRef { location: id.clone(), path: "".into() };
    let r = run(&env, req(pc(&env, "src"), &["big.bin"], dst.clone(), None));
    assert_eq!(r["phase"], "failed");
    assert_eq!(r["error_kind"], "ReadOnly");
    assert_eq!(env.svc.delete(&id, "", &["x".into()]).unwrap_err().kind, "ReadOnly");

    // reconnect writable and cancel right away: either cancelled with the disk untouched, or finished cleanly
    env.svc.connect(&id, true).unwrap();
    let jid = env.svc.start_transfer(req(pc(&env, "src"), &["big.bin"], dst.clone(), None)).unwrap();
    env.svc.cancel(jid);
    let mut fin = None;
    for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(25));
        fin = env.events.lock().unwrap().iter().rev().find(|(_, v)| finished(v, jid)).map(|(_, v)| v.clone());
        if fin.is_some() {
            break;
        }
    }
    let fin = fin.expect("job finished");
    assert!(matches!(fin["phase"].as_str(), Some("cancelled" | "done")), "{fin}");
    if fin["phase"] == "cancelled" {
        assert!(names(&env, &dst).iter().all(|n| n != "big.bin"));
    }
    assert_eq!(env.svc.connect("img:/definitely/not/here.img", true).unwrap_err().kind, "Io");
    assert!(env.svc.connect("nonsense", true).is_err());
}

#[test]
fn sync_through_service() {
    let Some(env) = setup("sync") else { return };
    write(&env.dir.join("local/one.txt"), b"1");
    write(&env.dir.join("local/dir/two.txt"), b"22");
    let id = format!("img:{}", env.img);
    env.svc.open_image(&env.img).unwrap();
    env.svc.connect(&id, true).unwrap();
    let pair = SyncPair { local: env.dir.join("local").to_string_lossy().into_owned(), location: id.clone(), remote: "mirror".into() };
    let prev = env.svc.sync_preview(&pair, false).unwrap();
    assert_eq!(prev["empty"], false);
    assert_eq!(prev["plan"]["push"].as_array().unwrap().len(), 2);
    let jid = env.svc.sync_run(&pair, false).unwrap();
    for _ in 0..400 {
        std::thread::sleep(Duration::from_millis(25));
        if env.events.lock().unwrap().iter().any(|(_, v)| finished(v, jid)) {
            break;
        }
    }
    assert!(env.events.lock().unwrap().iter().any(|(_, v)| v["id"] == jid && v["phase"] == "done"));
    let mut got = names(&env, &PathRef { location: id.clone(), path: "mirror".into() });
    got.sort();
    assert_eq!(got, ["dir", "one.txt"]);
    assert_eq!(env.svc.sync_preview(&pair, false).unwrap()["empty"], true);
    // settings round trip
    env.svc.set_settings(serde_json::json!({"theme": "sand"})).unwrap();
    assert_eq!(env.svc.get_settings()["theme"], "sand");
}

fn hits(env: &Env, loc: &str, q: &str) -> Vec<String> {
    let mut v: Vec<String> = env.svc.search(Some(loc), q, 100).into_iter().map(|h| h.path).collect();
    v.sort();
    v
}

fn wait_hits(env: &Env, loc: &str, q: &str, want: &[&str]) {
    let mut got = Vec::new();
    for _ in 0..200 {
        got = hits(env, loc, q);
        if got == want {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("search {q:?}: want {want:?}, got {got:?}");
}

#[test]
fn search_index_follows_writes_and_persists() {
    let Some(env) = setup("index") else { return };
    write(&env.dir.join("src/projx/alpha_note.txt"), b"alpha");
    write(&env.dir.join("src/projx/sub/beta_note.bin"), &vec![7u8; 5000]);
    let id = format!("img:{}", env.img);
    env.svc.open_image(&env.img).unwrap();
    env.svc.connect(&id, true).unwrap();
    // scan of the untouched image finishes
    wait_hits(&env, &id, "alpha_note", &[]);
    for _ in 0..200 {
        if env.svc.index_status().iter().any(|s| s.location == id && s.state == "ready") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(env.svc.index_status().iter().any(|s| s.location == id && s.state == "ready"));
    let base_count = env.svc.index_status()[0].count;
    assert!(base_count > 0);

    // push a folder: the index learns the new names without a full rescan
    let dst = PathRef { location: id.clone(), path: "in".into() };
    let r = run(&env, req(pc(&env, "src"), &["projx"], dst.clone(), None));
    assert_eq!(r["phase"], "done", "{r}");
    wait_hits(&env, &id, "alpha_note", &["in/projx/alpha_note.txt"]);
    wait_hits(&env, &id, "ext:bin note", &["in/projx/sub/beta_note.bin"]);
    wait_hits(&env, &id, "folder: projx", &["in/projx"]);

    // new folder, then delete the pushed tree
    env.svc.new_folder(&id, "in", "fresh_dir").unwrap();
    wait_hits(&env, &id, "fresh_dir", &["in/fresh_dir"]);
    env.svc.delete(&id, "in", &["projx".into()]).unwrap();
    wait_hits(&env, &id, "note", &[]);

    // a forced rebuild agrees with the patched index
    let before = hits(&env, &id, "fresh");
    env.svc.start_index(&id, true);
    std::thread::sleep(Duration::from_millis(300));
    wait_hits(&env, &id, "fresh", &before.iter().map(String::as_str).collect::<Vec<_>>());

    // reconnect: the saved copy is picked up (instantly, no stale state)
    env.svc.connect(&id, false).unwrap();
    wait_hits(&env, &id, "fresh_dir", &["in/fresh_dir"]);
    // disconnect drops the live index
    env.svc.disconnect(&id).unwrap();
    assert!(env.svc.search(None, "fresh", 10).is_empty());
}

/// PC drives are indexed by walking them: a registered temp folder stands in for a drive.
#[cfg(windows)]
#[test]
fn pc_walk_index_searches_rescans_and_persists() {
    let dir = std::env::temp_dir().join(format!("apfs-walk-{}", std::process::id()));
    let root = dir.join("tree");
    std::fs::create_dir_all(root.join("docs/deep")).unwrap();
    write(&root.join("docs/report-final.txt"), b"hello");
    write(&root.join("docs/deep/Zürich notes.md"), b"x");
    write(&root.join("readme.md"), b"x");
    let mk = || Service::new(dir.join("app"), Arc::new(|_, _| {}));
    let hits = |svc: &Service, q: &str| -> Vec<String> { svc.search(Some("dir:t"), q, 50).into_iter().map(|h| h.path).collect() };
    let wait = |svc: &Service, q: &str, want: &[&str]| {
        for _ in 0..100 {
            let mut got = hits(svc, q);
            got.sort();
            if got == want {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("search {q:?}: wanted {want:?}, got {:?}", hits(svc, q));
    };

    let svc = mk();
    svc.register_dir_index("dir:t", root.clone());
    svc.start_index("dir:t", false);
    wait(&svc, "report", &["docs/report-final.txt"]);
    wait(&svc, "z\u{fc}rich", &["docs/deep/Zürich notes.md"]);
    wait(&svc, "ext:md", &["docs/deep/Zürich notes.md", "readme.md"]);

    // changes show up after a rescan (live updates arrive in E3)
    write(&root.join("docs/new-report.txt"), b"x");
    std::fs::remove_file(root.join("readme.md")).unwrap();
    svc.start_index("dir:t", true);
    wait(&svc, "report", &["docs/new-report.txt", "docs/report-final.txt"]);
    wait(&svc, "readme", &[]);

    // a second service instance serves the saved copy at once, then refreshes it
    let svc2 = mk();
    svc2.register_dir_index("dir:t", root.clone());
    svc2.start_index("dir:t", false);
    wait(&svc2, "new-report", &["docs/new-report.txt"]);
    assert!(svc2.index_status().iter().any(|s| s.location == "dir:t"));

    // scope filters: `@pc` means `pc:` drives only; a `dir:` test location is outside it but inside "everything"
    assert!(svc.search(Some("@pc"), "report", 10).is_empty());
    assert!(!svc.search(None, "report", 10).is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

/// Sorted, counted search over a walked folder: the page keeps the total while `limit` cuts the list.
#[cfg(windows)]
#[test]
fn search_page_sorts_and_counts() {
    let dir = std::env::temp_dir().join(format!("apfs-page-{}", std::process::id()));
    let root = dir.join("tree");
    std::fs::create_dir_all(root.join("b")).unwrap();
    write(&root.join("a-small.txt"), b"1");
    write(&root.join("c-big.txt"), &[0u8; 5000]);
    write(&root.join("b/b-mid.txt"), &[0u8; 300]);
    let svc = Service::new(dir.join("app"), Arc::new(|_, _| {}));
    svc.register_dir_index("dir:p", root.clone());
    svc.start_index("dir:p", false);
    for _ in 0..100 {
        if svc.search(Some("dir:p"), "txt", 10).len() == 3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let names = |sort: &str, desc: bool, limit: usize| -> (usize, Vec<String>) {
        let p = svc.search_page(Some("dir:p"), "txt", sort, desc, limit);
        (p.total, p.hits.into_iter().map(|h| h.name).collect())
    };
    assert_eq!(names("name", false, 10), (3, vec!["a-small.txt".into(), "b-mid.txt".into(), "c-big.txt".into()]));
    assert_eq!(names("size", true, 10).1, vec!["c-big.txt", "b-mid.txt", "a-small.txt"]);
    // by full path: a-small.txt < b/b-mid.txt < c-big.txt (names shown)
    assert_eq!(names("path", false, 10).1, vec!["a-small.txt", "b-mid.txt", "c-big.txt"]);
    assert_eq!(names("path", true, 10).1, vec!["c-big.txt", "b-mid.txt", "a-small.txt"]);
    assert_eq!(names("size", true, 2), (3, vec!["c-big.txt".into(), "b-mid.txt".into()]));
    std::fs::remove_dir_all(&dir).ok();
}

/// Live updates: the index follows creates, renames, moves, deletes and bursts without a rescan.
#[cfg(windows)]
#[test]
fn live_updates_follow_file_changes() {
    let dir = std::env::temp_dir().join(format!("apfs-live-{}", std::process::id()));
    let root = dir.join("tree");
    std::fs::create_dir_all(root.join("docs")).unwrap();
    write(&root.join("docs/seed.txt"), b"x");
    let svc = Service::new(dir.join("app"), Arc::new(|_, _| {}));
    svc.register_dir_index("dir:l", root.clone());
    svc.start_index("dir:l", false);
    let found = |q: &str| -> Vec<String> {
        let mut v: Vec<String> = svc.search(Some("dir:l"), q, 5000).into_iter().map(|h| h.path).collect();
        v.sort();
        v
    };
    let wait = |q: &str, want: &[&str]| {
        for _ in 0..80 {
            if found(q) == want {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("search {q:?}: wanted {want:?}, got {:?}", found(q));
    };
    wait("seed", &["docs/seed.txt"]);
    std::thread::sleep(Duration::from_millis(500)); // the watch is running once the first scan is installed

    // create
    write(&root.join("docs/alpha-report.txt"), b"1");
    wait("alpha-report", &["docs/alpha-report.txt"]);
    // rename a file
    std::fs::rename(root.join("docs/alpha-report.txt"), root.join("docs/beta-report.txt")).unwrap();
    wait("alpha-report", &[]);
    wait("beta-report", &["docs/beta-report.txt"]);
    // change size
    write(&root.join("docs/beta-report.txt"), &[0u8; 4096]);
    for _ in 0..80 {
        if svc.search(Some("dir:l"), "beta-report", 5).first().is_some_and(|h| h.size == 4096) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(svc.search(Some("dir:l"), "beta-report", 5)[0].size, 4096);
    // delete
    std::fs::remove_file(root.join("docs/beta-report.txt")).unwrap();
    wait("beta-report", &[]);

    // a whole folder appears (files created inside it, nested), then is renamed and moved
    std::fs::create_dir_all(root.join("incoming/inner")).unwrap();
    write(&root.join("incoming/one.log"), b"1");
    write(&root.join("incoming/inner/two.log"), b"2");
    wait(".log", &["incoming/inner/two.log", "incoming/one.log"]);
    std::fs::rename(root.join("incoming"), root.join("docs/archived")).unwrap();
    wait(".log", &["docs/archived/inner/two.log", "docs/archived/one.log"]);
    assert_eq!(found("incoming"), Vec::<String>::new());
    std::fs::remove_dir_all(root.join("docs/archived")).unwrap();
    wait(".log", &[]);

    // a folder that is moved in from outside the watched tree, with content
    let outside = dir.join("outside");
    std::fs::create_dir_all(outside.join("sub")).unwrap();
    write(&outside.join("sub/imported.dat"), b"3");
    std::fs::rename(&outside, root.join("imported")).unwrap();
    wait("imported.dat", &["imported/sub/imported.dat"]);

    // a burst: 2000 files in one folder
    std::fs::create_dir_all(root.join("burst")).unwrap();
    for k in 0..2000 {
        write(&root.join(format!("burst/b{k}.tmp")), b"x");
    }
    wait(".tmp", &{
        let mut v: Vec<String> = (0..2000).map(|k| format!("burst/b{k}.tmp")).collect();
        v.sort();
        v
    }
    .iter()
    .map(String::as_str)
    .collect::<Vec<_>>());
    for k in 0..2000 {
        std::fs::remove_file(root.join(format!("burst/b{k}.tmp"))).unwrap();
    }
    wait(".tmp", &[]);
    drop(svc);
    std::fs::remove_dir_all(&dir).ok();
}

/// The diagnostics say what an index holds, how long its scan took, and whether live updates follow it.
#[cfg(windows)]
#[test]
fn diagnostics_describe_the_indexes() {
    let dir = std::env::temp_dir().join(format!("apfs-diag-{}", std::process::id()));
    let root = dir.join("tree");
    std::fs::create_dir_all(root.join("a")).unwrap();
    write(&root.join("a/one.txt"), b"1");
    write(&root.join("two.txt"), b"2");
    let svc = Service::new(dir.join("app"), Arc::new(|_, _| {}));
    svc.register_dir_index("dir:d", root.clone());
    svc.start_index("dir:d", false);
    let mut d = serde_json::Value::Null;
    for _ in 0..100 {
        d = svc.diagnostics();
        let ix = &d["indexes"][0];
        if ix["state"] == "ready" && ix["live_updates"] == true {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let ix = &d["indexes"][0];
    assert_eq!(ix["location"], "dir:d");
    assert_eq!(ix["items"], 3); // folder a, one.txt, two.txt
    assert!(ix["memory_bytes"].as_u64().unwrap() > 100, "{ix}");
    assert!(ix["scanned_at"].as_u64().unwrap() > 1_700_000_000, "{ix}");
    assert!(ix["file_bytes"].as_u64().unwrap() > 0, "{ix}");
    assert_eq!(ix["live_updates"], true);
    assert_eq!(ix["last_error"], "");
    assert!(d["working_set_bytes"].as_u64().unwrap() > 1_000_000);
    assert!(d["data_dir"].as_str().unwrap().contains("apfs-diag"));
    assert!(!d["version"].as_str().unwrap().is_empty());
    // a rescan of a folder that vanished reports its error
    std::fs::remove_dir_all(&root).unwrap();
    svc.rescan("dir:d");
    for _ in 0..100 {
        if svc.diagnostics()["indexes"][0]["last_error"] != "" {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let ix = svc.diagnostics()["indexes"][0].clone();
    assert_ne!(ix["last_error"], "", "{ix}");
    assert_eq!(ix["state"], "error");
    drop(svc);
    std::fs::remove_dir_all(&dir).ok();
}
