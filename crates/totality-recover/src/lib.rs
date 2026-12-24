//! Finds deleted files on a disk or an image and copies them out.
//!
//! Everything here reads the source and writes only to the destination folder you give it. A recovered file comes with a
//! rating that says how much of its data is still where the file system left it; the rating never claims more than was
//! checked.
pub mod apfs;
pub mod btrfs;
pub mod carve;
pub(crate) mod checkpoint;
pub mod exfat;
pub mod ext;
pub mod fat;
pub mod hfs;
pub mod fragments;
pub mod image;
pub(crate) mod jump;
pub mod lznt1;
pub(crate) mod gf256;
pub mod ntfs;
pub mod safety;
pub mod raid;
pub mod save;
pub mod source;
pub mod testkit;
pub mod udf;
pub mod verify;
pub mod view;
pub mod volume;

use std::path::Path;

/// How much of a file's data is still in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rating {
    /// Every cluster of the file is still free, so nothing has been written over it since the delete.
    Intact,
    /// The clusters the file probably used are all free. Said when the file system does not record where the whole file
    /// lay (FAT), so the data may still be some other file's if the deleted file was fragmented.
    Likely,
    /// Some clusters are in use by other files now.
    Partly,
    /// All clusters are in use by other files now.
    Overwritten,
    /// Nothing could be checked (compressed or encrypted data, an attribute list, a damaged run list).
    Unknown,
}

impl Rating {
    pub fn word(self) -> &'static str {
        match self {
            Rating::Intact => "intact",
            Rating::Likely => "likely",
            Rating::Partly => "partly",
            Rating::Overwritten => "overwritten",
            Rating::Unknown => "unknown",
        }
    }
}

/// How a screen groups what it found: one word per kind of result, the same for every file system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    /// all of it is there and unchanged
    Whole,
    /// rebuilt from leftovers or from a damaged record: probably right
    Likely,
    /// part of the data now belongs to something else
    Partly,
    Overwritten,
    /// only the name (and size, time) is known, or the data cannot be read or copied; the note says which
    NameOnly,
}

impl Group {
    pub const ALL: [Group; 5] = [Group::Whole, Group::Likely, Group::Partly, Group::Overwritten, Group::NameOnly];

    pub fn word(self) -> &'static str {
        match self {
            Group::Whole => "whole",
            Group::Likely => "likely",
            Group::Partly => "partly",
            Group::Overwritten => "overwritten",
            Group::NameOnly => "nameonly",
        }
    }

    pub fn from_word(w: &str) -> Option<Group> {
        Group::ALL.into_iter().find(|g| g.word() == w)
    }
}

impl Found {
    /// The group this file belongs to. Data that cannot be copied is `NameOnly` whatever its rating says, so a group never promises more than a copy can deliver.
    pub fn group(&self) -> Group {
        if matches!(self.data, Data::Unsupported(_)) {
            return Group::NameOnly;
        }
        match self.rating {
            Rating::Intact => Group::Whole,
            Rating::Likely => Group::Likely,
            Rating::Partly => Group::Partly,
            Rating::Overwritten => Group::Overwritten,
            Rating::Unknown => Group::NameOnly,
        }
    }
}

/// A stretch of a file: `lcn` is the first cluster on the volume, or `None` for a hole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub vcn: u64,
    pub lcn: Option<u64>,
    pub len: u64,
}

