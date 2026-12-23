//! Damage the lab disks could not carry out on their own, done here by wrapping the source: blocks that read as zeros
//! (what TRIM leaves), sectors that cannot be read, file records whose check values are broken, a disk without a partition
//! table, and a disk where deleted files were partly written over. Set `LAB_DIR` to the folder with the lab disks.
//!
//! The rule everywhere: whatever comes out wrong must not look fine, and the scan must carry on around the damage.
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use totality_recover::source::{find_volumes, gpt_partitions, FileSource, Slice, Source};
use totality_recover::verify::Verdict;
use totality_recover::volume::Volume;
use totality_recover::{Data, Rating};

#[derive(Clone, Copy)]
enum Kind {
    /// reads as zeros
    Zero,
    /// the read fails
    Fail,
    /// these bytes read as this value
    Set(u8),
    /// the first bytes of the range read as these
    Put([u8; 4]),
}

struct Fault<S: Source> {
    inner: S,
    faults: Vec<(u64, u64, Kind)>,
}

impl<S: Source> Source for Fault<S> {
    fn len(&self) -> u64 {
        self.inner.len()
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let end = off + buf.len() as u64;
        for &(s, l, k) in &self.faults {
            if matches!(k, Kind::Fail) && s < end && s + l > off {
                return Err(io::Error::other("injected read error"));
            }
        }
        self.inner.read_at(off, buf)?;
        for &(s, l, k) in &self.faults {
            if s < end && s + l > off {
                let (a, b) = (s.max(off), (s + l).min(end));
                let v = match k {
                    Kind::Zero => 0,
                    Kind::Set(v) => v,
                    Kind::Put(bytes) => {
                        for (i, b) in bytes.iter().enumerate() {
                            let at = s + i as u64;
                            if at >= off && at < end {
                                buf[(at - off) as usize] = *b;
                            }
                        }
                        continue;
                    }
                    Kind::Fail => continue,
                };
                buf[(a - off) as usize..(b - off) as usize].fill(v);
            }
        }
        Ok(())
    }
}

fn lab(name: &str) -> Option<(PathBuf, PathBuf)> {
    let dir = PathBuf::from(std::env::var_os("LAB_DIR")?);
    let vhd = dir.join(format!("{name}.vhd"));
    let deleted = dir.join(format!("{name}.deleted.tsv"));
    (vhd.exists() && deleted.exists()).then_some((vhd, deleted))
}

fn expected(path: &PathBuf) -> HashMap<String, (u64, String)> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.split('\t').collect();
            (p.len() >= 4 && p[0] == "F").then(|| (p[1].to_string(), (p[2].parse().unwrap(), p[3].to_string())))
        })
        .collect()
}

/// (offset, length) of the first partition that opens
fn partition(vhd: &PathBuf) -> (u64, u64) {
    let mut probe = FileSource::open(vhd).unwrap();
    gpt_partitions(&mut probe).iter().map(|p| (p.offset, p.len)).find(|&(o, l)| Volume::open(|| FileSource::open(vhd).map(|s| Slice::new(s, o, l))).is_ok()).expect("a partition with a file system")
}

type Faulty = Volume<Fault<Slice<FileSource>>>;

fn open_with(vhd: &PathBuf, faults: Vec<(u64, u64, Kind)>) -> Faulty {
    let (o, l) = partition(vhd);
    Volume::open(|| FileSource::open(vhd).map(|s| Fault { inner: Slice::new(s, o, l), faults: faults.clone() })).unwrap()
}

/// the partition-relative byte position of the NTFS file table
fn mft_start(vhd: &PathBuf) -> u64 {
    let (o, l) = partition(vhd);
    let mut s = Slice::new(FileSource::open(vhd).unwrap(), o, l);
    let mut boot = [0u8; 512];
    s.read_at(0, &mut boot).unwrap();
    u64::from_le_bytes(boot[0x30..0x38].try_into().unwrap()) * (u16::from_le_bytes([boot[0x0B], boot[0x0C]]) as u64) * boot[0x0D] as u64
}

fn hash_of(path: &std::path::Path) -> String {
    format!("{:x}", Sha256::digest(std::fs::read(path).unwrap()))
}

