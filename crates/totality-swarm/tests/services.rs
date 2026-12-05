//! The swarm against a stand-in that answers the way the Telegram and Discord bot interfaces do. No account
//! is used: this shows what Totality does with such answers, not that the real services give them.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use totality_swarm::{ArchiveProvider, DiscordProvider, GithubProvider, ManifestDb, SwarmOrchestrator, SwarmProvider, SwarmRemote, TelegramProvider};
use totality_sync::Remote;
use totality_transfer::session::{CancelToken, Progress, ProgressInfo};

struct Quiet;
impl Progress for Quiet {
    fn update(&self, _: &ProgressInfo) {}
}

#[derive(Default)]
struct World {
    /// stored files by ID: message number and bytes
    files: HashMap<String, (u64, String, Vec<u8>)>,
    next: u64,
    pinned_telegram: Option<String>,
    pinned_discord: Vec<u64>,
    /// answer "too many requests" this many times
    busy: usize,
    /// refuse this many uploads
    refuse: usize,
    /// refuse messages with more than one file as too large
    small_messages: bool,
    uploads: usize,
    tokens_seen: BTreeMap<String, usize>,
    /// the repository's files, its head, and what was prepared but not yet committed
    repo: BTreeMap<String, Vec<u8>>,
    head: u64,
    blobs: HashMap<String, Vec<u8>>,
    trees: HashMap<String, Vec<serde_json::Value>>,
    commits: HashMap<String, (u64, String)>,
    /// somebody else commits before the branch is moved, this many times
    races: usize,
    item: BTreeMap<String, Vec<u8>>,
    /// answer GitHub's way of saying "slow down" this many times
    limited: usize,
}

fn github(world: &mut World, method: &str, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
    use base64::Engine;
    let json = |v: serde_json::Value| (200, v.to_string().into_bytes());
    let no = |code: u16, why: &str| (code, serde_json::json!({ "message": why }).to_string().into_bytes());
    let asked: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    if world.limited > 0 {
        world.limited -= 1;
        return no(403, "You have exceeded a secondary rate limit");
    }
    let rest = path.strip_prefix("/repos/me/store").unwrap();
    let next = |n: usize| format!("x{n}");
    match (method, rest) {
        ("GET", "") => json(serde_json::json!({ "default_branch": "main" })),
        ("GET", "/git/ref/heads/main") => json(serde_json::json!({ "object": { "sha": world.head.to_string() } })),
        ("GET", r) if r.starts_with("/git/commits/") => json(serde_json::json!({ "tree": { "sha": "t" } })),
        ("POST", "/git/blobs") => {
            let sha = next(world.blobs.len());
            world.blobs.insert(sha.clone(), base64::engine::general_purpose::STANDARD.decode(asked["content"].as_str().unwrap()).unwrap());
            world.uploads += 1;
            json(serde_json::json!({ "sha": sha }))
        }
        ("POST", "/git/trees") => {
            let sha = next(world.trees.len());
            world.trees.insert(sha.clone(), asked["tree"].as_array().unwrap().clone());
            json(serde_json::json!({ "sha": sha }))
        }
        ("POST", "/git/commits") => {
            let sha = format!("c{}", world.commits.len());
            let parent = asked["parents"][0].as_str().unwrap().parse().unwrap();
            world.commits.insert(sha.clone(), (parent, asked["tree"].as_str().unwrap().to_string()));
            json(serde_json::json!({ "sha": sha }))
        }
        ("PATCH", "/git/refs/heads/main") => {
            let (parent, tree) = world.commits[asked["sha"].as_str().unwrap()].clone();
            if world.races > 0 {
                world.races -= 1;
                world.head += 1;
            }
            if parent != world.head {
                return no(422, "Update is not a fast forward");
            }
            for entry in world.trees[&tree].clone() {
                let name = entry["path"].as_str().unwrap().to_string();
                match entry["sha"].as_str() {
                    Some(blob) => drop(world.repo.insert(name, world.blobs[blob].clone())),
                    None if world.repo.remove(&name).is_none() => return no(422, "no such path"),
                    None => {}
                }
            }
            world.head += 1;
            json(serde_json::json!({}))
        }
        ("GET", r) if r.starts_with("/contents/") => world.repo.get(&r[10..]).map_or_else(|| no(404, "Not Found"), |d| (200, d.clone())),
        _ => no(404, "Not Found"),
    }
}

