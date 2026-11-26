//! M4: simulated power loss at every device write during commit, then `recover`.
//! Uses an in-memory overlay over a read-only image, so the source image is never touched.
use totality_core::device::{BlockDevice, FileDevice};
use totality_core::fs::Fs;
use totality_core::tx::recover;
use totality_core::{Error, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

struct Overlay {
    base: FileDevice,
    map: HashMap<u64, Vec<u8>>,
    /// remaining commit writes before "power loss"; None = unlimited
    budget: Option<usize>,
    writes: usize,
}

impl BlockDevice for Overlay {
    fn block_size(&self) -> u32 {
        self.base.block_size()
    }
    fn set_block_size(&mut self, bs: u32) {
        self.base.set_block_size(bs)
    }
    fn len_blocks(&self) -> u64 {
        self.base.len_blocks()
    }
    fn writable(&self) -> bool {
        true
    }
    fn read(&mut self, bno: u64, buf: &mut [u8]) -> Result<()> {
        let bs = self.base.block_size() as usize;
        for (i, chunk) in buf.chunks_mut(bs).enumerate() {
            match self.map.get(&(bno + i as u64)) {
                Some(b) => chunk.copy_from_slice(b),
                None => self.base.read(bno + i as u64, chunk)?,
            }
        }
        Ok(())
    }
    fn write(&mut self, bno: u64, buf: &[u8]) -> Result<()> {
        if let Some(b) = &mut self.budget {
            if *b == 0 {
                return Err(Error::apfs("power loss"));
            }
            *b -= 1;
        }
        self.writes += 1;
        let bs = self.base.block_size() as usize;
        for (i, chunk) in buf.chunks(bs).enumerate() {
            self.map.insert(bno + i as u64, chunk.to_vec());
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

fn image() -> Option<PathBuf> {
    let dir = std::env::var("APFS_TEST_DIR").unwrap_or_else(|_| r"D:\VM".into());
    let p = Path::new(&dir).join("d_default.img");
    p.exists().then_some(p)
}

fn overlay(p: &Path) -> Overlay {
    Overlay { base: FileDevice::open(p, false).unwrap(), map: HashMap::new(), budget: None, writes: 0 }
}

fn make_src(dir: &Path) -> PathBuf {
    let src = dir.join("src");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    for i in 0..40 {
        std::fs::write(src.join("sub").join(format!("f{i}.bin")), vec![i as u8; 1000 + i * 700]).unwrap();
    }
    src
}

#[test]
fn power_loss_at_every_commit_write() {
    let Some(img) = image() else { return };
    let tmp = std::env::temp_dir().join(format!("apfs-crash-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let src = make_src(&tmp);
    let journal = tmp.join("j.undo");

    // dry run: how many blocks does the commit write?
    let mut fs = Fs::open(overlay(&img), &journal).unwrap();
    fs.put_tree(&src, "/", &mut |_| {}).unwrap();
    let before: std::collections::HashSet<u64> = fs.tx.dev.map.keys().copied().collect();
    fs.commit().unwrap();
    let dirty: Vec<u64> = fs.tx.dev.map.keys().copied().filter(|b| !before.contains(b)).collect();
    let total = dirty.len();
    assert!(total > 10, "expected a multi-block commit, got {total}");

    let mut base = FileDevice::open(&img, false).unwrap();
    let bs = base.block_size() as usize;
    let mut orig = HashMap::new();
    for &b in &dirty {
        let mut buf = vec![0u8; bs];
        base.read(b, &mut buf).unwrap();
        orig.insert(b, buf);
    }

    for k in 0..=total {
        let mut fs = Fs::open(overlay(&img), &journal).unwrap();
        fs.put_tree(&src, "/", &mut |_| {}).unwrap();
        fs.tx.dev.budget = Some(k); // fail after k device writes during commit
        let res = fs.commit();
        let mut dev = std::mem::replace(&mut fs.tx.dev, overlay(&img));
        dev.budget = None;
        if k < total {
            assert!(res.is_err(), "k={k}: commit should have failed");
            assert!(journal.exists(), "k={k}: journal must survive the crash");
            let n = recover(&mut dev, &journal).unwrap();
            assert_eq!(n, total, "k={k}");
            assert!(!journal.exists());
            for (b, o) in &orig {
                let mut now = vec![0u8; bs];
                dev.read(*b, &mut now).unwrap();
                assert!(&now == o, "k={k}: block {b} not restored");
            }
        } else {
            assert!(res.is_ok(), "k={k}: {res:?}");
            assert!(!journal.exists());
        }
    }

    // a journal cut short at any point means the write never started: recover refuses and writes nothing
    let mut fs = Fs::open(overlay(&img), &journal).unwrap();
    fs.put_tree(&src, "/", &mut |_| {}).unwrap();
    fs.tx.dev.budget = Some(0);
    assert!(fs.commit().is_err());
    let full = std::fs::read(&journal).unwrap();
    let mut dev = std::mem::replace(&mut fs.tx.dev, overlay(&img));
    dev.budget = None;
    let before = dev.writes;
    let step = (full.len() / 97).max(1);
    for len in (0..full.len()).step_by(step).chain([full.len() - 1]) {
        std::fs::write(&journal, &full[..len]).unwrap();
        assert!(recover(&mut dev, &journal).is_err(), "len={len}");
    }
    assert_eq!(dev.writes, before, "a truncated journal must not touch the device");
    std::fs::remove_dir_all(&tmp).ok();
}
