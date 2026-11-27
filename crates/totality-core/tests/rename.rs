//! Rename, move and the Mac trash folder. Needs `d_default.img` and `d_z.img` in APFS_TEST_DIR (default D:\VM);
//! skipped if absent. Works on copies. Set APFS_KEEP_DIR to keep the written images for an `apfsck` run.
use totality_core::common::sha256_file;
use totality_core::device::FileDevice;
use totality_core::session::{expand_local, CancelToken, NoProgress, Session};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

struct Work {
    dir: PathBuf,
    img: PathBuf,
    name: String,
}

impl Work {
    fn new(base: &str, tag: &str) -> Option<Work> {
        let from = Path::new(&std::env::var("APFS_TEST_DIR").unwrap_or_else(|_| r"D:\VM".into())).join(base);
        if !from.exists() {
            return None;
        }
        let name = format!("{tag}-{}", base.trim_end_matches(".img"));
        let dir = std::env::temp_dir().join(format!("apfs-ren-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let img = dir.join("t.img");
        std::fs::copy(from, &img).unwrap();
        Some(Work { dir, img, name })
    }
    fn open(&self) -> Session<FileDevice> {
        Session::open(FileDevice::open(&self.img, true).unwrap(), self.dir.join("t.undo"), true, self.dir.join("trash")).unwrap().0
    }
    fn put(&self, s: &mut Session<FileDevice>, files: &[(&str, usize)], dest: &str) {
        let src = self.dir.join("src");
        let mut top = Vec::new();
        for (f, len) in files {
            let p = src.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, (0..*len).map(|i| (i % 251) as u8 ^ f.len() as u8).collect::<Vec<_>>()).unwrap();
            let first = f.split('/').next().unwrap().to_string();
            if !top.contains(&first) {
                top.push(first);
            }
        }
        s.push(&src, &expand_local(&src, &top).unwrap(), dest, &NoProgress, &CancelToken::new()).unwrap();
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if let Some(keep) = std::env::var_os("APFS_KEEP_DIR") {
            std::fs::copy(&self.img, Path::new(&keep).join(format!("{}.img", self.name))).unwrap();
        }
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

/// path -> (size, sha-256 of files) of everything below `at`
fn contents(s: &mut Session<FileDevice>, at: &str) -> BTreeMap<String, (u64, String)> {
    let tree = s.tree(at).unwrap();
    let files: Vec<String> = tree.values().filter(|e| e.kind == 'f').map(|e| e.name.clone()).collect();
    let mut hashes = s.sha256(&files, at).unwrap();
    tree.into_iter().map(|(k, e)| (e.name, (e.size, hashes.remove(&k).unwrap_or_default()))).collect()
}

fn mv(s: &mut Session<FileDevice>, from: &str, to: &str) -> totality_core::Result<()> {
    s.move_many(&[(from.to_string(), to.to_string())])
}

fn checked(w: &Work, s: Session<FileDevice>) -> Session<FileDevice> {
    drop(s);
    let mut s = w.open();
    let problems = s.check().unwrap();
    assert!(problems.is_empty(), "{}: {problems:?}", w.name);
    s
}

#[test]
fn rename_and_move_keep_every_byte() {
    for base in ["d_default.img", "d_z.img"] {
        let Some(w) = Work::new(base, "move") else { return };
        let mut s = w.open();
        w.put(&mut s, &[("proj/a.txt", 10), ("proj/sub/deep/b.bin", 70_000), ("proj/sub/empty", 0), ("lone.txt", 5000)], "in");
        let before = contents(&mut s, "in/proj");
        let lone = s.sha256(&["lone.txt".into()], "in").unwrap()["lone.txt"].clone();

        // a new name in the same folder, a longer and a shorter one, and one with other characters
        mv(&mut s, "in/lone.txt", "in/a much longer name than before.txt").unwrap();
        mv(&mut s, "in/a much longer name than before.txt", "in/b.t").unwrap();
        mv(&mut s, "in/b.t", "in/Grüße 漫画.txt").unwrap();
        assert!(s.stat("in/lone.txt").unwrap().is_none());
        assert_eq!(s.sha256(&["Grüße 漫画.txt".into()], "in").unwrap().into_values().next().unwrap(), lone);
        // only the letter case changes
        mv(&mut s, "in/Grüße 漫画.txt", "in/GRÜSSE.txt").unwrap();
        mv(&mut s, "in/GRÜSSE.txt", "in/grüsse.TXT").unwrap();
        assert!(s.listdir("in").unwrap().iter().any(|e| e.name == "grüsse.TXT"));
        s = checked(&w, s);

        // a whole folder to another place, folders made on the way
        mv(&mut s, "in/proj", "other/place/renamed").unwrap();
        assert!(s.stat("in/proj").unwrap().is_none());
        assert_eq!(contents(&mut s, "other/place/renamed"), before, "{base}");
        // a file out of a folder, up to the root
        mv(&mut s, "other/place/renamed/sub/deep/b.bin", "b.bin").unwrap();
        assert_eq!(s.stat("b.bin").unwrap().unwrap().1.size, 70_000);
        s = checked(&w, s);

        // what must be refused, changing nothing
        let all = contents(&mut s, "");
        assert!(mv(&mut s, "other", "other/place/inside itself").is_err());
        assert!(mv(&mut s, "other", "other/again").is_err());
        assert!(mv(&mut s, "b.bin", "in/grüsse.TXT").is_err(), "the target exists");
        assert!(mv(&mut s, "missing", "x").is_err());
        assert!(mv(&mut s, "", "x").is_err());
        // all or nothing: the second move fails, so the first does not happen either
        assert!(s.move_many(&[("b.bin".into(), "moved.bin".into()), ("missing".into(), "y".into())]).is_err());
        assert_eq!(contents(&mut s, ""), all, "{base}");
        // a renamed item can be deleted like any other
        s.delete(&["b.bin".into()], "").unwrap();
        s.delete(&["other".into()], "").unwrap();
        checked(&w, s);
    }
}

#[test]
fn many_moves_split_and_empty_tree_nodes() {
    let Some(w) = Work::new("d_default.img", "many") else { return };
    let mut s = w.open();
    let names: Vec<String> = (0..1500).map(|i| format!("m/file number {i:05}.dat")).collect();
    let files: Vec<(&str, usize)> = names.iter().enumerate().map(|(i, n)| (n.as_str(), i % 40)).collect();
    w.put(&mut s, &files, "in");
    let before = contents(&mut s, "in/m");
    let moves: Vec<(String, String)> = (0..1500).map(|i| (format!("in/m/file number {i:05}.dat"), format!("out/{}/renamed {i}", i % 3))).collect();
    s.move_many(&moves).unwrap();
    let mut s = checked(&w, s);
    assert!(s.listdir("in/m").unwrap().is_empty());
    for (i, (_, to)) in moves.iter().enumerate() {
        let (size, _) = &before[&format!("file number {i:05}.dat")];
        assert_eq!(s.stat(to).unwrap().unwrap().1.size, *size, "{to}");
    }
    let back: Vec<(String, String)> = moves.iter().map(|(a, b)| (b.clone(), a.clone())).collect();
    s.move_many(&back).unwrap();
    let mut s = checked(&w, s);
    assert_eq!(contents(&mut s, "in/m"), before);
}

#[test]
fn the_mac_trash_folder() {
    for base in ["d_default.img", "d_z.img"] {
        let Some(w) = Work::new(base, "trash") else { return };
        let mut s = w.open();
        w.put(&mut s, &[("doc.txt", 1234)], "in");
        let want = sha256_file(&w.dir.join("src/doc.txt")).unwrap();
        let bin = s.trash_folder("in/doc.txt").unwrap();
        assert_eq!(bin, ".Trashes/501");
        assert_eq!(s.trash_folder("in/doc.txt").unwrap(), bin, "made once");
        let ino = s.stat(".Trashes").unwrap().unwrap().0;
        let top = s.fs().inode(ino).unwrap().unwrap();
        assert_eq!((top.uid, top.mode & 0o7777), (0, 0o1333));
        mv(&mut s, "in/doc.txt", &format!("{bin}/doc.txt")).unwrap();
        let mut s = checked(&w, s);
        // hidden from listings, still there
        assert!(s.listdir("").unwrap().iter().all(|e| e.name != ".Trashes"));
        let got = s.sha256(&["doc.txt".into()], &bin).unwrap();
        assert_eq!(got["doc.txt"], totality_core::common::hex(&want));
        mv(&mut s, &format!("{bin}/doc.txt"), "in/doc.txt").unwrap();
        assert!(s.stat("in/doc.txt").unwrap().is_some());
        let r = s.move_many(&[("in/doc.txt".into(), "in/doc.txt/x".into())]);
        assert!(!matches!(r, Ok(())), "{r:?}");
        checked(&w, s);
    }
}