fn archive(world: &mut World, method: &str, name: &str, body: &[u8]) -> (u16, Vec<u8>) {
    match method {
        "PUT" => {
            world.uploads += 1;
            world.item.insert(name.to_string(), body.to_vec());
            (200, Vec::new())
        }
        "DELETE" => (if world.item.remove(name).is_some() { 204 } else { 404 }, Vec::new()),
        "HEAD" => (if world.item.contains_key(name) { 200 } else { 404 }, Vec::new()),
        _ => world.item.get(name).map_or((404, Vec::new()), |d| (200, d.clone())),
    }
}

/// The files of a multipart body: name and bytes.
fn uploaded(body: &[u8]) -> Vec<(String, Vec<u8>)> {
    let find = |from: usize, what: &[u8]| body.get(from..).and_then(|b| b.windows(what.len()).position(|w| w == what)).map(|p| from + p);
    let boundary = body[..find(0, b"\r\n").unwrap()].to_vec();
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(named) = find(at, b"filename=\"") {
        let name_end = find(named + 10, b"\"").unwrap();
        let name = String::from_utf8(body[named + 10..name_end].to_vec()).unwrap();
        let start = find(named, b"\r\n\r\n").unwrap() + 4;
        let end = find(start, &boundary).unwrap() - 2;
        out.push((name, body[start..end].to_vec()));
        at = end;
    }
    out
}

fn message(world: &World, base: &str, id: u64) -> Option<serde_json::Value> {
    let attachments: Vec<_> = world
        .files
        .iter()
        .filter(|(_, f)| f.0 == id)
        .map(|(file, f)| serde_json::json!({ "filename": f.1, "url": format!("{base}/cdn/{file}") }))
        .collect();
    (!attachments.is_empty()).then(|| serde_json::json!({ "id": id.to_string(), "attachments": attachments }))
}

