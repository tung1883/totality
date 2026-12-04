//! A small NTFS volume made in memory, used to check that the driver works on it, and that no damage to
//! it can make the driver panic, hang or ask for absurd amounts of memory. The input is seeded:
//! `HOSTILE_SEED=n` runs one case. Windows' own driver is the judge of real volumes (`tests/ntfs_vhd.rs`);
//! this volume holds only what this driver reads.

use super::*;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

const CS: usize = 4096;
const REC: usize = 1024;
const CLUSTERS: usize = 2048;
const MFT_LCN: u64 = 4;
const MFT_CLUSTERS: u64 = 16;
const MFT_BITMAP_LCN: u64 = 20;
const BITMAP_LCN: u64 = 21;
const UPCASE_LCN: u64 = 22;
const UPCASE_CLUSTERS: u64 = 32;
const FIRST_FREE: u64 = UPCASE_LCN + UPCASE_CLUSTERS;

struct Disk(Cursor<Vec<u8>>);

impl Read for Disk {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}
impl Write for Disk {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.0.position().checked_add(buf.len() as u64).is_none_or(|end| end > self.0.get_ref().len() as u64) {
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

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn record(no: u64, dir: bool, attrs: Vec<Vec<u8>>) -> Vec<u8> {
    let count = REC / 512 + 1;
    let first = al8(0x30 + 2 * count);
    let mut head = vec![0u8; first];
    head[0..4].copy_from_slice(b"FILE");
    w16(&mut head, 4, 0x30);
    w16(&mut head, 6, count as u16);
    w16(&mut head, 0x10, 1);
    w16(&mut head, 0x12, 1);
    w16(&mut head, 0x14, first as u16);
    w16(&mut head, 0x16, 1 | if dir { 2 } else { 0 });
    w32(&mut head, 0x1C, REC as u32);
    w16(&mut head, 0x28, attrs.len() as u16 + 1);
    w32(&mut head, 0x2C, no as u32);
    Rec { head, attrs }.to_bytes(REC).unwrap()
}

fn nonresident(ty: u32, lcn: u64, clusters: u64, size: u64) -> Vec<u8> {
    let bytes = clusters * CS as u64;
    build_nr(ty, &[], 1, 0, &[Run { vcn: 0, lcn, len: clusters }], bytes, size, size)
}

fn volume() -> Vec<u8> {
    let mut d = vec![0u8; CLUSTERS * CS];
    d[3..11].copy_from_slice(b"NTFS    ");
    w16(&mut d, 11, 512);
    d[13] = (CS / 512) as u8;
    w64(&mut d, 40, (CLUSTERS * CS / 512) as u64);
    w64(&mut d, 48, MFT_LCN);
    w64(&mut d, 72, 0x1234_5678);
    d[64] = (-10i8) as u8; // records of 2^10 bytes
    d[68] = 1; // folder blocks of one cluster
    d[510] = 0x55;
    d[511] = 0xAA;
    let records = MFT_CLUSTERS as usize * CS / REC;
    let put = |d: &mut Vec<u8>, no: u64, bytes: Vec<u8>| {
        let at = MFT_LCN as usize * CS + no as usize * REC;
        d[at..at + REC].copy_from_slice(&bytes);
    };
    let mft = vec![nonresident(DATA, MFT_LCN, MFT_CLUSTERS, (records * REC) as u64), nonresident(BITMAP, MFT_BITMAP_LCN, 1, 8)];
    put(&mut d, 0, record(0, false, mft));
    let mut info = [0u8; 12];
    info[8] = 3;
    info[9] = 1;
    put(&mut d, 3, record(3, false, vec![build_res(VOLNAME, &[], 1, 0, &[b'T', 0]), build_res(VOLINFO, &[], 2, 0, &info)]));
    let t = [nt_now(); 4];
    let mut index = vec![0u8; 48];
    w32(&mut index, 0, FNAME);
    w32(&mut index, 4, 1);
    w32(&mut index, 8, CS as u32);
    index[12] = 1;
    w32(&mut index, 16, 16);
    w32(&mut index, 20, 32);
    w32(&mut index, 24, 32);
    put_entry(&mut index, 32, 0, &[], None, true);
    let root = vec![
        build_res(SI, &[], 1, 0, &si_value(t, 0, 0x100)),
        build_res(FNAME, &[], 2, 0, &fn_value(5 | 1 << 48, &wide("."), 3, 0x1000_0000, t, 0, 0)),
        build_res(ROOT, &i30(), 3, 0, &index),
    ];
    put(&mut d, ROOT_DIR, record(ROOT_DIR, true, root));
    put(&mut d, 6, record(6, false, vec![nonresident(DATA, BITMAP_LCN, 1, (CLUSTERS / 8) as u64)]));
    put(&mut d, 10, record(10, false, vec![nonresident(DATA, UPCASE_LCN, UPCASE_CLUSTERS, UPCASE_CLUSTERS * CS as u64)]));
    // records in use: those below the first for users
    d[MFT_BITMAP_LCN as usize * CS..][..3].copy_from_slice(&[0xFF; 3]);
    for lcn in 0..FIRST_FREE as usize {
        d[BITMAP_LCN as usize * CS + lcn / 8] |= 1 << (lcn % 8);
    }
    for c in 0..0x1_0000u32 {
        let upper = if (0x61..=0x7A).contains(&c) { c - 32 } else { c };
        w16(&mut d, UPCASE_LCN as usize * CS + c as usize * 2, upper as u16);
    }
    d
}

fn open(bytes: Vec<u8>) -> Result<NtfsFs> {
    NtfsFs::open(Box::new(Disk(Cursor::new(bytes))), true)
}

/// The volume with folders and files on it: a folder large enough for an index tree, small and large files.
fn filled() -> Vec<u8> {
    struct Keep(Arc<Mutex<Disk>>);
    impl Read for Keep {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().read(b)
        }
    }
    impl Write for Keep {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Seek for Keep {
        fn seek(&mut self, p: SeekFrom) -> std::io::Result<u64> {
            self.0.lock().unwrap().seek(p)
        }
    }
    let disk = Arc::new(Mutex::new(Disk(Cursor::new(volume()))));
    let mut fs = NtfsFs::open(Box::new(Keep(disk.clone())), true).unwrap();
    fs.mkdir("docs").unwrap();
    fs.mkdir("docs/deeper").unwrap();
    for i in 0..60 {
        let data = vec![i as u8; 50 + i * 311 % 7000];
        fs.write_file(&format!("docs/a file with a long name {i}.bin"), &mut Cursor::new(data), 1_700_000_000).unwrap();
    }
    fs.write_file("docs/deeper/x", &mut Cursor::new(vec![1u8; 70_000]), 0).unwrap();
    fs.flush().unwrap();
    drop(fs);
    let bytes = disk.lock().unwrap().0.get_ref().clone();
    bytes
}

#[test]
fn the_volume_made_here_is_read_and_written() {
    let mut fs = open(filled()).unwrap();
    assert_eq!(fs.label(), "T");
    assert_eq!(fs.list("docs").unwrap().len(), 61);
    let mut buf = vec![0u8; 80_000];
    assert_eq!(fs.read("docs/deeper/x", 0, &mut buf).unwrap(), 70_000);
    assert!(buf[..70_000].iter().all(|&b| b == 1));
    fs.rename("docs/deeper/x", "docs/y").unwrap();
    fs.remove("docs/y").unwrap();
    fs.remove("docs/deeper").unwrap();
    assert_eq!(fs.list("docs").unwrap().len(), 60);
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

fn damage(rng: &mut Rng, bytes: &mut [u8], sectors: &[usize]) {
    const VALUES: [u64; 11] = [0, 1, 2, 3, 0xFF, 0xFFFF, 0x7FFF_FFFF, 0xFFFF_FFFF, 0x7FFF_FFFF_FFFF_FFFF, u64::MAX / 2, u64::MAX];
    for _ in 0..1 + rng.below(3) {
        let sector = if rng.below(10) == 0 { 0 } else { sectors[rng.below(sectors.len())] };
        for _ in 0..1 + rng.below(4) {
            // not the last two bytes: they are checked before anything is read
            let at = if sector == 0 { 11 + rng.below(70) } else { rng.below(508) };
            let block = &mut bytes[sector * 512..sector * 512 + 512];
            match rng.below(3) {
                0 => block[at] ^= 1 << rng.below(8),
                1 => block[at] = rng.next() as u8,
                _ => {
                    let width = [1usize, 2, 4, 8][rng.below(4)];
                    let at = (at & !(width - 1)).min(504);
                    let value = VALUES[rng.below(VALUES.len())];
                    block[at..at + width].copy_from_slice(&value.to_le_bytes()[..width]);
                }
            }
        }
    }
}

fn exercise(fs: &mut NtfsFs) {
    let _ = fs.label();
    let _ = fs.free_total();
    let mut folders = vec![String::new()];
    let (mut seen, mut files) = (0, 0);
    while let Some(folder) = folders.pop() {
        seen += 1;
        if seen > 12 {
            break;
        }
        let Ok(entries) = fs.list(&folder) else { continue };
        for entry in entries.into_iter().take(80) {
            let path = if folder.is_empty() { entry.name.clone() } else { format!("{folder}/{}", entry.name) };
            if entry.is_dir {
                folders.push(path);
            } else if files < 12 {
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
    for i in 0..40 {
        if fs.write_file(&format!("docs/more {i}"), &mut Cursor::new(vec![3u8; 100]), 0).is_err() {
            break;
        }
    }
    let _ = fs.flush();
}

#[test]
fn damaged_volumes_are_refused_not_trusted() {
    let clean = Arc::new(filled());
    // the boot sector, the records, the folder blocks and the bitmaps; not the up-case table, not file data
    let metadata = |i: usize, s: &[u8]| {
        let lcn = (i * 512 / CS) as u64;
        i == 0 || (MFT_LCN..UPCASE_LCN).contains(&lcn) && s.iter().any(|&b| b != 0) || s.starts_with(b"INDX") || (i % 8 != 0 && s.windows(2).any(|w| w == [b'a', 0]))
    };
    let sectors: Arc<Vec<usize>> = Arc::new(clean.chunks(512).enumerate().filter(|(i, s)| metadata(*i, s)).map(|(i, _)| i).collect());
    let only: Option<u64> = std::env::var("HOSTILE_SEED").ok().and_then(|s| s.parse().ok());
    let cases: u64 = std::env::var("HOSTILE_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(1500);
    let trace = std::env::var_os("HOSTILE_TRACE").is_some();

    let places: Arc<Mutex<BTreeMap<String, (String, usize)>>> = Arc::default();
    let record = places.clone();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let place = info.location().map_or_else(|| "unknown".to_string(), |l| format!("{}:{}", l.file(), l.line()));
        record.lock().unwrap().entry(place).or_insert((std::thread::current().name().unwrap_or("?").to_string(), 0)).1 += 1;
    }));
    let mut hung = Vec::new();
    let mut opened = 0u64;
    for seed in only.map_or(1..=cases, |s| s..=s) {
        if trace {
            eprintln!("ntfs case {seed}");
        }
        let (done, finished) = mpsc::channel();
        let (clean, sectors) = (clean.clone(), sectors.clone());
        std::thread::Builder::new()
            .name(format!("ntfs {seed}"))
            .stack_size(2 << 20)
            .spawn(move || {
                let rng = &mut Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
                let mut bytes = (*clean).clone();
                damage(rng, &mut bytes, &sectors);
                let mut ok = false;
                if let Ok(mut fs) = open(bytes) {
                    ok = true;
                    exercise(&mut fs);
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
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
        }
    }
    std::panic::set_hook(previous);
    eprintln!("ntfs: {} metadata sectors, {opened} damaged volumes opened", sectors.len());
    let places = places.lock().unwrap();
    let report: Vec<String> = places.iter().map(|(place, (case, count))| format!("{place}  ({count} cases, e.g. {case})")).collect();
    assert!(report.is_empty() && hung.is_empty(), "panics at:\n{}\nhung: {hung:?}", report.join("\n"));
}