/// Where a file's bytes are.
#[derive(Clone, Debug)]
pub enum Data {
    /// No data stream (an empty file, a folder).
    None,
    /// Small enough to live inside the file's own record.
    Resident(Vec<u8>),
    /// In clusters of the volume.
    Runs(Vec<Run>),
    /// NTFS compressed file: the runs (in clusters) as the file system stores them, in units of `unit` clusters. A unit with a sparse
    /// tail holds LZNT1-compressed data in its allocated clusters; a fully allocated unit is stored as it is (see [`lznt1`]).
    Compressed { runs: Vec<Run>, unit: u32 },
    /// One piece at a byte offset of the source, found by its signature (see [`carve`]).
    Span { offset: u64 },
    /// Cannot be copied by this version, and why.
    Unsupported(&'static str),
}

/// One file or folder found on the volume.
#[derive(Clone, Debug)]
pub struct Found {
    /// Record number on the volume.
    pub id: u64,
    /// Folder names joined by `/`; starts with `$Orphan` when the parent folder is gone.
    pub path: String,
    pub name: String,
    pub size: u64,
    /// Seconds since 1970-01-01 UTC, 0 when unknown.
    pub mtime: i64,
    pub is_dir: bool,
    pub deleted: bool,
    pub rating: Rating,
    /// A short sentence when something about the file is worth knowing (why it cannot be checked, for example).
    pub note: String,
    pub data: Data,
}

/// What a scan saw.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub items: Vec<Found>,
    /// File records read, used or not.
    pub records: u64,
    /// Records that looked like file records but failed their own checks (not listed in `items`).
    pub damaged_records: u64,
    /// Bytes the scan could not read (a damaged disk); it went on around them.
    pub unreadable_bytes: u64,
}

/// What a copy did.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub written: u64,
    /// Bytes of the file that could not be read from the volume (written as zeros).
    pub missing: u64,
    /// What looking inside the copied file showed (see [`verify`]).
    pub verdict: verify::Verdict,
}

/// A destination must not exist yet: recovery never overwrites anything.
pub(crate) fn create_new(dest: &Path) -> std::io::Result<std::fs::File> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::OpenOptions::new().write(true).create_new(true).open(dest)
}

/// Copies `size` bytes of a file that lies in cluster runs. `offset` turns a cluster number into a byte position on the
/// source. A part that cannot be read is written as zeros and counted as missing.
pub(crate) fn copy_runs<S: source::Source>(src: &mut S, runs: &[Run], size: u64, cluster: u64, offset: &dyn Fn(u64) -> u64, out: &mut std::fs::File) -> std::io::Result<Report> {
    use std::io::Write;
    const CHUNK: u64 = 1 << 20;
    let mut report = Report::default();
    let mut buf = vec![0u8; CHUNK as usize];
    let mut pos = 0u64;
    while pos < size {
        let n = (size - pos).min(CHUNK) as usize;
        let (mut done, mut ok) = (0usize, true);
        while done < n {
            let at = pos + done as u64;
            let vcn = at / cluster;
            let Some(run) = runs.iter().find(|r| vcn >= r.vcn && vcn < r.vcn + r.len) else {
                ok = false;
                break;
            };
            let inside = at - run.vcn * cluster;
            let take = ((run.len * cluster - inside) as usize).min(n - done);
            match run.lcn {
                Some(lcn) => {
                    if src.read_at(offset(lcn) + inside, &mut buf[done..done + take]).is_err() {
                        ok = false;
                        break;
                    }
                }
                None => buf[done..done + take].fill(0),
            }
            done += take;
        }
        if ok {
            report.written += n as u64;
        } else {
            buf[..n].fill(0);
            report.missing += n as u64;
        }
        out.write_all(&buf[..n])?;
        pos += n as u64;
    }
    Ok(report)
}

/// Copies `size` bytes found as one piece at `offset`.
pub(crate) fn copy_span<S: source::Source>(src: &mut S, offset: u64, size: u64, out: &mut std::fs::File) -> std::io::Result<Report> {
    use std::io::Write;
    let mut report = Report::default();
    let mut buf = vec![0u8; 1 << 20];
    let mut pos = 0u64;
    while pos < size {
        let n = (size - pos).min(buf.len() as u64) as usize;
        match src.read_at(offset + pos, &mut buf[..n]) {
            Ok(()) => report.written += n as u64,
            Err(_) => {
                buf[..n].fill(0);
                report.missing += n as u64;
            }
        }
        out.write_all(&buf[..n])?;
        pos += n as u64;
    }
    Ok(report)
}
