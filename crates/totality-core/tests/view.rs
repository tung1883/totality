//! The read-only view used while a copy writes to the volume, and the overwrite safety it relies on.
//! Needs `d_default.img` in APFS_TEST_DIR (default D:\VM); skipped if absent. Works on a copy of the image.
//! Set APFS_KEEP_DIR to keep the written images for an `apfsck` run.
use totality_core::common::{sha256_file, HashSink};
use totality_core::device::FileDevice;
use totality_core::session::{CancelToken, NoProgress, Phase, ProgressInfo, Session};
use totality_core::Error;
use totality_core::view::{SharedDevice, SnapshotView};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Work {
    tag: &'static str,
    dir: PathBuf,
    img: PathBuf,
}

impl Work {
    fn new(tag: &'static str) -> Option<Work> {
        let base = Path::new(&std::env::var("APFS_TEST_DIR").unwrap_or_else(|_| r"D:\VM".into())).join("d_default.img");
        if !base.exists() {
            return None;
        }
        let dir = std::env::temp_dir().join(format!("apfs-view-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let img = dir.join("t.img");
        std::fs::copy(base, &img).unwrap();
        Some(Work { tag, dir, img })
    }

    fn journal(&self) -> PathBuf {
        self.dir.join("t.undo")
    }

    fn open(&self) -> (Session<SharedDevice<FileDevice>>, SnapshotView<FileDevice>) {
        let dev = SharedDevice::new(FileDevice::open(&self.img, true).unwrap());
        let reader = dev.read_only();
        let s = Session::open(dev, self.journal(), true, self.dir.join("trash")).unwrap().0;
        let view = SnapshotView::new(reader, s.gate.clone(), self.journal(), self.dir.join("trash"));
        (s, view)
    }

    /// Write `len` bytes of a pattern that depends on `seed` to the source file `name`; returns their hash.
    fn source(&self, name: &str, seed: u8, len: usize) -> [u8; 32] {
        let p = self.dir.join("src").join(name);
        std::fs::write(&p, (0..len).map(|i| (i % 249) as u8 ^ seed).collect::<Vec<_>>()).unwrap();
        sha256_file(&p).unwrap()
    }

    fn push(&self, s: &mut Session<SharedDevice<FileDevice>>, names: &[&str]) {
        let pairs: Vec<(String, String)> = names.iter().map(|n| (n.to_string(), n.to_string())).collect();
        s.push(&self.dir.join("src"), &pairs, "v", &NoProgress, &CancelToken::new()).unwrap();
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if let Some(keep) = std::env::var_os("APFS_KEEP_DIR") {
            std::fs::copy(&self.img, Path::new(&keep).join(format!("{}.img", self.tag))).unwrap();
        }
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn hash<D: totality_core::device::BlockDevice>(s: &mut Session<D>, path: &str) -> totality_core::Result<[u8; 32]> {
    let (ino, _) = s.stat(path)?.ok_or_else(|| Error::apfs(format!("{path} is missing")))?;
    let mut h = HashSink::new();
    s.fs().read_file(ino, &mut h)?;
    Ok(h.finish())
}

#[test]
fn a_cancelled_overwrite_leaves_the_old_file_whole() {
    let Some(w) = Work::new("cancel") else { return };
    let (mut s, _) = w.open();
    let old = w.source("f.bin", 1, 6_000_000);
    w.push(&mut s, &["f.bin"]);

    w.source("f.bin", 2, 6_000_000);
    let cancel = CancelToken::new();
    let stop = |p: &ProgressInfo| {
        if p.phase == Phase::Copying && p.bytes_done > 3_000_000 {
            cancel.cancel();
        }
    };
    let r = s.push(&w.dir.join("src"), &[("f.bin".into(), "f.bin".into())], "v", &stop, &cancel);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    assert_eq!(hash(&mut s, "v/f.bin").unwrap(), old, "old content after the cancel");
    assert!(s.check().unwrap().is_empty());
    drop(s);
    assert_eq!(hash(&mut w.open().0, "v/f.bin").unwrap(), old, "and after reopening");
}

#[test]
fn the_view_shows_the_last_commit_while_a_copy_writes() {
    let Some(w) = Work::new("during") else { return };
    let (mut s, view) = w.open();
    let old = w.source("f.bin", 1, 4_000_000);
    w.push(&mut s, &["f.bin"]);
    let new = w.source("f.bin", 2, 5_000_000);
    w.source("g.bin", 3, 3_000_000);

    let view = RefCell::new(view);
    let (before, after) = (Cell::new(0), Cell::new(0));
    let look = |p: &ProgressInfo| {
        let (n, got) = view.borrow_mut().read(|v| Ok((v.listdir("v")?.len(), hash(v, "v/f.bin")?))).unwrap();
        match p.phase {
            Phase::Preparing | Phase::Copying | Phase::Committing => {
                assert_eq!((n, got), (1, old), "{:?} at {}", p.phase, p.bytes_done);
                before.set(before.get() + 1);
            }
            Phase::Verifying => {
                assert_eq!((n, got), (2, new));
                after.set(after.get() + 1);
            }
        }
    };
    let pairs = [("f.bin".to_string(), "f.bin".to_string()), ("g.bin".to_string(), "g.bin".to_string())];
    s.push(&w.dir.join("src"), &pairs, "v", &look, &CancelToken::new()).unwrap();
    assert!(before.get() > 3 && after.get() == 2, "{} / {}", before.get(), after.get());
    assert!(s.check().unwrap().is_empty());
}

/// A reader on another thread while the writer overwrites, cancels, deletes and creates: it must always get a
/// whole, committed file, never an error or a mix.
#[test]
fn the_view_holds_up_under_concurrent_writes() {
    let Some(w) = Work::new("stress") else { return };
    let (mut s, mut view) = w.open();
    let versions: Vec<[u8; 32]> = (0..4u8)
        .map(|i| {
            // more than one 1 MiB step, so a cancel after the first step still stops the copy
            w.source(&format!("v{i}"), i + 10, 1_500_000 + i as usize * 300_000)
        })
        .collect();
    let put = |s: &mut Session<SharedDevice<FileDevice>>, i: usize, p: &dyn totality_core::session::Progress, c: &CancelToken| s.push(&w.dir.join("src"), &[(format!("v{i}"), "f.bin".into())], "v", p, c);
    put(&mut s, 0, &NoProgress, &CancelToken::new()).unwrap();

    let done = AtomicBool::new(false);
    let reads = AtomicUsize::new(0);
    std::thread::scope(|t| {
        // stops the reader even when an assert below fails
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let _stop = Stop(&done);
        t.spawn(|| {
            while !done.load(Ordering::SeqCst) {
                let got = view.read(|v| {
                    v.listdir("v")?;
                    v.tree("")?;
                    hash(v, "v/f.bin")
                });
                let got = got.expect("view read");
                assert!(versions.contains(&got), "a mixed or half-written file");
                reads.fetch_add(1, Ordering::SeqCst);
            }
        });
        for round in 0..40 {
            let i = round % 4;
            if round % 3 == 0 {
                let c = CancelToken::new();
                let stop = |p: &ProgressInfo| {
                    if p.phase == Phase::Copying && p.bytes_done > 0 {
                        c.cancel();
                    }
                };
                assert!(put(&mut s, i, &stop, &c).is_err());
            } else {
                put(&mut s, i, &NoProgress, &CancelToken::new()).unwrap();
            }
            if round % 5 == 0 {
                s.push(&w.dir.join("src"), &[("v1".into(), "extra.bin".into())], "v", &NoProgress, &CancelToken::new()).unwrap();
                s.delete(&["extra.bin".into()], "v").unwrap();
                s.mkdir(&format!("v/d{round}")).unwrap();
            }
        }
    });
    assert!(reads.load(Ordering::SeqCst) > 20, "the reader barely ran: {}", reads.load(Ordering::SeqCst));
    assert!(s.check().unwrap().is_empty());
}