fn answer(world: &mut World, base: &str, method: &str, path: &str, token: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let json = |v: serde_json::Value| (200, v.to_string().into_bytes());
    let ok = |result: serde_json::Value| json(serde_json::json!({ "ok": true, "result": result }));
    let no = |code: u16, why: &str| (code, serde_json::json!({ "ok": false, "description": why, "message": why }).to_string().into_bytes());
    let asked: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let last = path.rsplit('/').next().unwrap_or("");
    if path.starts_with("/repos/") {
        return github(world, method, path, body);
    }
    if let Some(name) = path.strip_prefix("/my-item/") {
        return archive(world, method, name, body);
    }
    if world.busy > 0 && !path.starts_with("/cdn/") {
        world.busy -= 1;
        return (429, br#"{"ok":false,"retry_after":0.05,"parameters":{"retry_after":0.05}}"#.to_vec());
    }
    if let Some(file) = path.strip_prefix("/cdn/").or_else(|| path.contains("/file/bot").then_some(last)) {
        return world.files.get(file).map_or_else(|| no(404, "gone"), |f| (200, f.2.clone()));
    }
    if path.ends_with("/sendDocument") || (method == "POST" && path.ends_with("/messages")) {
        *world.tokens_seen.entry(token.to_string()).or_default() += 1;
        if world.refuse > 0 {
            world.refuse -= 1;
            return no(400, "Bad Request: refused for the test");
        }
        let files = uploaded(body);
        if world.small_messages && files.len() > 1 {
            return no(413, "Request entity too large");
        }
        world.next += 1;
        let id = world.next;
        for (i, (name, data)) in files.into_iter().enumerate() {
            world.uploads += 1;
            world.files.insert(format!("f{id}-{i}"), (id, name, data));
        }
        return if path.ends_with("/sendDocument") {
            ok(serde_json::json!({ "message_id": id, "document": { "file_id": format!("f{id}-0") } }))
        } else {
            json(message(world, base, id).unwrap())
        };
    }
    if path.ends_with("/getFile") {
        let file = asked["file_id"].as_str().unwrap_or("");
        return if world.files.contains_key(file) { ok(serde_json::json!({ "file_path": file })) } else { no(400, "Bad Request: file not found") };
    }
    if path.ends_with("/deleteMessage") {
        let id = asked["message_id"].as_u64().unwrap_or(0);
        world.files.retain(|_, f| f.0 != id);
        return ok(serde_json::json!(true));
    }
    if path.ends_with("/pinChatMessage") {
        let id = asked["message_id"].as_u64().unwrap_or(0);
        world.pinned_telegram = Some(format!("f{id}-0"));
        return ok(serde_json::json!(true));
    }
    if path.ends_with("/getChat") {
        let pinned = world.pinned_telegram.as_ref().and_then(|f| world.files.get(f).map(|x| serde_json::json!({ "document": { "file_id": f, "file_name": x.1 } })));
        return ok(serde_json::json!({ "pinned_message": pinned }));
    }
    if path.ends_with("/pins") {
        let pins: Vec<_> = world.pinned_discord.iter().filter_map(|id| message(world, base, *id)).collect();
        return json(serde_json::Value::Array(pins));
    }
    if path.contains("/pins/") {
        world.pinned_discord.push(last.parse().unwrap());
        return (204, Vec::new());
    }
    if path.contains("/messages/") {
        let id: u64 = last.parse().unwrap_or(0);
        if method == "DELETE" {
            world.files.retain(|_, f| f.0 != id);
            world.pinned_discord.retain(|p| *p != id);
            return (204, Vec::new());
        }
        return message(world, base, id).map_or_else(|| no(404, "Unknown Message"), json);
    }
    no(404, "Not Found")
}

fn handle(stream: TcpStream, world: &Mutex<World>, base: &str) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut words = line.split_whitespace();
    let (method, path) = (words.next().unwrap_or("").to_string(), words.next().unwrap_or("").to_string());
    let (mut length, mut token) = (0, path.split("/bot").nth(1).and_then(|r| r.split('/').next()).unwrap_or("").to_string());
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        if header.trim().is_empty() {
            break;
        }
        let lower = header.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            length = v.trim().parse().unwrap();
        }
        if lower.starts_with("authorization:") {
            token = header.split_whitespace().last().unwrap_or("").to_string();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let (code, out) = answer(&mut world.lock().unwrap(), base, &method, &path, &token, &body);
    let mut stream = stream;
    let head = format!("HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", out.len());
    let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&out));
}

fn serve() -> (String, Arc<Mutex<World>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let world: Arc<Mutex<World>> = Arc::default();
    let (shared, own) = (world.clone(), base.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (shared, own) = (shared.clone(), own.clone());
            std::thread::spawn(move || handle(stream.unwrap(), &shared, &own));
        }
    });
    (base, world)
}

const PASS: &str = "correct horse battery";
const PIECE: u64 = 1000;

fn telegram(base: &str, bots: &[&str]) -> Arc<dyn SwarmProvider> {
    Arc::new(TelegramProvider::new(bots.iter().map(|b| b.to_string()).collect(), -5).at(base))
}

fn discord(base: &str) -> Arc<dyn SwarmProvider> {
    Arc::new(DiscordProvider::new(vec!["d1".into(), "d2".into()], "42").at(base))
}

fn git(base: &str) -> Arc<dyn SwarmProvider> {
    Arc::new(GithubProvider::new(vec!["g1".into()], "me/store", "totality").at(base))
}

