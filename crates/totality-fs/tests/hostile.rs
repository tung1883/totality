//! Volumes come from anywhere. A fresh exFAT or FAT volume with some files on it is damaged at random
//! and then read and written. Every outcome but a panic, a hang or a runaway allocation is fine. The
//! input is seeded: `HOSTILE_SEED=n` runs one case. Everything happens in memory.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use totality_fs::{Fs, FsKind};

/// A disk of fixed size: nothing written to it can make it larger.
struct Disk(Cursor<Vec<u8>>);

impl Read for Disk {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Disk {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let end = self.0.position().checked_add(buf.len() as u64);
        if end.is_none_or(|end| end > self.0.get_ref().len() as u64) {
            return Err(std::io::Error::other("write past the end of the disk"));
        }
        self.0.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Seek for Disk {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(to)
    }
}

/// Keeps the bytes of a volume reachable after the driver has taken its stream.
struct Shared(Arc<Mutex<Disk>>);

impl Read for Shared {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().read(buf)
    }
}
impl Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Seek for Shared {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.0.lock().unwrap().seek(to)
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

/// A formatted volume with folders and files on it.
fn prepare(kind: FsKind, size: usize) -> Vec<u8> {
    let disk = Arc::new(Mutex::new(Disk(Cursor::new(vec![0u8; size]))));
    totality_fs::format(&mut Shared(disk.clone()), kind, size as u64, "TEST").unwrap();
    let mut fs = totality_fs::open(Box::new(Shared(disk.clone())), true).unwrap();
    fs.mkdir("docs").unwrap();
    fs.mkdir("docs/deeper").unwrap();
    for i in 0..40 {
        let data = vec![i as u8; 100 + i * 997 % 9000];
        fs.write_file(&format!("docs/a file with a long name {i}.bin"), &mut Cursor::new(data), 1_700_000_000).unwrap();
    }
    fs.write_file("docs/deeper/x", &mut Cursor::new(vec![1u8; 70_000]), 0).unwrap();
    fs.flush().unwrap();
    drop(fs);
    let bytes = disk.lock().unwrap().0.get_ref().clone();
    bytes
}

fn damage(rng: &mut Rng, bytes: &mut [u8], sectors: &[usize]) {
    const VALUES: [u64; 11] = [0, 1, 2, 3, 0xFF, 0xFFFF, 0x7FFF_FFFF, 0xFFFF_FFF7, 0xFFFF_FFFF, u64::MAX / 2, u64::MAX];
    for _ in 0..1 + rng.below(3) {
        // the boot sector says where everything is: aim at it often
        let sector = if rng.below(4) == 0 { 0 } else { sectors[rng.below(sectors.len())] };
        let block = &mut bytes[sector * 512..sector * 512 + 512];
        for _ in 0..1 + rng.below(5) {
            let at = if sector == 0 { 11 + rng.below(110) } else { rng.below(512) };
            match rng.below(3) {
                0 => block[at] ^= 1 << rng.below(8),
                1 => block[at] = rng.next() as u8,
                _ => {
                    let width = [1usize, 2, 4, 8][rng.below(4)];
                    let at = (at & !(width - 1)).min(512 - width);
                    let value = VALUES[rng.below(VALUES.len())];
                    block[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
                }
            }
        }
    }
}

fn exercise(fs: &mut dyn Fs) {
    let _ = fs.label();
    let _ = fs.serial();
    let _ = fs.free_total();
    let mut folders = vec![String::new()];
    let (mut seen, mut files) = (0, 0);
    while let Some(folder) = folders.pop() {
        seen += 1;
        if seen > 20 {
            break;
        }
        let Ok(entries) = fs.list(&folder) else { continue };
        for entry in entries.into_iter().take(100) {
            let path = if folder.is_empty() { entry.name.clone() } else { format!("{folder}/{}", entry.name) };
            if entry.is_dir {
                folders.push(path);
            } else if files < 20 {
                files += 1;
                let mut buf = vec![0u8; 8192];
                let _ = fs.stat(&path);
                let _ = fs.read(&path, 0, &mut buf);
                let _ = fs.read(&path, entry.size.saturating_sub(10), &mut buf);
                let _ = fs.read(&path, u64::MAX - 5, &mut buf);
            }
        }
    }
    let _ = fs.write_file("docs/new file.bin", &mut Cursor::new(vec![9u8; 20_000]), 1_700_000_000);
    let _ = fs.mkdir("made later");
    let _ = fs.rename("docs/new file.bin", "made later/moved.bin");
    let _ = fs.remove("made later/moved.bin");
    let _ = fs.remove("docs/a file with a long name 3.bin");
    let _ = fs.write_file("docs/a file with a long name 5.bin", &mut Cursor::new(vec![2u8; 30_000]), 0);
    let _ = fs.flush();
}

fn run(kind: FsKind, size: usize, name: &str) {
    let clean = Arc::new(prepare(kind, size));
    let sectors: Arc<Vec<usize>> = Arc::new(clean.chunks(512).enumerate().filter(|(_, s)| s.iter().any(|&b| b != 0)).map(|(i, _)| i).collect());
    let only: Option<u64> = std::env::var("HOSTILE_SEED").ok().and_then(|s| s.parse().ok());
    let cases: u64 = std::env::var("HOSTILE_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(1500);
    let trace = std::env::var_os("HOSTILE_TRACE").is_some();

    let places: Arc<Mutex<BTreeMap<String, (String, usize)>>> = Arc::default();
    let record = places.clone();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let place = info.location().map_or_else(|| "unknown".to_string(), |l| format!("{}:{}", l.file(), l.line()));
        record.lock().unwrap().entry(place).or_insert((thread.name().unwrap_or("?").to_string(), 0)).1 += 1;
    }));

