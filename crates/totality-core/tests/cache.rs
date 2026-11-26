//! The parsed-node cache must never answer with a node that is no longer on the disk. One `Fs` is kept open across
//! many commits (nothing resets its cache) and compared with a freshly opened one after each.
//! Needs `d_default.img` in APFS_TEST_DIR (default D:\VM); skipped if absent. Works on a copy of the image.
//! Set APFS_KEEP_DIR to keep the written image for an `apfsck` run.
use totality_core::common::HashSink;
use totality_core::device::FileDevice;
use totality_core::fs::Fs;
use totality_core::ROOT_INO;
use std::collections::BTreeMap;
use std::path::Path;

fn contents(fs: &mut Fs<FileDevice>) -> BTreeMap<String, (u64, [u8; 32])> {
    let mut out = BTreeMap::new();
    let mut stack = vec![(ROOT_INO, String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        for e in fs.listdir(dir).unwrap() {
            let path = format!("{prefix}/{}", e.name);
            if e.is_dir {
                out.insert(path.clone(), (0, [0; 32]));
                stack.push((e.ino, path));
            } else {
                let size = fs.inode(e.ino).unwrap().unwrap().size;
                let mut h = HashSink::new();
                fs.read_file(e.ino, &mut h).unwrap();
                out.insert(path, (size, h.finish()));
            }
        }
    }
    out
}

#[test]
fn a_long_lived_cache_agrees_with_a_fresh_one() {
    let base = Path::new(&std::env::var("APFS_TEST_DIR").unwrap_or_else(|_| r"D:\VM".into())).join("d_default.img");
    if !base.exists() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("apfs-cache-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("t.img");
    std::fs::copy(base, &img).unwrap();
    let open = |writable: bool| Fs::open(FileDevice::open(&img, writable).unwrap(), dir.join("t.undo")).unwrap();
    let src = dir.join("src");

    let mut fs = open(true);
    for round in 0..30u32 {
        // enough files that tree nodes split, then enough deletions that nodes (and their blocks) are freed and reused
        let folder = fs.ensure_dirs(&format!("/r{}", round % 4)).unwrap();
        for i in 0..120u32 {
            let len = if i % 17 == 0 { 40_000 } else { (round + i) as usize % 90 };
            std::fs::write(&src, (0..len).map(|b| (b as u32 + round * 31 + i) as u8).collect::<Vec<_>>()).unwrap();
            fs.create_file(folder, &format!("f{round}-{i}"), &src, None).unwrap();
        }
        if round % 3 == 2 {
            fs.delete_path(&format!("/r{}", (round + 2) % 4)).unwrap();
        }
        fs.commit().unwrap();
        if round % 5 == 4 {
            let cached = contents(&mut fs);
            assert_eq!(cached, contents(&mut open(false)), "round {round}");
            assert!(fs.check().unwrap().is_empty(), "round {round}");
        }
    }
    assert!(open(false).check().unwrap().is_empty());
    if let Some(keep) = std::env::var_os("APFS_KEEP_DIR") {
        std::fs::copy(&img, Path::new(&keep).join("cache.img")).unwrap();
    }
    drop(fs);
    std::fs::remove_dir_all(&dir).ok();
}