fn arch(base: &str) -> Arc<dyn SwarmProvider> {
    Arc::new(ArchiveProvider::new("key", "secret", "my-item").at(base))
}

fn swarm(dir: &Path, db: &str, providers: Vec<Arc<dyn SwarmProvider>>) -> SwarmOrchestrator {
    SwarmOrchestrator::new(ManifestDb::open(&dir.join(db)).unwrap(), providers, PASS).with_part_size(PIECE)
}

fn source(dir: &Path, name: &str, length: usize) -> (PathBuf, Vec<u8>) {
    let data: Vec<u8> = b"nobody else may read this line. ".iter().copied().cycle().take(length).collect();
    let path = dir.join(name);
    std::fs::write(&path, &data).unwrap();
    (path, data)
}

fn fetched(s: &SwarmOrchestrator, dir: &Path, key: &str) -> Vec<u8> {
    let back = dir.join("back");
    s.download_file(key, &back, &Quiet, &CancelToken::new()).unwrap();
    std::fs::read(&back).unwrap()
}

#[test]
fn files_go_to_both_services_sealed_and_come_back() {
    let (base, world) = serve();
    let dir = tempfile::tempdir().unwrap();
    let s = swarm(dir.path(), "a.db", vec![telegram(&base, &["t1", "t2", "t3"]), discord(&base)]);
    let (path, data) = source(dir.path(), "secret plans.txt", 12_345);
    s.upload_file(&path, "docs/secret plans.txt", &Quiet, &CancelToken::new()).unwrap();
    {
        let w = world.lock().unwrap();
        assert_eq!(w.uploads, 26, "13 pieces on each of two services");
        for (_, name, bytes) in w.files.values() {
            assert!(!name.contains("secret") && !bytes.windows(11).any(|x| x == b"nobody else"));
        }
        for bot in ["t1", "t2", "t3", "d1", "d2"] {
            assert!(w.tokens_seen.contains_key(bot), "{bot} was idle");
        }
    }
    assert!(fetched(&s, dir.path(), "docs/secret plans.txt") == data);
    s.delete_file("docs/secret plans.txt").unwrap();
    assert!(world.lock().unwrap().files.is_empty());
}

#[test]
fn being_told_to_slow_down_or_too_large_is_dealt_with() {
    let (base, world) = serve();
    let dir = tempfile::tempdir().unwrap();
    let s = swarm(dir.path(), "a.db", vec![telegram(&base, &["t1", "t2"]), discord(&base)]);
    {
        let mut w = world.lock().unwrap();
        w.busy = 4;
        w.small_messages = true;
    }
    let (path, data) = source(dir.path(), "f", 5000);
    s.upload_file(&path, "f", &Quiet, &CancelToken::new()).unwrap();
    assert_eq!(world.lock().unwrap().uploads, 10);
    world.lock().unwrap().busy = 3;
    assert!(fetched(&s, dir.path(), "f") == data);
}

#[test]
fn an_interrupted_upload_continues_where_it_stopped() {
    let (base, world) = serve();
    let dir = tempfile::tempdir().unwrap();
    let s = swarm(dir.path(), "a.db", vec![telegram(&base, &["t1"])]);
    let (path, data) = source(dir.path(), "f", 5000);
    world.lock().unwrap().refuse = 2;
    let error = s.upload_file(&path, "f", &Quiet, &CancelToken::new()).unwrap_err().to_string();
    assert!(error.contains("2 of 5") && !error.contains("t1/"), "{error}");
    assert!(s.download_file("f", &dir.path().join("early"), &Quiet, &CancelToken::new()).is_err());
    s.upload_file(&path, "f", &Quiet, &CancelToken::new()).unwrap();
    assert_eq!(world.lock().unwrap().uploads, 5, "stored pieces were sent again");
    assert!(fetched(&s, dir.path(), "f") == data);
}

