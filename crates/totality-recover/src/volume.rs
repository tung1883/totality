//! One door for every file system: tries each driver on a source and hands back whichever one recognises it.
use crate::exfat::ExFat;
use crate::ext::Ext;
use crate::btrfs::Btrfs;
use crate::hfs::Hfs;
use crate::fat::Fat;
use crate::ntfs::Ntfs;
use crate::udf::Udf;
use crate::apfs::Apfs;
use crate::carve::CarveMap;
use crate::source::{find_volumes, gpt_partitions, FileSource, Partition, Slice, Source};
use crate::verify::{verify_file, zero_blocks, Verdict};
use crate::{copy_span, create_new, Data, Found, Report, Scan};
use std::io;
use std::path::Path;

pub enum Volume<S: Source> {
    Ntfs(Ntfs<S>),
    Fat(Fat<S>),
    ExFat(ExFat<S>),
    Apfs(Apfs<S>),
    Ext(Ext<S>),
    Hfs(Hfs<S>),
    Btrfs(Btrfs<S>),
    Udf(Udf<S>),
}

impl<S: Source> Volume<S> {
    /// `make` gives a fresh source each time, because a driver that does not recognise the volume has used up its own.
    pub fn open(make: impl Fn() -> io::Result<S>) -> io::Result<Volume<S>> {
        let mut last = match Ntfs::open(make()?) {
            Ok(v) => return Ok(Volume::Ntfs(v)),
            Err(e) if e.kind() != io::ErrorKind::InvalidData => return Err(e),
            Err(e) => e,
        };
        match ExFat::open(make()?) {
            Ok(v) => return Ok(Volume::ExFat(v)),
            Err(e) if e.kind() != io::ErrorKind::InvalidData => return Err(e),
            Err(e) => {
                if !e.to_string().starts_with("not an exFAT") {
                    return Err(e);
                }
            }
        }
        match Apfs::open(make()?) {
            Ok(v) => return Ok(Volume::Apfs(v)),
            Err(e) if e.kind() != io::ErrorKind::InvalidData => return Err(e),
            Err(_) => {}
        }
        match Ext::open(make()?) {
            Ok(v) => return Ok(Volume::Ext(v)),
            Err(e) if e.kind() != io::ErrorKind::InvalidData => return Err(e),
            Err(_) => {}
        }
        match Hfs::open(make()?) {
            Ok(v) => return Ok(Volume::Hfs(v)),
            Err(e) if e.kind() != io::ErrorKind::InvalidData => return Err(e),
            Err(_) => {}
        }
        match Btrfs::open(make()?) {
            Ok(v) => return Ok(Volume::Btrfs(v)),
            Err(e) if e.kind() != io::ErrorKind::InvalidData => return Err(e),
            Err(_) => {}
        }
        match Udf::open(make()?) {
            Ok(v) => return Ok(Volume::Udf(v)),
            Err(e) if e.kind() != io::ErrorKind::InvalidData => return Err(e),
            Err(_) => {}
        }
        match Fat::open(make()?) {
            Ok(v) => return Ok(Volume::Fat(v)),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => return Err(e),
            Err(e) => {
                if last.to_string().starts_with("not an NTFS") {
                    last = e;
                }
            }
        }
        Err(last)
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Volume::Ntfs(_) => "NTFS",
            Volume::Fat(f) => f.kind(),
            Volume::ExFat(_) => "exFAT",
            Volume::Apfs(_) => "APFS",
            Volume::Ext(v) => v.kind(),
            Volume::Hfs(_) => "HFS+",
            Volume::Btrfs(_) => "btrfs",
            Volume::Udf(_) => "UDF",
        }
    }

    /// `deep` also searches the whole volume for records the file system no longer lists (NTFS and FAT: file records and folders nothing lists any more; ext: the journal's older inode copies; HFS+: leftover catalog records; btrfs: older copies of the file tree; UDF: file entries no folder lists).
    pub fn scan(&mut self, deep: bool, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        match self {
            Volume::Ntfs(v) if deep => v.scan_deep(progress),
            Volume::Ntfs(v) => v.scan(),
            Volume::Fat(v) if deep => v.scan_deep(progress),
            Volume::Fat(v) => v.scan(),
            Volume::ExFat(v) => v.scan(),
            Volume::Apfs(v) => v.scan(progress),
            Volume::Ext(v) if deep => v.scan_deep(progress),
            Volume::Ext(v) => v.scan(),
            Volume::Hfs(v) if deep => v.scan_deep(progress),
            Volume::Hfs(v) => v.scan(),
            Volume::Btrfs(v) if deep => v.scan_deep(progress),
            Volume::Btrfs(v) => v.scan(),
            Volume::Udf(v) if deep => v.scan_deep(progress),
            Volume::Udf(v) => v.scan(),
        }
    }

    /// Which clusters are in use (see `view::usage_map`). For APFS the volume has to be scanned first.
    pub fn usage(&mut self) -> io::Result<CarveMap> {
        match self {
            Volume::Ntfs(v) => v.carve_map(),
            Volume::Fat(v) => v.carve_map(),
            Volume::ExFat(v) => v.carve_map(),
            Volume::Apfs(v) => v.carve_map(),
            Volume::Ext(v) => v.carve_map(),
            Volume::Hfs(v) => v.carve_map(),
            Volume::Btrfs(v) => v.carve_map(),
            Volume::Udf(v) => v.carve_map(),
        }
    }

    /// Where the file's bytes lie on the volume's source: byte ranges, merged where they touch (see [`crate::fragments`]). Add the start of the
    /// volume on the disk to get disk positions. Files whose data is in their record have none; data that cannot be copied is an error.
    pub fn fragments(&self, f: &Found) -> io::Result<Vec<crate::fragments::Fragment>> {
        let (unit, base) = match self {
            Volume::Ntfs(v) => v.geometry(),
            Volume::Fat(v) => v.geometry(),
            Volume::ExFat(v) => v.geometry(),
            Volume::Apfs(v) => v.geometry(),
            Volume::Ext(v) => v.geometry(),
            Volume::Hfs(v) => v.geometry(),
            Volume::Btrfs(v) => v.geometry(),
            Volume::Udf(v) => v.geometry(),
        };
        crate::fragments::of_data(&f.data, f.size, unit, base)
    }

    /// For FAT volumes: which copy of the allocation table to follow (the default is the better of the two). Other file systems ignore it.
    pub fn set_fat_table(&mut self, which: crate::fat::FatTable) -> io::Result<()> {
        match self {
            Volume::Fat(v) => v.set_table(which),
            _ => Ok(()),
        }
    }

    /// What the FAT driver decided about the two tables, when it is a FAT volume.
    pub fn fat_report(&self) -> Option<&str> {
        match self {
            Volume::Fat(v) => Some(v.table_report()),
            _ => None,
        }
    }

    /// NTFS: also list the alternate data streams of files (as `file.txt:stream`); other file systems ignore it. Call before scanning.
    pub fn set_streams(&mut self, on: bool) {
        if let Volume::Ntfs(v) = self {
            v.set_streams(on);
        }
    }

    /// APFS only: the transactions the volume's file tree was written after, newest first (empty for other file systems). Scans the volume first when
    /// that has not been done.
    pub fn versions(&mut self, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Vec<u64>> {
        match self {
            Volume::Apfs(v) => {
                if v.versions().is_empty() {
                    v.scan(progress)?;
                }
                Ok(v.versions())
            }
            _ => Ok(Vec::new()),
        }
    }

    /// APFS only: the volume as it was after the transaction `xid` (see [`Volume::versions`]); files deleted since are live again as far as the
    /// tree nodes that listed them survive.
    pub fn scan_at(&mut self, xid: u64, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        match self {
            Volume::Apfs(v) => {
                if v.versions().is_empty() {
                    v.scan(progress)?;
                }
                v.scan_at(xid)
            }
            _ => Err(io::Error::new(io::ErrorKind::Unsupported, "only APFS keeps earlier states of the file tree to look at")),
        }
    }

    /// Where a long scan saves its progress: the APFS scan and the whole-volume search of NTFS. The others are too fast to need it.
    pub fn set_checkpoint(&mut self, path: impl Into<std::path::PathBuf>, every: std::time::Duration) {
        match self {
            Volume::Apfs(v) => v.set_checkpoint(path, every),
            Volume::Ntfs(v) => v.set_checkpoint(path, every),
            _ => {}
        }
    }

    fn source(&mut self) -> &mut S {
        match self {
            Volume::Ntfs(v) => v.source(),
            Volume::Fat(v) => v.source(),
            Volume::ExFat(v) => v.source(),
            Volume::Apfs(v) => v.source(),
            Volume::Ext(v) => v.source(),
            Volume::Hfs(v) => v.source(),
            Volume::Btrfs(v) => v.source(),
            Volume::Udf(v) => v.source(),
        }
    }

    /// Looks for files by their first bytes in the clusters the file system calls free.
    pub fn carve(&mut self, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Vec<Found>> {
        self.carve_with(&[], progress)
    }

    /// [`Volume::carve`], also looking for file types the user defined (see `carve::parse_types`).
    pub fn carve_with(&mut self, types: &[crate::carve::FileType], progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Vec<Found>> {
        let map: CarveMap = match self {
            Volume::Ntfs(v) => v.carve_map()?,
            Volume::Fat(v) => v.carve_map()?,
            Volume::ExFat(v) => v.carve_map()?,
            Volume::Apfs(v) => v.carve_map()?,
            Volume::Ext(v) => v.carve_map()?,
            Volume::Hfs(v) => v.carve_map()?,
            Volume::Btrfs(v) => v.carve_map()?,
            Volume::Udf(v) => v.carve_map()?,
        };
        crate::carve::carve_with(self.source(), &map, types, progress)
    }

    /// Copies one file to `dest` (which must not exist), then looks inside the copy.
    pub fn recover(&mut self, f: &Found, dest: &Path) -> io::Result<Report> {
        let mut report = if let Data::Span { offset } = f.data {
            let mut out = create_new(dest)?;
            let r = copy_span(self.source(), offset, f.size, &mut out)?;
            std::io::Write::flush(&mut out)?;
            r
        } else {
            self.recover_known(f, dest)?
        };
        report.verdict = if report.missing > 0 {
            Verdict::Damaged(format!("{} bytes could not be read from the disk", report.missing))
        } else {
            match verify_file(dest, &f.name).unwrap_or(Verdict::Unchecked) {
                Verdict::Unchecked => match zero_blocks(dest) {
                    Ok(n) if n > 0 => Verdict::Suspect(format!("{n} block(s) of 4 KB are all zeros: erased data, or a gap in the file")),
                    _ => Verdict::Unchecked,
                },
                v => v,
            }
        };
        Ok(report)
    }

    fn recover_known(&mut self, f: &Found, dest: &Path) -> io::Result<Report> {
        let report = match self {
            Volume::Ntfs(v) => v.recover(f, dest)?,
            Volume::Fat(v) => v.recover(f, dest)?,
            Volume::ExFat(v) => v.recover(f, dest)?,
            Volume::Apfs(v) => v.recover(f, dest)?,
            Volume::Ext(v) => v.recover(f, dest)?,
            Volume::Hfs(v) => v.recover(f, dest)?,
            Volume::Btrfs(v) => v.recover(f, dest)?,
            Volume::Udf(v) => v.recover(f, dest)?,
        };
        Ok(report)
    }
}

/// Opens the first volume this finds in a disk, a partition device, a volume (`\\.\D:`) or an image file.
/// `partition` (1-based, as in the partition table) limits the search to one partition of a disk.
/// The partitions of a disk in the order worth trying: data partitions, biggest first, then the boot (EFI) and reserved ones.
/// A disk's small boot partition is usually FAT and opens fine, but it is almost never where the files are.
pub fn rank_partitions(parts: &[Partition]) -> Vec<Partition> {
    const ESP: [u8; 16] = [0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B];
    const MSR: [u8; 16] = [0x16, 0xE3, 0xC9, 0xE3, 0x5C, 0x0B, 0xB8, 0x4D, 0x81, 0x7D, 0xF9, 0x2D, 0xF0, 0x02, 0x15, 0xAE];
    let mut v = parts.to_vec();
    v.sort_by_key(|p| (p.type_guid == ESP || p.type_guid == MSR, std::cmp::Reverse(p.len)));
    v
}

pub fn open_path(path: &str, partition: Option<usize>) -> io::Result<Volume<Box<dyn Source>>> {
    open_source(&|| FileSource::open(path).map(|s| Box::new(s) as Box<dyn Source>), partition)
}

/// [`open_path`], also giving where the volume starts on the disk.
pub fn open_path_based(path: &str, partition: Option<usize>) -> io::Result<(Volume<Box<dyn Source>>, u64)> {
    open_source_based(&|| FileSource::open(path).map(|s| Box::new(s) as Box<dyn Source>), partition)
}

/// [`open_path`] for any source: `make` gives a fresh one each time (a disk, an image, an assembled RAID).
pub fn open_source(make: &dyn Fn() -> io::Result<Box<dyn Source>>, partition: Option<usize>) -> io::Result<Volume<Box<dyn Source>>> {
    open_source_based(make, partition).map(|(v, _)| v)
}

/// [`open_source`], also giving where the volume starts on the source (0 for a volume that is the whole source), which
/// [`Volume::fragments`] needs to say where a file lies on the disk.
pub fn open_source_based(make: &dyn Fn() -> io::Result<Box<dyn Source>>, partition: Option<usize>) -> io::Result<(Volume<Box<dyn Source>>, u64)> {
    let mut probe = make()?;
    let parts = gpt_partitions(&mut probe);
    let len = probe.len();
    let mut candidates: Vec<(u64, u64)> = rank_partitions(&parts).iter().filter(|p| partition.is_none_or(|n| n == p.index)).map(|p| (p.offset, p.len)).collect();
    if parts.is_empty() {
        candidates.push((0, len));
    }
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no partitions to try");
    let tried: Vec<u64> = candidates.iter().map(|c| c.0).collect();
    let attempt = |candidates: &[(u64, u64)], last: &mut io::Error| -> Option<(Volume<Box<dyn Source>>, u64)> {
        for &(offset, plen) in candidates {
            match Volume::open(|| make().map(|s| Box::new(Slice::new(s, offset, plen)) as Box<dyn Source>)) {
                Ok(v) => return Some((v, offset)),
                Err(e) => *last = io::Error::new(e.kind(), format!("partition at byte {offset}: {e}")),
            }
        }
        None
    };
    if let Some(v) = attempt(&candidates, &mut last) {
        return Ok(v);
    }
    // no partition table, or nothing in it opens: look for volumes by their own boot sectors
    if partition.is_none() {
        let mut probe = make()?;
        let found: Vec<(u64, u64)> = find_volumes(&mut probe, false).iter().map(|p| (p.offset, p.len)).filter(|(o, _)| !tried.contains(o)).collect();
        if let Some(v) = attempt(&found, &mut last) {
            return Ok(v);
        }
    }
    Err(io::Error::new(last.kind(), format!("no NTFS, FAT, exFAT, APFS, ext, HFS+, btrfs or UDF volume found ({last})")))
}

/// How good a volume looks: whether it opened, how many files and folders its scan lists, and how many of up to 16 files spread over it
/// (small ones, for speed) come out whole by their own structure (see `verify`). Different readings of the same disk (volumes found at several
/// places, the settings of a RAID) are compared by this.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quality {
    pub opened: bool,
    pub items: u32,
    pub sampled: u32,
    /// of the sampled files: those whose own format checks all hold
    pub verified: u32,
    /// of the sampled files: those with something wrong inside (the rest have no check for their format, or a warning only)
    pub bad: u32,
    /// records the scan found that looked like file records but did not hold together: what a volume read through a wrong RAID layout is full of
    pub damaged: u32,
}

impl Quality {
    /// One number to sort by: a volume that opens is worth one point, each item another, each verified file ten more, and each damaged record costs five
    /// (a wrong reading of a disk tears records apart; a right one has hardly any).
    pub fn score(&self) -> u32 {
        if self.opened {
            (1 + self.items + 10 * self.verified).saturating_sub(5 * self.damaged).max(1)
        } else {
            0
        }
    }
}

pub fn quality<S: Source>(vol: &mut Volume<S>) -> Quality {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("totality-quality-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    quality_in(vol, &dir, &mut |_| true).unwrap_or_default()
}

/// What a health check is doing at a moment, for [`quality_in`]'s `step`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStep {
    /// reading the list of files (how long that takes is not known)
    ReadingList,
    /// about to look at file `n` (from 1) of `total` in the sample
    File { n: usize, total: usize },
}

/// [`quality`] for a volume, copying the sampled files into `dir` (which must not be on the disk being read) and saying what it is doing:
/// `step` is called often, and when it returns false the check stops and this returns `None`.
pub fn quality_in<S: Source>(vol: &mut Volume<S>, dir: &Path, step: &mut dyn FnMut(CheckStep) -> bool) -> Option<Quality> {
    let mut go = true;
    let Ok(scan) = vol.scan(false, &mut |_, _| {
        go = step(CheckStep::ReadingList);
        go
    }) else {
        return go.then(|| Quality { opened: true, ..Quality::default() });
    };
    if !go || !step(CheckStep::ReadingList) {
        return None;
    }
    let mut q = Quality { opened: true, items: scan.items.len() as u32, damaged: scan.damaged_records.min(u32::MAX as u64) as u32, ..Quality::default() };
    // files of a size that is quick to read; bigger ones only when there are too few of those
    let pick = |max: u64| -> Vec<&Found> { scan.items.iter().filter(|f| !f.is_dir && f.size > 0 && f.size <= max && matches!(f.data, Data::Runs(_))).collect() };
    let mut files = pick(2 << 20);
    if files.len() < 8 {
        files = pick(64 << 20);
    }
    // spread the sample over the list rather than taking the first ones, which lie close together
    let step_by = (files.len() / 16).max(1);
    let sample: Vec<&&Found> = files.iter().step_by(step_by).take(16).collect();
    let total = sample.len();
    for (i, f) in sample.into_iter().enumerate() {
        if !step(CheckStep::File { n: i + 1, total }) {
            let _ = std::fs::remove_dir_all(dir);
            return None;
        }
        let dest = dir.join("probe");
        q.sampled += 1;
        match vol.recover(f, &dest) {
            Ok(r) if r.verdict == Verdict::Good => q.verified += 1,
            Ok(r) if matches!(r.verdict, Verdict::Damaged(_)) => q.bad += 1,
            _ => {}
        }
        let _ = std::fs::remove_file(&dest);
    }
    let _ = std::fs::remove_dir_all(dir);
    Some(q)
}

/// A volume as the quick list shows it: where it is and what it is, before anything about its files is looked at.
#[derive(Debug, Clone)]
pub struct VolumeInfo {
    pub offset: u64,
    pub len: u64,
    /// `unknown` when no file system opens there
    pub kind: String,
    pub opened: bool,
}

/// The volumes of a source, quickly: the partitions of its table, or, when it has none, the volumes found by their own structures (see
/// `find_volumes`, which reads a sector every MiB: only done without a table). Each is opened (its first structures are read) but its files are not
/// looked at. Disk order. `progress(done, total)` is called before each is opened.
pub fn volumes_in(make: &dyn Fn() -> io::Result<Box<dyn Source>>, progress: &mut dyn FnMut(usize, usize)) -> io::Result<Vec<VolumeInfo>> {
    let mut probe = make()?;
    let mut spots: Vec<(u64, u64)> = gpt_partitions(&mut probe).iter().map(|p| (p.offset, p.len)).collect();
    if spots.is_empty() {
        spots = find_volumes(&mut probe, false).iter().map(|p| (p.offset, p.len)).collect();
    }
    spots.sort_unstable();
    spots.dedup_by_key(|s| s.0);
    if spots.is_empty() {
        spots.push((0, probe.len()));
    }
    let n = spots.len();
    let mut out = Vec::with_capacity(n);
    for (i, (offset, len)) in spots.into_iter().enumerate() {
        progress(i, n);
        match Volume::open(|| make().map(|s| Box::new(Slice::new(s, offset, len)) as Box<dyn Source>)) {
            Ok(v) => out.push(VolumeInfo { offset, len, kind: v.kind().to_string(), opened: true }),
            Err(_) => out.push(VolumeInfo { offset, len, kind: "unknown".into(), opened: false }),
        }
    }
    progress(n, n);
    Ok(out)
}

/// [`volumes_in`] for a drive, disk or image by path.
pub fn volumes(path: &str) -> io::Result<Vec<VolumeInfo>> {
    volumes_in(&|| FileSource::open(path).map(|s| Box::new(s) as Box<dyn Source>), &mut |_, _| {})
}

/// The health check of the volume at `offset` of a source (see [`quality_in`]); `None` when `step` stopped it. A volume that does not open gives
/// `Quality::default()` (not opened).
pub fn check_in(make: &dyn Fn() -> io::Result<Box<dyn Source>>, offset: u64, len: u64, dir: &Path, step: &mut dyn FnMut(CheckStep) -> bool) -> Option<Quality> {
    match Volume::open(|| make().map(|s| Box::new(Slice::new(s, offset, len)) as Box<dyn Source>)) {
        Ok(mut v) => quality_in(&mut v, dir, step),
        Err(_) => Some(Quality::default()),
    }
}

/// A volume found on a disk, with how good it looks.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub offset: u64,
    pub len: u64,
    pub kind: String,
    pub quality: Quality,
}

