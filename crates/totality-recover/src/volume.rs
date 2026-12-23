//! One door for every file system: tries each driver on a source and hands back whichever one recognises it.
use crate::exfat::ExFat;
use crate::fat::Fat;
use crate::ntfs::Ntfs;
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
        }
    }

    /// `deep` also searches the whole volume for records the file system no longer lists (NTFS only for now).
    pub fn scan(&mut self, deep: bool, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        match self {
            Volume::Ntfs(v) if deep => v.scan_deep(progress),
            Volume::Ntfs(v) => v.scan(),
            Volume::Fat(v) => v.scan(),
            Volume::ExFat(v) => v.scan(),
            Volume::Apfs(v) => v.scan(progress),
        }
    }

    /// Which clusters are in use (see `view::usage_map`). For APFS the volume has to be scanned first.
    pub fn usage(&mut self) -> io::Result<CarveMap> {
        match self {
            Volume::Ntfs(v) => v.carve_map(),
            Volume::Fat(v) => v.carve_map(),
            Volume::ExFat(v) => v.carve_map(),
            Volume::Apfs(v) => v.carve_map(),
        }
    }

    /// Where an APFS scan saves its progress (see `Apfs::with_checkpoint`); other file systems scan too fast to need it.
    pub fn set_checkpoint(&mut self, path: impl Into<std::path::PathBuf>, every: std::time::Duration) {
        if let Volume::Apfs(v) = self {
            v.set_checkpoint(path, every);
        }
    }

    fn source(&mut self) -> &mut S {
        match self {
            Volume::Ntfs(v) => v.source(),
            Volume::Fat(v) => v.source(),
            Volume::ExFat(v) => v.source(),
            Volume::Apfs(v) => v.source(),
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

pub fn open_path(path: &str, partition: Option<usize>) -> io::Result<Volume<Slice<FileSource>>> {
    let mut probe = FileSource::open(path)?;
    let parts = gpt_partitions(&mut probe);
    let len = probe.len();
    let mut candidates: Vec<(u64, u64)> = rank_partitions(&parts).iter().filter(|p| partition.is_none_or(|n| n == p.index)).map(|p| (p.offset, p.len)).collect();
    if parts.is_empty() {
        candidates.push((0, len));
    }
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no partitions to try");
    let tried: Vec<u64> = candidates.iter().map(|c| c.0).collect();
    let attempt = |candidates: &[(u64, u64)], last: &mut io::Error| -> Option<Volume<Slice<FileSource>>> {
        for &(offset, plen) in candidates {
            match Volume::open(|| FileSource::open(path).map(|s| Slice::new(s, offset, plen))) {
                Ok(v) => return Some(v),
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
        let mut probe = FileSource::open(path)?;
        let found: Vec<(u64, u64)> = find_volumes(&mut probe, false).iter().map(|p| (p.offset, p.len)).filter(|(o, _)| !tried.contains(o)).collect();
        if let Some(v) = attempt(&found, &mut last) {
            return Ok(v);
        }
    }
    Err(io::Error::new(last.kind(), format!("no NTFS, FAT, exFAT or APFS volume found ({last})")))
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