#[test]
fn a_failed_new_version_leaves_the_old_one() {
    let (base, world) = serve();
    let dir = tempfile::tempdir().unwrap();
    let s = swarm(dir.path(), "a.db", vec![telegram(&base, &["t1"])]);
    let (path, old) = source(dir.path(), "f", 3000);
    s.upload_file(&path, "f", &Quiet, &CancelToken::new()).unwrap();
    std::fs::write(&path, vec![1u8; 2500]).unwrap();
    world.lock().unwrap().refuse = 1;
    assert!(s.upload_file(&path, "f", &Quiet, &CancelToken::new()).is_err());
    assert!(fetched(&s, dir.path(), "f") == old);
    assert_eq!(world.lock().unwrap().files.len(), 3, "pieces of the failed version were left");
    s.upload_file(&path, "f", &Quiet, &CancelToken::new()).unwrap();
    assert!(fetched(&s, dir.path(), "f") == vec![1u8; 2500]);
    assert_eq!(world.lock().unwrap().files.len(), 3, "pieces of the old version were left");
}

#[test]
fn a_changed_piece_is_replaced_by_the_other_copy_or_refused() {
    let (base, world) = serve();
    let dir = tempfile::tempdir().unwrap();
    let s = swarm(dir.path(), "a.db", vec![telegram(&base, &["t1"]), discord(&base)]);
    let (path, data) = source(dir.path(), "f", 2500);
    s.upload_file(&path, "f", &Quiet, &CancelToken::new()).unwrap();
    let spoil = |every: bool| {
        let mut w = world.lock().unwrap();
        let first: u64 = w.files.values().map(|f| f.0).min().unwrap();
        w.files.values_mut().filter(|f| every || f.0 == first).for_each(|f| *f.2.last_mut().unwrap() ^= 1);
    };
    spoil(false);
    assert!(fetched(&s, dir.path(), "f") == data);
    spoil(true);
    spoil(false);
    let out = dir.path().join("out");
    assert!(s.download_file("f", &out, &Quiet, &CancelToken::new()).is_err());
    assert!(!out.exists() && !dir.path().join("out.partial").exists());
}

#[test]
fn repair_makes_lost_copies_again() {
    let (base, world) = serve();
    let dir = tempfile::tempdir().unwrap();
    let s = swarm(dir.path(), "a.db", vec![telegram(&base, &["t1"]), discord(&base)]);
    let (path, data) = source(dir.path(), "f", 4000);
    s.upload_file(&path, "f", &Quiet, &CancelToken::new()).unwrap();
    let healthy = s.repair("", &Quiet, &CancelToken::new()).unwrap();
    assert_eq!((healthy.files, healthy.lost, healthy.restored, healthy.gone), (1, 0, 0, 0), "{healthy:?}");
    // one message disappears
    {
        let mut w = world.lock().unwrap();
        let first: u64 = w.files.values().map(|f| f.0).min().unwrap();
        w.files.retain(|_, f| f.0 != first);
    }
    let report = s.repair("", &Quiet, &CancelToken::new()).unwrap();
    assert!(report.lost >= 1 && report.restored == report.lost && report.gone == 0, "{report:?}");
    assert_eq!(world.lock().unwrap().files.len(), 8);
    assert!(fetched(&s, dir.path(), "f") == data);
}

