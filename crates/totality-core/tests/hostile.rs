//! Disks come from anywhere. Metadata is damaged at random, checksums are made right again so that the
//! damage reaches the parsers, and then the volume is read and written. Every outcome but a panic, a
//! hang or a runaway allocation is fine. The input is seeded: `HOSTILE_SEED=n` runs one case.
//! Needs `d_default.img` in APFS_TEST_DIR. Writes go to memory; the image is only read.
mod common;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use totality_core::checksum::set_cksum;
use totality_core::device::{BlockDevice, FileDevice};
use totality_core::fs::Fs;
use totality_core::{Error, Result, ROOT_INO};

type Blocks = HashMap<u64, Vec<u8>>;

/// An image under changes kept in memory. Blocks are 4096 bytes, as on the test images.
struct Overlay {
    base: FileDevice,
    shared: Arc<Blocks>,
    own: Blocks,
    bs: u32,
    /// blocks read, when asked to note them
    reads: Option<Arc<Mutex<HashSet<u64>>>>,
}

impl Overlay {
    fn new(image: &Path, shared: Arc<Blocks>) -> Overlay {
        Overlay { base: FileDevice::open(image, false).unwrap(), shared, own: HashMap::new(), bs: 4096, reads: None }
    }
}

impl BlockDevice for Overlay {
    fn block_size(&self) -> u32 {
        self.bs
    }
    fn set_block_size(&mut self, bs: u32) {
        self.bs = bs;
        self.base.set_block_size(bs);
    }
    fn len_blocks(&self) -> u64 {
        self.base.len_blocks()
    }
    fn writable(&self) -> bool {
        true
    }
    fn read(&mut self, bno: u64, buf: &mut [u8]) -> Result<()> {
        if self.bs != 4096 {
            return Err(Error::apfs("another block size"));
        }
        for (i, chunk) in buf.chunks_mut(4096).enumerate() {
            let at = bno.checked_add(i as u64).filter(|&b| b < self.base.len_blocks()).ok_or_else(|| Error::apfs("read past the end"))?;
            if let Some(reads) = &self.reads {
                reads.lock().unwrap().insert(at);
            }
            match self.own.get(&at).or_else(|| self.shared.get(&at)) {
                Some(b) => chunk.copy_from_slice(b),
                None => self.base.read(at, chunk)?,
            }
        }
        Ok(())
    }
    fn write(&mut self, bno: u64, buf: &[u8]) -> Result<()> {
        for (i, chunk) in buf.chunks(self.bs as usize).enumerate() {
            let at = bno.checked_add(i as u64).filter(|&b| b < self.base.len_blocks()).ok_or_else(|| Error::apfs("write past the end"))?;
            if self.own.len() > 20_000 {
                return Err(Error::apfs("too much written"));
            }
            self.own.insert(at, chunk.to_vec());
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Takes what a file holds, up to a limit: a damaged size must not keep the test busy for ever.
struct Capped(u64);

impl Write for Capped {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0 += b.len() as u64;
        if self.0 > 4 << 20 {
            return Err(std::io::Error::other("long enough"));
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// The image with enough files on it that its trees have several levels, and the blocks that matter.
fn prepare(image: &Path, work: &Path) -> (Arc<Blocks>, Vec<u64>) {
    let mut fs = Fs::open(Overlay::new(image, Arc::default()), work.join("prepare.undo")).unwrap();
    let source = work.join("source");
    std::fs::write(&source, vec![7u8; 9000]).unwrap();
    for folder in 0..4 {
        let dir = fs.mkdir(ROOT_INO, &format!("folder{folder}"), None).unwrap();
        for i in 0..90 {
            fs.create_file(dir, &format!("a file with a longer name {i}.bin"), &source, None).unwrap();
        }
    }
    fs.commit().unwrap();
    let blocks: Arc<Blocks> = Arc::new(fs.tx.dev.own.clone());
    drop(fs);
    // damage is only worth something in blocks that are really looked at: note them on an undamaged run
    let reads: Arc<Mutex<HashSet<u64>>> = Arc::default();
    let mut device = Overlay::new(image, blocks.clone());
    device.reads = Some(reads.clone());
    exercise(device, work, &source, 0);
    let mut live: Vec<u64> = reads.lock().unwrap().iter().copied().collect();
    live.sort_unstable();
    // file data is not parsed: keep what looks like an object of a type this program reads
    let mut look = Overlay::new(image, blocks.clone());
    let mut data = vec![0u8; 4096];
    live.retain(|&bno| {
        look.read(bno, &mut data).unwrap();
        matches!(u32::from_le_bytes(data[24..28].try_into().unwrap()) & 0xFFFF, 1 | 2 | 3 | 5 | 7 | 11 | 12 | 13)
    });
    (blocks, live)
}

fn damage(rng: &mut Rng, device: &mut Overlay, blocks: &[u64]) {
    const VALUES: [u64; 12] = [0, 1, 2, 7, 0xFF, 0xFFFF, 0x7FFF_FFFF, 0xFFFF_FFFF, 0x1_0000_0000, u64::MAX / 2, u64::MAX - 1, u64::MAX];
    for _ in 0..1 + rng.below(3) {
        let bno = blocks[rng.below(blocks.len())];
        let mut data = vec![0u8; 4096];
        device.read(bno, &mut data).unwrap();
        for _ in 0..1 + rng.below(5) {
            // headers and tables sit at the front, tree footers at the end
            let at = match rng.below(4) {
                0 => 32 + rng.below(40),
                1 => 56 + rng.below(400),
                2 => 4096 - 1 - rng.below(200),
                _ => 32 + rng.below(4064),
            };
            match rng.below(3) {
                0 => data[at] ^= 1 << rng.below(8),
                1 => data[at] = rng.next() as u8,
                _ => {
                    let width = [2usize, 4, 8][rng.below(3)];
                    let at = (at & !(width - 1)).min(4096 - width);
                    let value = if rng.below(2) == 0 { VALUES[rng.below(VALUES.len())] } else { blocks[rng.below(blocks.len())] };
                    data[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
                }
            }
        }
        if rng.below(10) != 0 {
            set_cksum(&mut data);
        }
        device.own.insert(bno, data);
    }
}

/// Reads and then writes whatever opens.
fn exercise(device: Overlay, work: &Path, source: &Path, seed: u64) -> Reached {
    let journal = work.join(format!("{seed}.undo"));
    let Ok(mut fs) = Fs::open(device, &journal) else { return Reached::Refused };
    let _ = fs.check();
    let mut seen = HashSet::new();
    let mut folders = vec![ROOT_INO];
    let mut files = 0;
    while let Some(folder) = folders.pop() {
        if !seen.insert(folder) || seen.len() > 40 {
            continue;
        }
        let Ok(entries) = fs.listdir(folder) else { continue };
        for entry in entries.into_iter().take(200) {
            if entry.is_dir {
                folders.push(entry.ino);
            } else if files < 30 {
                files += 1;
                let _ = fs.inode(entry.ino);
                let _ = fs.read_file(entry.ino, &mut Capped(0));
            }
        }
    }
    let _ = fs.resolve_any("/folder1/a file with a longer name 3.bin");
    let Ok(dir) = fs.mkdir(ROOT_INO, "made after the damage", None) else { return Reached::Opened };
    for i in 0..30 {
        if fs.create_file(dir, &format!("new {i}"), source, None).is_err() {
            return Reached::Opened;
        }
    }
    let _ = fs.delete_path("/folder2");
    let _ = fs.rename_path("/folder3", "renamed");
    let written = fs.commit().is_ok();
    let _ = std::fs::remove_file(journal);
    if written {
        Reached::Written
    } else {
        Reached::Opened
    }
}

/// How far a case got: shows that the damage does not simply stop everything at the door.
#[derive(Clone, Copy)]
enum Reached {
    Refused,
    Opened,
    Written,
}

#[test]
fn damaged_metadata_is_refused_not_trusted() {
    let Some(image) = common::image("d_default.img") else { return };
    let work = std::env::temp_dir().join(format!("apfs-hostile-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let source = work.join("new-source");
    std::fs::write(&source, vec![3u8; 5000]).unwrap();
    let (shared, blocks) = prepare(&image, &work);
    assert!(matches!(exercise(Overlay::new(&image, shared.clone()), &work, &source, 0), Reached::Written), "the undamaged volume must be writable");
    assert!(blocks.len() > 20, "{} metadata blocks", blocks.len());

    let only: Option<u64> = std::env::var("HOSTILE_SEED").ok().and_then(|s| s.parse().ok());
    let cases: u64 = std::env::var("HOSTILE_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(1500);
    let trace = std::env::var_os("HOSTILE_TRACE").is_some();

    let places: Arc<Mutex<BTreeMap<String, (u64, usize)>>> = Arc::default();
    let record = places.clone();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let seed: u64 = std::thread::current().name().and_then(|n| n.parse().ok()).unwrap_or(0);
        let place = info.location().map_or_else(|| "unknown".to_string(), |l| format!("{}:{}", l.file(), l.line()));
        record.lock().unwrap().entry(place).or_insert((seed, 0)).1 += 1;
    }));

    let mut hung = Vec::new();
    let mut reached = [0u32; 3];
    for seed in only.map_or(1..=cases, |s| s..=s) {
        if trace {
            eprintln!("case {seed}");
        }
        let (done, finished) = mpsc::channel();
        let (image, shared, blocks, work, source): (PathBuf, _, _, _, _) = (image.clone(), shared.clone(), blocks.clone(), work.clone(), source.clone());
        std::thread::Builder::new()
            .name(seed.to_string())
            .stack_size(2 << 20)
            .spawn(move || {
                let rng = &mut Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
                let mut device = Overlay::new(&image, shared);
                damage(rng, &mut device, &blocks);
                let how_far = exercise(device, &work, &source, seed);
                let _ = done.send(how_far);
            })
            .unwrap();
        match finished.recv_timeout(Duration::from_secs(20)) {
            Ok(how_far) => reached[how_far as usize] += 1,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                hung.push(seed);
                if hung.len() >= 3 {
                    break;
                }
            }
            // it panicked; the hook has noted where
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
    }
    std::panic::set_hook(previous);
    let _ = std::fs::remove_dir_all(&work);
    eprintln!("{} metadata blocks; cases refused at opening {}, opened {}, written to the end {}", blocks.len(), reached[0], reached[1], reached[2]);
    let places = places.lock().unwrap();
    let report: Vec<String> = places.iter().map(|(place, (seed, count))| format!("{place}  ({count} cases, e.g. seed {seed})")).collect();
    assert!(report.is_empty() && hung.is_empty(), "panics at:\n{}\nhung: {hung:?}", report.join("\n"));
}