/// Every volume on a source: the partitions of its table and, whether or not it has one, the volumes found by their own structures (with
/// `deep`, at every 4 KB). Each is opened and measured; the best come first. A volume that was found but does not open is listed last, as `unknown`.
pub fn candidates_in(make: &dyn Fn() -> io::Result<Box<dyn Source>>, deep: bool) -> io::Result<Vec<Candidate>> {
    candidates_in_with(make, deep, &mut |_, _, _| {})
}

/// [`candidates_in`] that says how far it is: `progress(stage, done, total)`, first ("Looking for volumes", 0, 0) while the places are being found
/// (the total is not known yet), then ("Checking volumes", i, n) before each of the n volumes is opened and measured, and (…, n, n) at the end.
pub fn candidates_in_with(make: &dyn Fn() -> io::Result<Box<dyn Source>>, deep: bool, progress: &mut dyn FnMut(&str, usize, usize)) -> io::Result<Vec<Candidate>> {
    progress("Looking for volumes", 0, 0);
    let mut probe = make()?;
    let mut spots: Vec<(u64, u64)> = gpt_partitions(&mut probe).iter().map(|p| (p.offset, p.len)).collect();
    spots.extend(find_volumes(&mut probe, deep).iter().map(|p| (p.offset, p.len)));
    spots.sort_unstable();
    spots.dedup_by_key(|s| s.0);
    if spots.is_empty() {
        spots.push((0, probe.len()));
    }
    let mut out: Vec<Candidate> = Vec::new();
    let n = spots.len();
    for (i, (offset, len)) in spots.into_iter().enumerate() {
        progress("Checking volumes", i, n);
        match Volume::open(|| make().map(|s| Box::new(Slice::new(s, offset, len)) as Box<dyn Source>)) {
            Ok(mut v) => out.push(Candidate { offset, len, kind: v.kind().to_string(), quality: quality(&mut v) }),
            Err(_) => out.push(Candidate { offset, len, kind: "unknown".into(), quality: Quality::default() }),
        }
    }
    progress("Checking volumes", n, n);
    out.sort_by_key(|c| std::cmp::Reverse((c.quality.score(), c.len)));
    Ok(out)
}

