//! Port of test_native_session.py: two-way sync end to end on an image copy (conflicts, trash, folder removal).
use totality_transfer::common::{local_tree, sha256_file, hex};
use totality_core::device::FileDevice;
use totality_transfer::session::{CancelToken, NoProgress, Session};
use totality_sync::{plan, run, Pair, Plan, RunOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

fn write(root: &Path, rel: &str, data: &[u8], mtime: Option<u64>) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, data).unwrap();
    if let Some(m) = mtime {
        std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(m)).unwrap();
    }
}

fn read(root: &Path, rel: &str) -> Vec<u8> {
    std::fs::read(root.join(rel)).unwrap()
}

fn sync(s: &mut Session<FileDevice>, pair: &Pair) -> Plan {
    let (p, l, r) = plan(s, pair, false).unwrap();
    eprintln!("  plan: {:?}", p.counts());
    let mut log = |m: &str| eprintln!("    {m}");
    run(s, pair, &p, &l, &r, &mut RunOptions { progress: &NoProgress, cancel: &CancelToken::new(), log: &mut log }).unwrap();
    p
}

#[test]
fn two_way_sync_end_to_end() {
    let dir = std::env::var("APFS_TEST_DIR").unwrap_or_else(|_| r"D:\VM".into());
    let base = Path::new(&dir).join("d_default.img");
    if !base.exists() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("natsync-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let img = tmp.join("t.img");
    std::fs::copy(&base, &img).unwrap();
    let (local, trash, state) = (tmp.join("local"), tmp.join("trash"), tmp.join("state.json"));
    std::fs::create_dir_all(&local).unwrap();

    let t0 = std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() - 10_000;
    for n in ["keep.txt", "edit-local.txt", "edit-remote.txt", "del-local.txt", "del-remote.txt", "conflict.txt"] {
        write(&local, n, if n == "keep.txt" { b"keep" } else if n == "conflict.txt" { b"base" } else if n.starts_with("edit") { b"v1" } else { b"x" }, Some(t0));
    }
    write(&local, "folder/ünï 漫画.txt", "unicode".as_bytes(), Some(t0));
    write(&local, "folder/big.bin", &(0..2_000_000u32).map(|i| (i * 7 % 253) as u8).collect::<Vec<_>>(), Some(t0));
    let pair = Pair::new(&local, "synctest", &state).unwrap();

    let dev = FileDevice::open(&img, true).unwrap();
    let (mut s, _) = Session::open(dev, format!("{}.undo", img.display()), true, &trash).unwrap();
    let push1 = |s: &mut Session<FileDevice>, root: &Path, n: &str| {
        s.push(root, &[(n.to_string(), n.to_string())], "synctest", &NoProgress, &CancelToken::new()).unwrap();
    };

    eprintln!("1. first sync");
    sync(&mut s, &pair);
    let r = s.tree("synctest").unwrap();
    for k in ["keep.txt", "folder/big.bin", "folder/ünï 漫画.txt"] {
        assert!(r.contains_key(&totality_transfer::common::key(k)), "{k} missing: {:?}", r.keys());
    }

    eprintln!("2. no-op");
    assert!(sync(&mut s, &pair).is_empty());

    eprintln!("3. edits, deletes, conflict on both sides");
    let t1 = t0 + 5000;
    write(&local, "edit-local.txt", b"v2-local", Some(t1));
    let stage = tmp.join("stage");
    write(&stage, "edit-remote.txt", b"v2-remote-longer", Some(t1));
    push1(&mut s, &stage, "edit-remote.txt");
    std::fs::remove_file(local.join("del-local.txt")).unwrap();
    s.delete(&["del-remote.txt".into()], "synctest").unwrap();
    write(&local, "conflict.txt", b"local-wins-newer", Some(t1 + 100));
    let stage2 = tmp.join("stage2");
    write(&stage2, "conflict.txt", b"remote-older!!", Some(t1));
    push1(&mut s, &stage2, "conflict.txt");
    write(&local, "new-local.txt", b"nl", Some(t1));
    write(&stage, "new-remote.txt", b"nr", Some(t1));
    push1(&mut s, &stage, "new-remote.txt");
    sync(&mut s, &pair);

    let l = local_tree(&local).unwrap();
    let r = s.tree("synctest").unwrap();
    assert_eq!(read(&local, "edit-remote.txt"), b"v2-remote-longer");
    assert!(!l.contains_key("del-remote.txt") && !r.contains_key("del-local.txt"));
    assert_eq!(read(&local, "new-remote.txt"), b"nr");
    assert!(r.contains_key("new-local.txt"));
    assert_eq!(read(&local, "conflict.txt"), b"local-wins-newer");
    assert!(l.keys().any(|k| k.contains(".conflict-")), "older disk copy should be kept on the PC");
    let h = s.sha256(&["edit-local.txt".into()], "synctest").unwrap();
    assert_eq!(h["edit-local.txt"], hex(&sha256_file(&local.join("edit-local.txt")).unwrap()));
    assert!(trash.is_dir(), "disk-side deletes should leave a copy on the PC");

    eprintln!("4. conflict copy propagates, then settles");
    sync(&mut s, &pair);
    assert!(sync(&mut s, &pair).is_empty());

    eprintln!("5. delete a whole folder locally");
    std::fs::remove_dir_all(local.join("folder")).unwrap();
    sync(&mut s, &pair);
    assert!(!s.tree("synctest").unwrap().keys().any(|k| k.starts_with("folder")));
    assert!(sync(&mut s, &pair).is_empty());

    let problems = s.check().unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    drop(s);
    let _: PathBuf = tmp.clone();
    std::fs::remove_dir_all(&tmp).ok();
}