#[test]
fn another_pc_finds_the_files_from_the_pinned_list() {
    for only_discord in [false, true] {
        let (base, world) = serve();
        let dir = tempfile::tempdir().unwrap();
        let both = || if only_discord { vec![discord(&base)] } else { vec![telegram(&base, &["t1"])] };
        let mut here = SwarmRemote::new(swarm(dir.path(), "here.db", both()));
        let (_, data) = source(dir.path(), "a.txt", 3500);
        source(dir.path(), "b.txt", 10);
        let names = vec![("a.txt".to_string(), "a.txt".to_string()), ("b.txt".to_string(), "b.txt".to_string())];
        here.push(dir.path(), &names, "stuff", &Quiet, &CancelToken::new()).unwrap();
        let there = swarm(dir.path(), "there.db", both());
        assert_eq!(there.fetch_list().unwrap(), 2);
        assert!(fetched(&there, dir.path(), "stuff/a.txt") == data);
        // a removal and a new name travel too, and old lists are cleared away
        here.delete(&["b.txt".to_string()], "stuff").unwrap();
        here.rename("stuff/a.txt", "stuff/c.txt").unwrap();
        there.fetch_list().unwrap();
        let listed: Vec<String> = there.list_all("").unwrap().into_values().map(|e| e.name).collect();
        assert_eq!(listed, ["stuff", "stuff/c.txt"]);
        let w = world.lock().unwrap();
        let lists = w.files.values().filter(|f| f.1 == totality_swarm::catalog::INDEX_NAME).count();
        // 4 pieces of the file, one list in a few pieces and its index
        assert!(lists == 1 && w.files.len() <= 4 + 3, "{lists} lists, {} stored", w.files.len());
    }
}

#[test]
fn a_wrong_passphrase_reads_no_list() {
    let (base, _world) = serve();
    let dir = tempfile::tempdir().unwrap();
    let mut here = SwarmRemote::new(swarm(dir.path(), "here.db", vec![telegram(&base, &["t1"])]));
    source(dir.path(), "a", 10);
    here.push(dir.path(), &[("a".to_string(), "a".to_string())], "", &Quiet, &CancelToken::new()).unwrap();
    let thief = SwarmOrchestrator::new(ManifestDb::open(&dir.path().join("t.db")).unwrap(), vec![telegram(&base, &["t1"])], "wrong passphrase!");
    assert!(thief.fetch_list().unwrap_err().to_string().contains("passphrase"));
}

#[test]
fn files_of_fileswarm_can_be_read() {
    let (base, world) = serve();
    let dir = tempfile::tempdir().unwrap();
    let (_, data) = source(dir.path(), "old", 2500);
    // as fileswarm left them: pieces as they are, on one service or the other
    {
        let mut w = world.lock().unwrap();
        w.files.insert("f1-0".into(), (1, "part001.bin".into(), data[..1500].to_vec()));
        w.files.insert("f2-0".into(), (2, "part002.bin".into(), data[1500..].to_vec()));
        // new messages must not take the numbers of these
        w.next = 2;
    }
    let sha = {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(&data))
    };
    let manifest = serde_json::json!({ "v": 1, "total_bytes": 2500, "sha256": sha, "chunk_size": 1500, "total_parts": 2, "providers": ["telegram", "discord"], "parts": [
        { "index": 0, "size": 1500, "copies": [{ "provider": "telegram", "status": "done", "ref": { "file_id": "f1-0", "message_id": 1, "bot_index": 0 } },
                                                { "provider": "githost", "status": "done", "ref": {} }] },
        { "index": 1, "size": 1000, "copies": [{ "provider": "telegram", "status": "failed" },
                                                { "provider": "discord", "status": "done", "ref": { "attachment_url": "https://cdn.example/1/2/part002.bin?ex=1", "message_id": "2", "bot_index": 1 } }] }] });
    let store = dir.path().join("store.db");
    {
        let db = rusqlite::Connection::open(&store).unwrap();
        db.execute_batch("CREATE TABLE files (id TEXT, file_name TEXT, bytes INTEGER, sha256 TEXT, manifest TEXT, deleted_at TEXT)").unwrap();
        let add = |id: &str, name: &str, m: &str, deleted: Option<&str>| {
            db.execute("INSERT INTO files VALUES (?1, ?2, 2500, ?3, ?4, ?5)", rusqlite::params![id, name, sha, m, deleted]).unwrap();
        };
        add("1", "../photos/old.bin", &manifest.to_string(), None);
        add("2", "gone.bin", &manifest.to_string(), Some("2026-01-01"));
        let mut elsewhere = manifest.clone();
        elsewhere["parts"][1]["copies"][1]["provider"] = "githost".into();
        add("3", "elsewhere.bin", &elsewhere.to_string(), None);
        add("4", "broken.bin", "not json", None);
    }
    let s = swarm(dir.path(), "a.db", vec![telegram(&base, &["t1"]), discord(&base)]);
    let report = s.import_fileswarm(&store).unwrap();
    assert_eq!((report.added, report.known, report.skipped), (1, 0, 2), "{report:?}");
    // repairing an imported file never puts its unsealed pieces where others can see them
    let public = swarm(dir.path(), "a.db", vec![telegram(&base, &["t1"]), discord(&base), git(&base), arch(&base)]);
    let repaired = public.repair("", &Quiet, &CancelToken::new()).unwrap();
    assert!(repaired.restored == 2 && repaired.problems.is_empty(), "{repaired:?}");
    {
        let w = world.lock().unwrap();
        assert!(w.repo.is_empty() && w.item.is_empty(), "unsealed pieces reached a public place");
    }
    assert_eq!(s.import_fileswarm(&store).unwrap().known, 1);
    assert!(fetched(&s, dir.path(), "fileswarm/photos/old.bin") == data);
    assert!(s.import_fileswarm(&dir.path().join("old")).is_err());
}