/// [`candidates_in`] for a disk or image file.
pub fn candidates(path: &str, deep: bool) -> io::Result<Vec<Candidate>> {
    candidates_with(path, deep, &mut |_, _, _| {})
}

/// [`candidates`] with progress (see [`candidates_in_with`]).
pub fn candidates_with(path: &str, deep: bool, progress: &mut dyn FnMut(&str, usize, usize)) -> io::Result<Vec<Candidate>> {
    candidates_in_with(&|| FileSource::open(path).map(|s| Box::new(s) as Box<dyn Source>), deep, progress)
}

/// Opens the volume that lies at `offset` of the source, `len` bytes long (as listed by [`candidates`]).
pub fn open_at(make: &dyn Fn() -> io::Result<Box<dyn Source>>, offset: u64, len: u64) -> io::Result<Volume<Box<dyn Source>>> {
    Volume::open(|| make().map(|s| Box::new(Slice::new(s, offset, len)) as Box<dyn Source>))
}

/// Opens the volume on a RAID set whose disks are the files or devices in `paths` (`None` for a disk that is gone).
pub fn open_raid(paths: &[Option<String>], cfg: crate::raid::Raid) -> io::Result<Volume<Box<dyn Source>>> {
    open_raid_based(paths, cfg).map(|(v, _)| v)
}

