//! M6: Session API — push/pull round trip with verification, overwrite, read-only guard, and
//! cancel-before-commit leaving every allocated block untouched.
#[path = "../../totality-core/tests/common/mod.rs"]
mod common;

use totality_transfer::common::sha256_file;
use totality_core::device::{BlockDevice, FileDevice};
use totality_core::fs::Fs;
use totality_transfer::session::{expand_local, CancelToken, NoProgress, Phase, ProgressInfo, Session};
use totality_core::Error;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

fn base_image() -> Option<PathBuf> {
    common::image("d_default.img")
}

struct Work {
    dir: PathBuf,
    img: PathBuf,
}

impl Work {
    fn new(tag: &str, base: &Path) -> Work {
        let dir = std::env::temp_dir().join(format!("apfs-sess-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let img = dir.join("t.img");
        std::fs::copy(base, &img).unwrap();
        Work { dir, img }
    }
    fn open(&self, writable: bool) -> Session<FileDevice> {
        let dev = FileDevice::open(&self.img, writable).unwrap();
        Session::open(dev, format!("{}.undo", self.img.display()), writable, self.dir.join("trash")).unwrap().0
    }
    fn src(&self) -> PathBuf {
        let s = self.dir.join("src");
        std::fs::create_dir_all(s.join("deep/er")).unwrap();
        std::fs::write(s.join("a.txt"), b"hello").unwrap();
        std::fs::write(s.join("empty"), b"").unwrap();
        std::fs::write(s.join("deep/er/big.bin"), (0..3_000_000u32).map(|i| (i % 251) as u8).collect::<Vec<_>>()).unwrap();
        s
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let name = self.dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
        common::keep(&self.img, &name);
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

#[test]
fn push_pull_verify_overwrite() {
    let Some(base) = base_image() else { return };
    let w = Work::new("rt", &base);
    let src = w.src();
    let names = expand_local(&src, &["a.txt".into(), "empty".into(), "deep".into()]).unwrap();

    let phases = std::sync::Mutex::new(Vec::<Phase>::new());
    let prog = |p: &ProgressInfo| {
        let mut v = phases.lock().unwrap();
        if v.last() != Some(&p.phase) {
            v.push(p.phase);
        }
    };
    let mut s = w.open(true);
    s.push(&src, &names, "in/here", &prog, &CancelToken::new()).unwrap();
    assert_eq!(*phases.lock().unwrap(), [Phase::Preparing, Phase::Copying, Phase::Committing, Phase::Verifying]);
    assert!(s.check().unwrap().is_empty());

    // overwrite a.txt with different content in the same call
    std::fs::write(src.join("a.txt"), b"hello again, longer").unwrap();
    s.push(&src, &[("a.txt".into(), "a.txt".into())], "in/here", &NoProgress, &CancelToken::new()).unwrap();
    assert!(s.check().unwrap().is_empty());

    let tree = s.tree("in/here").unwrap();
    assert_eq!(tree["a.txt"].size, 19);
    assert_eq!(tree["deep/er/big.bin"].size, 3_000_000);

    let out = w.dir.join("out");
    let names: Vec<String> = vec!["a.txt".into(), "empty".into(), "deep/er/big.bin".into()];
    s.pull(&names, &out, "in/here", &BTreeMap::new(), &NoProgress, &CancelToken::new()).unwrap();
    for n in &names {
        assert_eq!(sha256_file(&out.join(n)).unwrap(), sha256_file(&src.join(n)).unwrap(), "{n}");
    }
    // deleting a folder frees everything it held
    let free_before = s.free_bytes();
    s.delete(&["in".into()], "").unwrap();
    assert!(s.free_bytes() > free_before);
    assert!(s.check().unwrap().is_empty());
    assert!(!PathBuf::from(format!("{}.undo", w.img.display())).exists());
}

#[test]
fn read_only_refuses_writes() {
    let Some(base) = base_image() else { return };
    let w = Work::new("ro", &base);
    let src = w.src();
    let mut s = w.open(false);
    let r = s.push(&src, &[("a.txt".into(), "a.txt".into())], "", &NoProgress, &CancelToken::new());
    assert!(matches!(r, Err(Error::ReadOnly)));
    assert!(s.mkdir("x").is_err());
    assert!(s.delete(&["x".into()], "").is_err());
}

/// 8.3 M6: cancelling before commit changes no allocated block.
#[test]
fn cancel_before_commit_leaves_allocated_blocks_identical() {
    let Some(base) = base_image() else { return };
    let w = Work::new("cancel", &base);
    let src = w.src();
    let names = expand_local(&src, &["a.txt".into(), "deep".into()]).unwrap();

    let cancel = CancelToken::new();
    let calls = AtomicU32::new(0);
    let c2 = cancel.clone();
    let prog = move |p: &ProgressInfo| {
        // cancel once some data has been written
        if p.phase == Phase::Copying && p.bytes_done > 1_000_000 && calls.fetch_add(1, Ordering::SeqCst) == 0 {
            c2.cancel();
        }
    };
    let mut s = w.open(true);
    let r = s.push(&src, &names, "", &prog, &cancel);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    drop(s);
    assert!(!PathBuf::from(format!("{}.undo", w.img.display())).exists(), "no commit, so no journal");

    // compare with the pristine image: every block that was allocated there must be identical
    let mut orig_fs = Fs::open(FileDevice::open(&base, false).unwrap(), w.dir.join("o.undo")).unwrap();
    let mut a = FileDevice::open(&base, false).unwrap();
    let mut b = FileDevice::open(&w.img, false).unwrap();
    let (mut x, mut y) = (vec![0u8; 4096], vec![0u8; 4096]);
    let (mut checked, mut changed_free) = (0u64, 0u64);
    for bno in 0..a.len_blocks() {
        a.read(bno, &mut x).unwrap();
        b.read(bno, &mut y).unwrap();
        if x == y {
            continue;
        }
        let alloc = orig_fs.space.is_allocated(&mut orig_fs.tx, bno).unwrap();
        assert!(!alloc, "allocated block {bno} was modified by a cancelled copy");
        changed_free += 1;
        checked += 1;
    }
    eprintln!("cancel: {changed_free} free-space data blocks written, {checked} differing, 0 allocated touched");
    assert!(changed_free > 0, "test should have written some data before cancelling");
    // and the volume still opens and checks clean, without the cancelled files
    let mut s = w.open(false);
    assert!(s.check().unwrap().is_empty());
    assert!(s.tree("").unwrap().get("a.txt").is_none());
}
