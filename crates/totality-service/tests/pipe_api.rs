//! The query endpoint over a real named pipe (unique test pipe name): search, status, bad input, window hooks,
//! refusal of paths that are not indexed, parallel clients, an idle client, shutdown. ACL behaviour (current user
//! only) is reviewed in `totality-win/src/pipe.rs`, not tested: a second Windows user cannot be simulated here.
#![cfg(windows)]
use totality_service::api::{Api, Hooks};
use totality_service::Service;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Env {
    dir: PathBuf,
    name: String,
    api: Arc<Api>,
    quick: Arc<Mutex<Vec<Option<String>>>>,
    items: Arc<Mutex<Vec<Value>>>,
    mains: Arc<Mutex<u32>>,
    server: Option<totality_win::pipe::PipeServer>,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.server.take();
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn setup(tag: &str) -> Env {
    let dir = std::env::temp_dir().join(format!("apfs-pipe-{tag}-{}", std::process::id()));
    let root = dir.join("tree");
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs/quarterly-report.pdf"), b"12345").unwrap();
    std::fs::write(root.join("docs/notes.txt"), b"x").unwrap();
    std::fs::write(root.join("readme.md"), b"x").unwrap();
    let svc = Service::new(dir.join("app"), Arc::new(|_, _| {}));
    svc.register_dir_index("dir:q", root);
    svc.start_index("dir:q", false);
    for _ in 0..100 {
        if svc.search(Some("dir:q"), "readme", 5).len() == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let (quick, items): (Arc<Mutex<Vec<Option<String>>>>, Arc<Mutex<Vec<Value>>>) = Default::default();
    let mains: Arc<Mutex<u32>> = Default::default();
    let (q2, i2, m2) = (quick.clone(), items.clone(), mains.clone());
    let api = Arc::new(Api::new(svc, Hooks { show_quick: Box::new(move |q| q2.lock().unwrap().push(q)), show_item: Box::new(move |h| i2.lock().unwrap().push(h)), show_main: Box::new(move || *m2.lock().unwrap() += 1), windows: Box::new(|| json!({"main_visible": true, "quick_visible": false, "quick_focused": false})) }));
    let name = format!("totality-test-{}-{tag}", std::process::id());
    let a2 = api.clone();
    let server = totality_win::pipe::serve(&name, Arc::new(move |req| a2.handle(req))).expect("pipe server");
    Env { dir, name, api, quick, items, mains, server: Some(server) }
}

fn ask(env: &Env, req: &str) -> Value {
    let line = totality_win::pipe::request(&env.name, req).expect("pipe request");
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("answer is not JSON ({e}): {line}"))
}

#[test]
fn search_status_and_the_window_hooks() {
    let env = setup("basic");
    let r = ask(&env, r#"{"v":1,"op":"search","q":"report","scope":"dir:q"}"#);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["total"], 1);
    let h = &r["hits"][0];
    assert_eq!((h["path"].as_str(), h["name"].as_str(), h["is_dir"].as_bool(), h["size"].as_u64()), (Some("docs/quarterly-report.pdf"), Some("quarterly-report.pdf"), Some(false), Some(5)));
    assert_eq!(h["location"], "dir:q");
    assert!(h["fullpath"].as_str().unwrap().ends_with("docs/quarterly-report.pdf"));

    // sort, limit, scope everywhere (the default)
    let r = ask(&env, r#"{"op":"search","q":"ext:md ext:txt ext:pdf","sort":"name","desc":true,"limit":2}"#);
    assert_eq!(r["total"], 3);
    assert_eq!(r["hits"].as_array().unwrap().len(), 2);
    assert_eq!(r["hits"][0]["name"], "readme.md");
    assert_eq!(ask(&env, r#"{"op":"search","q":"report","scope":"pc"}"#)["total"], 0); // a dir: location is not a PC drive

    let s = ask(&env, r#"{"v":1,"op":"status"}"#);
    assert_eq!(s["ok"], true);
    assert!(s["indexes"].as_array().unwrap().iter().any(|i| i["location"] == "dir:q" && i["state"] == "ready"));
    assert_eq!(s["windows"]["main_visible"], true); // the window state comes from the app through the hook
    assert_eq!(s["windows"]["quick_visible"], false);

    // window operations go to the app through the hooks
    assert_eq!(ask(&env, r#"{"op":"show","query":"my query"}"#)["ok"], true);
    assert_eq!(ask(&env, r#"{"op":"show"}"#)["ok"], true);
    assert_eq!(*env.quick.lock().unwrap(), vec![Some("my query".to_string()), None]);
    assert_eq!(ask(&env, r#"{"op":"showmain"}"#)["ok"], true);
    assert_eq!(*env.mains.lock().unwrap(), 1);
    assert_eq!(ask(&env, r#"{"op":"showitem","location":"dir:q","path":"docs/notes.txt"}"#)["ok"], true);
    let items = env.items.lock().unwrap();
    assert_eq!((items[0]["path"].as_str(), items[0]["name"].as_str(), items[0]["location"].as_str()), (Some("docs/notes.txt"), Some("notes.txt"), Some("dir:q")));
}

#[test]
fn bad_input_never_crashes_and_unindexed_paths_are_refused() {
    let env = setup("bad");
    for (req, why) in [
        ("not json at all", "not valid JSON"),
        ("[1,2,3]", "must be a JSON object"),
        ("{}", "op is required"),
        (r#"{"op":"frobnicate"}"#, "unknown op"),
        (r#"{"v":2,"op":"status"}"#, "unsupported protocol version"),
        (r#"{"op":"open"}"#, "location and path are required"),
        (r#"{"op":"open","location":"dir:q","path":"docs/missing.txt"}"#, "not in the search index"),
        (r#"{"op":"open","location":"dir:q","path":"../../Windows/notepad.exe"}"#, "not in the search index"),
        (r#"{"op":"reveal","location":"pc:C:","path":"Windows/notepad.exe"}"#, "not in the search index"), // no index of C: here
        (r#"{"op":"open","location":"dir:q","path":""}"#, "not in the search index"),
        (r#"{"op":"showitem","location":"dir:q","path":"nope"}"#, "not in the search index"),
    ] {
        let r = ask(&env, req);
        assert_eq!(r["ok"], false, "{req} -> {r}");
        assert!(r["error"].as_str().unwrap().contains(why), "{req} -> {r}");
    }
    assert!(env.items.lock().unwrap().is_empty());

    // a request over the 64 KB limit
    let big = format!(r#"{{"op":"search","q":"{}"}}"#, "a".repeat(70 * 1024));
    let r = ask(&env, &big);
    assert_eq!(r["ok"], false);
    assert!(r["error"].as_str().unwrap().contains("too large"), "{r}");
    // a request that ends without a newline (client closes after writing) is still answered
    assert_eq!(ask(&env, r#"{"op":"status"}"#)["ok"], true);
    // the server is still fine afterwards
    assert_eq!(ask(&env, r#"{"op":"search","q":"readme","scope":"dir:q"}"#)["total"], 1);
}

#[test]
fn parallel_clients_an_idle_client_and_shutdown() {
    let mut env = setup("par");
    // a client that connects and says nothing must not block the others
    let _idle = std::fs::OpenOptions::new().read(true).write(true).open(format!(r"\\.\pipe\{}", env.name)).unwrap();
    let name = env.name.clone();
    let threads: Vec<_> = (0..6)
        .map(|n| {
            let name = name.clone();
            std::thread::spawn(move || {
                for _ in 0..5 {
                    let line = totality_win::pipe::request(&name, &json!({"op": "search", "q": "report", "scope": "dir:q", "limit": 5 + n}).to_string()).unwrap();
                    let v: Value = serde_json::from_str(&line).unwrap();
                    assert_eq!(v["total"], 1, "{line}");
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    drop(_idle);
    // shutdown: the name disappears
    env.server.take();
    std::thread::sleep(Duration::from_millis(200));
    let e = totality_win::pipe::request(&env.name, r#"{"op":"status"}"#).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
    // another server may take the same name afterwards
    let a = env.api.clone();
    let again = totality_win::pipe::serve(&env.name, Arc::new(move |r| a.handle(r))).expect("name is free again");
    assert_eq!(ask(&env, r#"{"op":"status"}"#)["ok"], true);
    drop(again);
}

/// With every place taken, the next client waits for one; it is not connected and then thrown out.
#[test]
fn a_client_beyond_the_limit_waits_for_a_place() {
    let env = setup("full");
    let path = format!(r"\\.\pipe\{}", env.name);
    let connect = || loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
            Ok(f) => break f,
            // the server is making the next place
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    // seven clients that say nothing hold every place
    let mut idle: Vec<std::fs::File> = (0..7).map(|_| connect()).collect();
    std::thread::sleep(Duration::from_millis(100));
    let leaving = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        idle.pop();
        idle
    });
    assert_eq!(ask(&env, r#"{"op":"status"}"#)["ok"], true);
    drop(leaving.join().unwrap());
}

/// A client that reads its answer late (a .NET or Python client, a busy machine) must still get all of it: the server
/// may not drop the answer by disconnecting before the client has read it.
#[test]
fn a_slow_reader_still_gets_the_whole_answer() {
    use std::io::{Read, Write};
    let env = setup("slow");
    for round in 0..40 {
        let mut f = std::fs::OpenOptions::new().read(true).write(true).open(format!(r"\\.\pipe\{}", env.name)).unwrap();
        f.write_all(b"{\"op\":\"search\",\"q\":\"report\",\"scope\":\"dir:q\"}\n").unwrap();
        std::thread::sleep(Duration::from_millis(5 + (round % 4) * 20)); // the server has answered long before we read
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        while !got.ends_with(b"\n") {
            let n = f.read(&mut buf).unwrap();
            assert!(n > 0, "round {round}: the answer was cut off after {} bytes", got.len());
            got.extend_from_slice(&buf[..n]);
        }
        let v: Value = serde_json::from_slice(&got).unwrap();
        assert_eq!(v["total"], 1, "round {round}");
    }
}

#[test]
fn a_second_server_cannot_take_a_name_in_use() {
    let env = setup("dup");
    let a = env.api.clone();
    assert!(totality_win::pipe::serve(&env.name, Arc::new(move |r| a.handle(r))).is_err());
}

#[test]
fn rate_limit_answers_instead_of_hanging() {
    let env = setup("rate");
    let mut refused = 0;
    for _ in 0..200 {
        let v: Value = serde_json::from_slice(&env.api.handle(br#"{"op":"status"}"#)).unwrap();
        if v["ok"] == false && v["error"].as_str().unwrap().contains("too many requests") {
            refused += 1;
        }
    }
    assert!(refused >= 100, "only {refused} of 200 instant requests were refused");
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(ask(&env, r#"{"op":"status"}"#)["ok"], true); // the bucket refills
}
