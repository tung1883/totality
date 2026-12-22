//! One door for every file system: tries each driver on a source and hands back whichever one recognises it.
use crate::exfat::ExFat;
use crate::fat::Fat;
use crate::ntfs::Ntfs;
use crate::apfs::Apfs;
use crate::carve::{carve, CarveMap};
use crate::source::{gpt_partitions, FileSource, Slice, Source};
use crate::verify::{verify_file, Verdict};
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
    pub fn scan(&mut self, deep: bool, progress: &mut dyn FnMut(u64, u64)) -> io::Result<Scan> {
        match self {
            Volume::Ntfs(v) if deep => v.scan_deep(progress),
            Volume::Ntfs(v) => v.scan(),
            Volume::Fat(v) => v.scan(),
            Volume::ExFat(v) => v.scan(),
            Volume::Apfs(v) => v.scan(progress),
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
    pub fn carve(&mut self, progress: &mut dyn FnMut(u64, u64)) -> io::Result<Vec<Found>> {
        let map: CarveMap = match self {
            Volume::Ntfs(v) => v.carve_map()?,
            Volume::Fat(v) => v.carve_map()?,
            Volume::ExFat(v) => v.carve_map()?,
            Volume::Apfs(_) => return Err(io::Error::new(io::ErrorKind::Unsupported, "the signature search is not available for APFS yet")),
        };
        carve(self.source(), &map, progress)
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
            verify_file(dest, &f.name).unwrap_or(Verdict::Unchecked)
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
pub fn open_path(path: &str, partition: Option<usize>) -> io::Result<Volume<Slice<FileSource>>> {
    let mut probe = FileSource::open(path)?;
    let parts = gpt_partitions(&mut probe);
    let len = probe.len();
    let mut candidates: Vec<(u64, u64)> = parts.iter().filter(|p| partition.is_none_or(|n| n == p.index)).map(|p| (p.offset, p.len)).collect();
    if parts.is_empty() {
        candidates.push((0, len));
    }
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no partitions to try");
    for (offset, plen) in candidates {
        match Volume::open(|| FileSource::open(path).map(|s| Slice::new(s, offset, plen))) {
            Ok(v) => return Ok(v),
            Err(e) => last = io::Error::new(e.kind(), format!("partition at byte {offset}: {e}")),
        }
    }
    Err(io::Error::new(last.kind(), format!("no NTFS, FAT, exFAT or APFS volume found ({last})")))
}