/// [`open_raid`], also giving where the volume starts on the assembled set (the partition's place when the set has a table): add it to a
/// volume offset to get a place on the set, as [`open_source_based`] does for a disk.
pub fn open_raid_based(paths: &[Option<String>], cfg: crate::raid::Raid) -> io::Result<(Volume<Box<dyn Source>>, u64)> {
    open_source_based(
        &|| {
            let disks = paths.iter().map(|p| p.as_ref().map(FileSource::open).transpose()).collect::<io::Result<Vec<_>>>()?;
            crate::raid::RaidSource::new(disks, cfg.clone()).map(|r| Box::new(r) as Box<dyn Source>)
        },
        None,
    )
}

/// Finds the settings of a RAID set (see `raid::detect`), best first, scoring by how much of a volume comes out.
pub fn detect_raid(paths: &[Option<String>]) -> io::Result<Vec<(crate::raid::Raid, u32)>> {
    let missing = paths.iter().position(|p| p.is_none());
    let make = |i: usize| FileSource::open(paths[i].as_ref().ok_or_else(|| io::Error::other("missing disk"))?);
    crate::raid::detect(&make, paths.len(), missing, &crate::raid::volume_score::<crate::raid::SharedDisk<FileSource>>)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(index: usize, len: u64, guid: u8) -> Partition {
        let mut g = [0u8; 16];
        g[0] = guid;
        Partition { index, offset: index as u64 * 100, len, type_guid: g }
    }

    #[test]
    fn data_partitions_come_before_the_boot_partition() {
        let esp = Partition { index: 1, offset: 0, len: 100 << 20, type_guid: [0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B] };
        let ranked = rank_partitions(&[esp, part(2, 124 << 30, 7), part(3, 2 << 30, 9)]);
        let order: Vec<usize> = ranked.iter().map(|p| p.index).collect();
        assert_eq!(order, [2, 3, 1]);
    }
}