/// Zero some blocks inside the data of deleted files, as TRIM would. Whatever comes out wrong must say so.
#[test]
fn zeroed_blocks_are_flagged() {
    for name in ["ntfs-delete", "ntfs-real"] {
        let Some((vhd, deleted)) = lab(name) else { continue };
        let want = expected(&deleted);
        let first = open_with(&vhd, vec![]).scan_sync();
        // one 4 KB block in the middle of every third deleted file
        let mut faults = Vec::new();
        let mut hit = Vec::new();
        for (i, f) in first.iter().filter(|f| f.deleted && !f.is_dir && f.size > 8192).enumerate() {
            if i % 3 != 0 {
                continue;
            }
            if let Data::Runs(runs) = &f.data {
                if let Some(r) = runs.iter().find(|r| r.lcn.is_some() && r.len >= 2) {
                    faults.push((r.lcn.unwrap() * 4096 + 4096, 4096, Kind::Zero));
                    hit.push(f.path.clone());
                }
            }
        }
        assert!(!hit.is_empty(), "{name}: nothing to damage");
        let mut vol = open_with(&vhd, faults);
        let scan = vol.scan(false, &mut |_, _| true).unwrap();
        let out = std::env::temp_dir().join(format!("totality-damage-zero-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let (mut wrong_and_flagged, mut quiet) = (0, Vec::new());
        for f in scan.items.iter().filter(|f| f.deleted && !f.is_dir) {
            let Some((_, h)) = want.get(&f.path) else { continue };
            let dest = out.join(&f.path);
            let r = vol.recover(f, &dest).unwrap();
            if &hash_of(&dest) != h {
                if matches!(r.verdict, Verdict::Damaged(_) | Verdict::Suspect(_)) {
                    wrong_and_flagged += 1;
                } else {
                    quiet.push(f.path.clone());
                }
            }
        }
        let _ = std::fs::remove_dir_all(&out);
        eprintln!("{name}: {} files damaged, {wrong_and_flagged} came out wrong and flagged, {} wrong and quiet", hit.len(), quiet.len());
        assert!(quiet.is_empty(), "{name}: wrong files that nothing flagged: {quiet:?}");
        assert!(wrong_and_flagged >= hit.len(), "{name}: not every damaged file was noticed");
    }
}

trait ScanSync {
    fn scan_sync(self) -> Vec<totality_recover::Found>;
}
impl<S: Source> ScanSync for Volume<S> {
    fn scan_sync(mut self) -> Vec<totality_recover::Found> {
        self.scan(false, &mut |_, _| true).unwrap().items
    }
}

/// Sectors of the file table that cannot be read: the rest of the table is still listed, and the loss is counted.
#[test]
fn unreadable_file_table_sectors_do_not_stop_the_scan() {
    let Some((vhd, deleted)) = lab("ntfs-delete") else { return };
    let want = expected(&deleted);
    let all = open_with(&vhd, vec![]).scan_sync();
    let mft = mft_start(&vhd);
    let victims: Vec<&totality_recover::Found> = all.iter().filter(|f| f.deleted && !f.is_dir && want.contains_key(&f.path)).take(3).collect();
    let faults = victims.iter().map(|f| (mft + f.id * 1024, 1024, Kind::Fail)).collect();
    let mut vol = open_with(&vhd, faults);
    let scan = vol.scan(false, &mut |_, _| true).unwrap();
    let still: Vec<&str> = scan.items.iter().filter(|f| f.deleted && !f.is_dir && want.contains_key(&f.path)).map(|f| f.path.as_str()).collect();
    eprintln!("lost {} records, {} of {} files still listed, {} records counted damaged", victims.len(), still.len(), want.len(), scan.damaged_records);
    assert_eq!(still.len(), want.len() - victims.len());
    assert!(scan.damaged_records >= victims.len() as u64);
    for v in &victims {
        assert!(!still.contains(&v.path.as_str()));
    }
}

/// Records whose check values are broken are read anyway, and never rated better than "likely".
#[test]
fn records_with_broken_check_values_are_read_anyway() {
    let Some((vhd, deleted)) = lab("ntfs-delete") else { return };
    let want = expected(&deleted);
    let all = open_with(&vhd, vec![]).scan_sync();
    let mft = mft_start(&vhd);
    let victims: Vec<String> = all.iter().filter(|f| f.deleted && !f.is_dir && want.contains_key(&f.path)).take(4).map(|f| f.path.clone()).collect();
    let ids: Vec<u64> = all.iter().filter(|f| victims.contains(&f.path)).map(|f| f.id).collect();
    // the last two bytes of the first sector of the record: the check value
    let faults = ids.iter().map(|id| (mft + id * 1024 + 510, 2, Kind::Set(0xAA))).collect();
    let mut vol = open_with(&vhd, faults);
    let scan = vol.scan(false, &mut |_, _| true).unwrap();
    let out = std::env::temp_dir().join(format!("totality-damage-records-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let mut right = 0;
    for f in scan.items.iter().filter(|f| f.deleted && !f.is_dir) {
        let Some((_, h)) = want.get(&f.path) else { continue };
        vol.recover(f, &out.join(&f.path)).unwrap();
        if &hash_of(&out.join(&f.path)) == h {
            right += 1;
        }
        if victims.contains(&f.path) {
            assert!(f.rating != Rating::Intact, "{} was read from a damaged record but rated intact", f.path);
            assert!(f.note.contains("check values"), "{}: {}", f.path, f.note);
        }
    }
    let _ = std::fs::remove_dir_all(&out);
    assert_eq!(right, want.len(), "every file should still come out right");
}

/// Read errors inside a file's data: the copy finishes, counts what it could not read and says the file is damaged.
#[test]
fn unreadable_data_is_counted() {
    let Some((vhd, deleted)) = lab("ntfs-delete") else { return };
    let want = expected(&deleted);
    let all = open_with(&vhd, vec![]).scan_sync();
    let victim = all.iter().find(|f| f.deleted && f.size > 20_000 && want.contains_key(&f.path) && matches!(f.data, Data::Runs(_))).unwrap();
    let Data::Runs(runs) = &victim.data else { unreachable!() };
    let at = runs[0].lcn.unwrap() * 4096 + 4096;
    let mut vol = open_with(&vhd, vec![(at, 512, Kind::Fail)]);
    let scan = vol.scan(false, &mut |_, _| true).unwrap();
    let f = scan.items.iter().find(|f| f.path == victim.path).unwrap();
    let out = std::env::temp_dir().join(format!("totality-damage-bad-{}", std::process::id()));
    let r = vol.recover(f, &out.join("f.bin")).unwrap();
    let _ = std::fs::remove_dir_all(&out);
    assert!(r.missing > 0, "the unreadable part was not counted");
    assert!(matches!(r.verdict, Verdict::Damaged(_)));
}

/// No partition table at all: the volume is found by its own boot sector.
#[test]
fn a_wiped_partition_table_is_searched() {
    let Some((vhd, deleted)) = lab("ntfs-delete") else { return };
    let want = expected(&deleted);
    let (offset, len) = partition(&vhd);
    let size = totality_recover::source::Source::len(&FileSource::open(&vhd).unwrap());
    // both GPT copies and the protective MBR
    let wipe = vec![(0u64, offset.min(1 << 20), Kind::Zero), (size - 64 * 1024, 64 * 1024, Kind::Zero)];
    let mk = || FileSource::open(&vhd).map(|s| Fault { inner: s, faults: wipe.clone() });
    let mut disk = mk().unwrap();
    assert!(gpt_partitions(&mut disk).is_empty(), "the table is not gone");
    let found = find_volumes(&mut disk, false);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].offset, offset);
    assert!(found[0].len.abs_diff(len) <= 1 << 20, "{} vs {len}", found[0].len);
    let mut vol = Volume::open(|| mk().map(|s| Slice::new(s, found[0].offset, found[0].len))).unwrap();
    let scan = vol.scan(false, &mut |_, _| true).unwrap();
    let n = scan.items.iter().filter(|f| f.deleted && !f.is_dir && want.contains_key(&f.path)).count();
    assert_eq!(n, want.len());
}

/// Deleted files whose space was written over (and, on a virtual disk, erased by TRIM): whatever comes out wrong must not
/// look fine, by its rating or by what is inside it.
#[test]
fn overwritten_after_delete() {
    for name in ["ntfs-overwritten", "exfat-overwritten", "fat32-overwritten"] {
        let Some((vhd, deleted)) = lab(name) else { continue };
        let want = expected(&deleted);
        let mut vol = open_with(&vhd, vec![]);
        let scan = vol.scan(false, &mut |_, _| true).unwrap();
        let out = std::env::temp_dir().join(format!("totality-damage-over-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let (mut right, mut wrong, mut says_overwritten) = (0, 0, 0);
        for f in scan.items.iter().filter(|f| f.deleted && !f.is_dir) {
            let Some((_, h)) = want.get(&f.path) else { continue };
            let dest = out.join(&f.path);
            let r = vol.recover(f, &dest).unwrap();
            let good = &hash_of(&dest) == h;
            if good {
                right += 1;
            } else {
                wrong += 1;
                eprintln!("  wrong: {} rated {} ({}) verdict {}", f.path, f.rating.word(), f.note, r.verdict.word());
                assert!(f.rating != Rating::Intact || matches!(r.verdict, Verdict::Damaged(_) | Verdict::Suspect(_)), "{name}: {} came out wrong and looked fine", f.path);
                assert!(r.verdict != Verdict::Good, "{name}: {} verified as whole but differs", f.path);
            }
            if matches!(f.rating, Rating::Partly | Rating::Overwritten) {
                says_overwritten += 1;
            }
        }
        let _ = std::fs::remove_dir_all(&out);
        eprintln!("{name}: {right} right, {wrong} wrong, {says_overwritten} rated partly/overwritten, of {}", want.len());
        // Windows also tells a virtual disk to forget freed clusters (TRIM), so some of what the bitmap calls free reads as
        // zeros. The rating cannot know that; what is inside the copy can, and the checks above insist it says so.
        assert!(right + wrong > 0, "{name}: nothing was found at all");
    }
}

/// Records chkdsk marked "BAAD" are used like the others (their check values are usually broken too), never rated intact.
#[test]
fn records_marked_baad_are_read() {
    let Some((vhd, deleted)) = lab("ntfs-delete") else { return };
    let want = expected(&deleted);
    let all = open_with(&vhd, vec![]).scan_sync();
    let mft = mft_start(&vhd);
    let victims: Vec<&totality_recover::Found> = all.iter().filter(|f| f.deleted && !f.is_dir && want.contains_key(&f.path)).take(3).collect();
    let faults = victims.iter().map(|f| (mft + f.id * 1024, 4, Kind::Put(*b"BAAD"))).collect();
    let mut vol = open_with(&vhd, faults);
    let scan = vol.scan(false, &mut |_, _| true).unwrap();
    let out = std::env::temp_dir().join(format!("totality-damage-baad-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let mut right = 0;
    for f in scan.items.iter().filter(|f| f.deleted && !f.is_dir) {
        let Some((_, h)) = want.get(&f.path) else { continue };
        vol.recover(f, &out.join(&f.path)).unwrap();
        right += (&hash_of(&out.join(&f.path)) == h) as usize;
        if victims.iter().any(|v| v.path == f.path) {
            assert!(f.rating != Rating::Intact, "{} came from a BAAD record but is rated intact", f.path);
        }
    }
    let _ = std::fs::remove_dir_all(&out);
    assert_eq!(right, want.len());
}

/// With the first sector of the volume gone (zeros), the copy of the boot sector the file system keeps must give the same
/// result as the undamaged volume.
#[test]
fn a_lost_boot_sector_costs_nothing() {
    for name in ["ntfs-delete", "ntfs-real", "fat32-delete", "fat32-real", "exfat-delete", "exfat-real"] {
        let Some((vhd, _)) = lab(name) else { continue };
        let whole = open_with(&vhd, vec![]).scan_sync();
        let (o, _) = partition(&vhd);
        let hurt = open_with(&vhd, vec![(o, 512, Kind::Zero)]);
        let got = hurt.scan_sync();
        assert!(!whole.is_empty());
        let key = |v: &[totality_recover::Found]| {
            let mut k: Vec<(String, u64, bool)> = v.iter().map(|f| (f.path.clone(), f.size, f.deleted)).collect();
            k.sort();
            k
        };
        assert_eq!(key(&got), key(&whole), "{name}: the copy of the boot sector must give the same files");
    }
}

/// FAT keeps two copies of its table. With a stretch of the first one gone (zeros), the scan must still give the files of the undamaged volume.
#[test]
fn a_damaged_first_fat_costs_nothing() {
    let mut forced_differs = false;
    let mut seen = false;
    for name in ["fat32-delete", "fat32-real", "fat32-frag"] {
        let Some((vhd, _)) = lab(name) else { continue };
        let whole = open_with(&vhd, vec![]).scan_sync();
        let (o, _) = partition(&vhd);
        let mut probe = FileSource::open(&vhd).unwrap();
        let mut boot = [0u8; 512];
        probe.read_at(o, &mut boot).unwrap();
        let (reserved, fat_sectors) = (u16::from_le_bytes([boot[0x0E], boot[0x0F]]) as u64, u32::from_le_bytes(boot[0x24..0x28].try_into().unwrap()) as u64);
        assert!(boot[0x10] >= 2, "{name}: a lab FAT32 volume has two tables");
        // the middle half of the first table
        let (from, len) = (o + (reserved * 512) + fat_sectors * 512 / 4, fat_sectors * 512 / 2);
        let hurt = open_with(&vhd, vec![(from, len, Kind::Zero)]);
        let got = hurt.scan_sync();
        let key = |v: &[totality_recover::Found]| {
            let mut k: Vec<(String, u64, bool, String)> = v.iter().map(|f| (f.path.clone(), f.size, f.deleted, format!("{:?}", f.rating))).collect();
            k.sort();
            k
        };
        assert_eq!(key(&got), key(&whole), "{name}: the second table must make up for the first");
        // the damage must matter: following the damaged copy changes something on at least one of the disks
        let mut forced = open_with(&vhd, vec![(from, len, Kind::Zero)]);
        forced.set_fat_table(totality_recover::fat::FatTable::First).unwrap();
        forced_differs |= key(&forced.scan_sync()) != key(&whole);
        seen = true;
    }
    assert!(!seen || forced_differs, "the damage was too small to matter: this test would pass without the feature");
}