#[test]
fn github_and_archive_keep_sealed_pieces_and_the_list() {
    for which in ["github", "archive"] {
        let (base, world) = serve();
        let dir = tempfile::tempdir().unwrap();
        let one = || if which == "github" { vec![git(&base)] } else { vec![arch(&base)] };
        {
            let mut w = world.lock().unwrap();
            w.races = 2;
            w.limited = if which == "github" { 2 } else { 0 };
        }
        let mut here = SwarmRemote::new(swarm(dir.path(), "here.db", one()));
        let (_, data) = source(dir.path(), "secret.txt", 5500);
        here.push(dir.path(), &[("secret.txt".to_string(), "secret.txt".to_string())], "", &Quiet, &CancelToken::new()).unwrap();
        // a second change replaces the list that is kept under a fixed name
        here.rename("secret.txt", "renamed.txt").unwrap();
        {
            let w = world.lock().unwrap();
            let stored = if which == "github" { &w.repo } else { &w.item };
            assert!(stored.keys().any(|k| k.ends_with(totality_swarm::catalog::INDEX_NAME)), "{which}: the list's index is gone");
            assert!(stored.len() <= 6 + 3, "{which}: {} stored", stored.len());
            assert!(stored.iter().all(|(k, v)| !k.contains("secret") && !v.windows(11).any(|x| x == b"nobody else")));
        }
        let there = swarm(dir.path(), "there.db", one());
        assert_eq!(there.fetch_list().unwrap(), 2, "{which}");
        assert!(fetched(&there, dir.path(), "renamed.txt") == data, "{which}");
        let healthy = there.repair("", &Quiet, &CancelToken::new()).unwrap();
        assert!(healthy.lost == 0 && healthy.problems.is_empty(), "{which}: {healthy:?}");
        there.delete_file("renamed.txt").unwrap();
        let w = world.lock().unwrap();
        let stored = if which == "github" { &w.repo } else { &w.item };
        assert!(stored.len() <= 3, "{which}: pieces were left: {}", stored.len());
    }
}

#[test]
fn four_services_at_once() {
    let (base, world) = serve();
    let dir = tempfile::tempdir().unwrap();
    let s = swarm(dir.path(), "a.db", vec![telegram(&base, &["t1"]), discord(&base), git(&base), arch(&base)]);
    let (path, data) = source(dir.path(), "f", 9500);
    s.upload_file(&path, "f", &Quiet, &CancelToken::new()).unwrap();
    assert_eq!(world.lock().unwrap().uploads, 40, "10 pieces on each of four services");
    assert!(fetched(&s, dir.path(), "f") == data);
    s.delete_file("f").unwrap();
    let w = world.lock().unwrap();
    assert!(w.files.is_empty() && w.repo.is_empty() && w.item.is_empty());
}