    let mut hung = Vec::new();
    let mut died = Vec::new();
    let mut opened = 0u64;
    for seed in only.map_or(1..=cases, |s| s..=s) {
        if trace {
            eprintln!("{name} case {seed}");
        }
        let (done, finished) = mpsc::channel();
        let (clean, sectors) = (clean.clone(), sectors.clone());
        std::thread::Builder::new()
            .name(format!("{name} {seed}"))
            .stack_size(2 << 20)
            .spawn(move || {
                let rng = &mut Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
                let mut bytes = (*clean).clone();
                damage(rng, &mut bytes, &sectors);
                let mut ok = false;
                if let Ok(mut fs) = totality_fs::open(Box::new(Disk(Cursor::new(bytes))), true) {
                    ok = true;
                    exercise(fs.as_mut());
                }
                let _ = done.send(ok);
            })
            .unwrap();
        match finished.recv_timeout(Duration::from_secs(20)) {
            Ok(ok) => opened += u64::from(ok),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                hung.push(seed);
                if hung.len() >= 3 {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => died.push(seed),
        }
    }
    let _ = std::panic::take_hook();
    eprintln!("{name}: {opened} damaged volumes opened");
    let mut places = places.lock().unwrap();
    // `fatfs` panics on some impossible volumes; the driver catches that, and `died` shows if it did not
    places.retain(|place, _| !place.contains("fatfs-"));
    let report: Vec<String> = places.iter().map(|(place, (case, count))| format!("{place}  ({count} cases, e.g. {case})")).collect();
    assert!(report.is_empty() && hung.is_empty() && died.is_empty(), "panics at:\n{}\nhung: {hung:?}\ndied: {died:?}", report.join("\n"));
}

/// A folder entry that names cluster 1, which does not exist.
#[test]
fn a_cluster_that_cannot_be_is_an_error() {
    let mut bytes = prepare(FsKind::Fat, 4 << 20);
    let at = bytes.chunks(32).position(|e| e.starts_with(b"DOCS       ")).expect("the folder's entry") * 32;
    bytes[at + 20..at + 22].fill(0);
    bytes[at + 26..at + 28].copy_from_slice(&1u16.to_le_bytes());
    let mut fs = totality_fs::open(Box::new(Disk(Cursor::new(bytes))), true).unwrap();
    for _ in 0..2 {
        assert!(fs.list("docs").map_or(true, |entries| entries.len() < 41));
        let _ = fs.read("docs/deeper/x", 0, &mut [0; 100]);
        let _ = fs.write_file("docs/new", &mut Cursor::new(vec![1u8; 9000]), 0);
    }
}

// one test: the panic hook belongs to the whole process
#[test]
fn damaged_volumes_are_refused_not_trusted() {
    run(FsKind::ExFat, 16 << 20, "exfat");
    run(FsKind::Fat, 4 << 20, "fat");
}
