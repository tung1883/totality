//! The undo journal: a commit cut off anywhere, also half way through a block, is rolled back; a journal
//! that is damaged or belongs to another volume changes nothing. Runs in memory, without a disk image.
use std::path::{Path, PathBuf};
use totality_core::device::BlockDevice;
use totality_core::tx::{recover, Tx, JOURNAL_MAGIC};
use totality_core::{Error, Result};

const BS: usize = 4096;
const BLOCKS: usize = 64;

#[derive(Clone)]
struct Mem {
    data: Vec<u8>,
    /// blocks that can still be written before the power goes
    power: Option<usize>,
    /// the last write before the power goes reaches the disk only in part
    torn: usize,
    flushes_left: Option<usize>,
}

impl Mem {
    fn new() -> Mem {
        let mut data: Vec<u8> = (0..BS * BLOCKS).map(|i| (i % 251) as u8).collect();
        data[72..88].copy_from_slice(b"this volume's id");
        Mem { data, power: None, torn: 0, flushes_left: None }
    }
}

impl BlockDevice for Mem {
    fn block_size(&self) -> u32 {
        BS as u32
    }
    fn set_block_size(&mut self, _: u32) {}
    fn len_blocks(&self) -> u64 {
        BLOCKS as u64
    }
    fn writable(&self) -> bool {
        true
    }
    fn read(&mut self, bno: u64, buf: &mut [u8]) -> Result<()> {
        let at = bno as usize * BS;
        buf.copy_from_slice(&self.data[at..at + buf.len()]);
        Ok(())
    }
    fn write(&mut self, bno: u64, buf: &[u8]) -> Result<()> {
        let at = bno as usize * BS;
        match &mut self.power {
            Some(0) => {
                self.data[at..at + self.torn].copy_from_slice(&buf[..self.torn]);
                self.torn = 0;
                return Err(Error::apfs("power loss"));
            }
            Some(n) => *n -= 1,
            None => {}
        }
        self.data[at..at + buf.len()].copy_from_slice(buf);
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        match &mut self.flushes_left {
            Some(0) => Err(Error::apfs("flush failed")),
            Some(n) => {
                *n -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let path = std::env::temp_dir().join(format!("apfs-journal-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Folder(path)
    }
    fn journal(&self) -> PathBuf {
        self.0.join("j.undo")
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const CHANGED: [u64; 5] = [0, 3, 9, 10, 63];

/// Changes a few blocks, block 0 among them, and commits.
fn change(device: Mem, journal: &Path) -> (Mem, Result<()>) {
    let mut tx = Tx::new(device, journal);
    for bno in CHANGED {
        let mut block = tx.read(bno).unwrap();
        for (i, b) in block.iter_mut().enumerate() {
            // block 0 keeps its identifier, as a real superblock does
            if bno != 0 || !(72..88).contains(&i) {
                *b ^= 0x5A;
            }
        }
        tx.write(bno, &block).unwrap();
    }
    let done = tx.commit();
    (tx.dev, done)
}

/// A device and journal as a power cut in the middle of the commit leaves them.
fn interrupted(folder: &Folder, writes: usize, torn: usize) -> Mem {
    let mut device = Mem::new();
    device.power = Some(writes);
    device.torn = torn;
    let (mut device, done) = change(device, &folder.journal());
    assert!(done.is_err());
    device.power = None;
    device
}

#[test]
fn a_commit_cut_off_anywhere_is_rolled_back() {
    let folder = Folder::new("cut");
    let clean = Mem::new();
    for writes in 0..CHANGED.len() {
        // not at all, a sector, half a block, all but the last byte; past the identifier in block 0 and before it
        for torn in [0, 40, 80, 512, BS / 2, BS - 1] {
            let mut device = interrupted(&folder, writes, torn);
            assert_eq!(recover(&mut device, &folder.journal()).unwrap(), CHANGED.len(), "writes {writes}, torn {torn}");
            assert!(device.data == clean.data, "writes {writes}, torn {torn}: not as before");
            assert!(!folder.journal().exists());
        }
    }
    let (device, done) = change(Mem::new(), &folder.journal());
    done.unwrap();
    assert!(device.data != clean.data && !folder.journal().exists());
}

#[test]
fn a_damaged_journal_changes_nothing() {
    let folder = Folder::new("damaged");
    let device = interrupted(&folder, 2, 0);
    let good = std::fs::read(folder.journal()).unwrap();
    let mut positions: Vec<usize> = (0..80).collect();
    positions.extend((80..good.len()).step_by(701));
    positions.push(good.len() - 1);
    for at in positions {
        let mut bad = good.clone();
        bad[at] ^= 1;
        std::fs::write(folder.journal(), &bad).unwrap();
        let mut copy = device.clone();
        assert!(recover(&mut copy, &folder.journal()).is_err(), "byte {at}");
        assert!(copy.data == device.data && folder.journal().exists(), "byte {at}");
    }
    for length in [0, 5, 16, 40, 79, 80, 81, good.len() - 1] {
        std::fs::write(folder.journal(), &good[..length]).unwrap();
        let mut copy = device.clone();
        assert!(recover(&mut copy, &folder.journal()).is_err(), "length {length}");
        assert!(copy.data == device.data, "length {length}");
    }
}

#[test]
fn a_journal_of_another_volume_changes_nothing() {
    let folder = Folder::new("other");
    interrupted(&folder, 2, 0);
    let mut other = Mem::new();
    other.data[72..88].copy_from_slice(b"some other drive");
    let before = other.data.clone();
    // block 0 of that drive does not carry the identifier, and the journal's copy of block 0 is not asked
    // when the drive's own block 0 names another volume
    let result = recover(&mut other, &folder.journal());
    assert!(result.is_err(), "{result:?}");
    assert!(other.data == before && folder.journal().exists());
}

#[test]
fn what_is_left_of_an_unfinished_journal_is_swept_away() {
    let folder = Folder::new("partial");
    let partial = folder.0.join("j.undo.partial");
    std::fs::write(&partial, b"half a journal").unwrap();
    let mut device = Mem::new();
    assert_eq!(recover(&mut device, &folder.journal()).unwrap(), 0);
    assert!(!partial.exists());
}

#[test]
fn a_device_that_cannot_flush_is_not_written_to() {
    let folder = Folder::new("flush");
    let mut device = Mem::new();
    device.flushes_left = Some(0);
    let (device, done) = change(device, &folder.journal());
    assert!(done.is_err() && device.data == Mem::new().data && !folder.journal().exists());
    // failing after the blocks are written keeps the journal, to roll back with
    let mut device = Mem::new();
    device.flushes_left = Some(1);
    let (mut device, done) = change(device, &folder.journal());
    assert!(done.is_err() && folder.journal().exists());
    device.flushes_left = None;
    recover(&mut device, &folder.journal()).unwrap();
    assert!(device.data == Mem::new().data);
}

#[test]
fn journals_of_the_first_format_are_still_rolled_back() {
    let folder = Folder::new("old");
    let clean = Mem::new();
    let mut old = JOURNAL_MAGIC.to_vec();
    old.extend_from_slice(&(BS as u32).to_le_bytes());
    old.extend_from_slice(&1u32.to_le_bytes());
    old.extend_from_slice(&7u64.to_le_bytes());
    old.extend_from_slice(&clean.data[7 * BS..8 * BS]);
    std::fs::write(folder.journal(), &old).unwrap();
    let mut device = clean.clone();
    device.data[7 * BS..8 * BS].fill(0);
    assert_eq!(recover(&mut device, &folder.journal()).unwrap(), 1);
    assert!(device.data == clean.data);
    // an entry that points past the disk, and a count that cannot be true
    for (count, bno) in [(1u32, 1u64 << 40), (u32::MAX, 7)] {
        old[20..24].copy_from_slice(&count.to_le_bytes());
        old[24..32].copy_from_slice(&bno.to_le_bytes());
        std::fs::write(folder.journal(), &old).unwrap();
        assert!(recover(&mut device, &folder.journal()).is_err());
        assert!(device.data == clean.data);
    }
}
