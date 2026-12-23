//! exFAT: walks the folders, deleted entries included, and copies files out. Read-only.
//!
//! A deleted entry set keeps its name, size and first cluster. When the file was stored in one piece (the "no FAT chain"
//! flag) its place is certain; otherwise the rest of it is a guess and the rating says `Likely` at most.
use crate::fat::days_from_civil;
use crate::carve::CarveMap;
use crate::source::Source;
use crate::{copy_runs, create_new, Data, Found, Rating, Report, Run, Scan};
use std::io::{self, Write};
use std::path::Path;

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}
fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn timestamp(t: u32) -> i64 {
    if t == 0 {
        return 0;
    }
    let (y, mo, d) = (1980 + (t >> 25) as i64, ((t >> 21) & 15) as i64, ((t >> 16) & 31) as i64);
    days_from_civil(y, mo.clamp(1, 12), d.max(1)) * 86_400 + ((t >> 11) & 31) as i64 * 3600 + ((t >> 5) & 63) as i64 * 60 + (t & 31) as i64 * 2
}

struct Entry {
    name: String,
    is_dir: bool,
    deleted: bool,
    first: u32,
    size: u64,
    contiguous: bool,
    mtime: i64,
}

pub struct ExFat<S: Source> {
    src: S,
    cluster: u64,
    heap_start: u64,
    clusters: u32,
    root_cluster: u32,
    fat: Vec<u8>,
    /// allocation bitmap, bit set = in use; empty when it could not be read
    bitmap: Vec<u8>,
}

impl<S: Source> ExFat<S> {
    pub fn open(mut src: S) -> io::Result<ExFat<S>> {
        let mut b = [0u8; 512];
        src.read_at(0, &mut b)?;
        let is_boot = |b: &[u8; 512]| &b[3..11] == b"EXFAT   " && b[510] == 0x55 && b[511] == 0xAA;
        if !is_boot(&b) {
            // the boot region is written twice: the second copy starts at sector 12
            let mut copy = [0u8; 512];
            let found = [512u64, 4096].iter().any(|&bps| src.read_at(12 * bps, &mut copy).is_ok() && is_boot(&copy) && (1u64 << copy[0x6C].min(63)) == bps);
            if found {
                b = copy;
            } else {
                return Err(bad("not an exFAT volume"));
            }
        }
        let (bps_shift, spc_shift) = (b[0x6C] as u32, b[0x6D] as u32);
        if !(9..=12).contains(&bps_shift) || bps_shift + spc_shift > 25 {
            return Err(bad("not an exFAT volume (bad sector size)"));
        }
        let bps = 1u64 << bps_shift;
        let fat_off = le32(&b, 0x50) as u64 * bps;
        let fat_len = le32(&b, 0x54) as u64 * bps;
        let heap = le32(&b, 0x58) as u64 * bps;
        let clusters = le32(&b, 0x5C);
        let root = le32(&b, 0x60);
        if clusters == 0 || root < 2 || fat_len == 0 || fat_len > (1 << 30) || heap == 0 {
            return Err(bad("not an exFAT volume (bad boot sector values)"));
        }
        let mut fat = vec![0u8; fat_len as usize];
        src.read_at(fat_off, &mut fat)?;
        let mut vol = ExFat { src, cluster: 1u64 << (bps_shift + spc_shift), heap_start: heap, clusters, root_cluster: root, fat, bitmap: Vec::new() };
        // the root folder names the allocation bitmap
        let root_data = vol.read_dir(root, 0, false, true)?;
        let mut i = 0;
        while i + 32 <= root_data.len() && root_data[i] != 0 {
            if root_data[i] == 0x81 {
                let (first, len) = (le32(&root_data, i + 0x14), le64(&root_data, i + 0x18));
                if vol.valid(first) && len > 0 && len <= (1 << 28) {
                    let mut bm = vec![0u8; len as usize];
                    if vol.src.read_at(vol.offset(first), &mut bm).is_ok() {
                        vol.bitmap = bm;
                    }
                }
            }
            i += 32;
        }
        Ok(vol)
    }

    /// Which clusters are in use, for the signature search.
    pub fn carve_map(&mut self) -> io::Result<CarveMap> {
        if self.bitmap.is_empty() {
            return Err(bad("the allocation bitmap could not be read"));
        }
        Ok(CarveMap { start: self.heap_start, cluster: self.cluster, count: self.clusters as u64, used: self.bitmap.clone() })
    }

    pub(crate) fn geometry(&self) -> (u64, i64) {
        (self.cluster, self.heap_start as i64 - 2 * self.cluster as i64)
    }

    pub fn source(&mut self) -> &mut S {
        &mut self.src
    }

    fn valid(&self, c: u32) -> bool {
        c >= 2 && c < self.clusters + 2
    }

    fn offset(&self, c: u32) -> u64 {
        self.heap_start + (c as u64 - 2) * self.cluster
    }

    fn fat_next(&self, c: u32) -> u32 {
        self.fat.get(c as usize * 4..c as usize * 4 + 4).map_or(0xFFFF_FFFF, |x| le32(x, 0))
    }

    fn in_use(&self, c: u32) -> Option<bool> {
        let i = (c - 2) as usize;
        self.bitmap.get(i / 8).map(|b| b >> (i % 8) & 1 != 0)
    }

    /// Contents of a folder. `contiguous` says the folder has no FAT chain; for a deleted one that is only a guess.
    fn read_dir(&mut self, first: u32, size: u64, contiguous: bool, root: bool) -> io::Result<Vec<u8>> {
        if !self.valid(first) {
            return Err(bad("folder starts outside the volume"));
        }
        let mut list = Vec::new();
        if contiguous && !root {
            let n = size.div_ceil(self.cluster).max(1).min(self.clusters as u64) as u32;
            list.extend(first..first + n);
        } else {
            let mut c = first;
            while self.valid(c) && list.len() <= self.clusters as usize {
                list.push(c);
                let next = self.fat_next(c);
                if next >= 0xFFFF_FFF8 {
                    break;
                }
                c = next;
            }
            if list.len() > self.clusters as usize {
                return Err(bad("the folder's cluster chain loops"));
            }
        }
        let mut out = vec![0u8; list.len() * self.cluster as usize];
        for (i, &c) in list.iter().enumerate() {
            if c < 2 || c >= self.clusters + 2 {
                return Err(bad("folder runs outside the volume"));
            }
            let at = self.offset(c);
            self.src.read_at(at, &mut out[i * self.cluster as usize..(i + 1) * self.cluster as usize])?;
        }
        Ok(out)
    }

    fn parse_dir(buf: &[u8], damaged: &mut u64) -> Vec<Entry> {
        let mut out = Vec::new();
        let mut i = 0;
        while (i + 1) * 32 <= buf.len() {
            let t = buf[i * 32];
            if t == 0 {
                break;
            }
            if t & 0x7F != 0x05 {
                i += 1;
                continue;
            }
            let deleted = t & 0x80 == 0;
            let count = buf[i * 32 + 1] as usize;
            if count < 2 || (i + 1 + count) * 32 > buf.len() {
                *damaged += 1;
                i += 1;
                continue;
            }
            let set = &buf[i * 32..(i + 1 + count) * 32];
            // the check value covers the type bytes, which a delete changes: put the in-use bit back before checking
            let mut sum = 0u16;
            for (k, &byte) in set.iter().enumerate() {
                let byte = if k % 32 == 0 { byte | 0x80 } else { byte };
                if k == 2 || k == 3 {
                    continue;
                }
                sum = sum.rotate_right(1).wrapping_add(byte as u16);
            }
            if sum != le16(set, 2) || set[32] & 0x7F != 0x40 {
                *damaged += 1;
                i += 1;
                continue;
            }
            let len = set[32 + 3] as usize;
            let mut units = Vec::new();
            for k in 2..=count {
                let e = &set[k * 32..k * 32 + 32];
                if e[0] & 0x7F != 0x41 {
                    break;
                }
                for j in 0..15 {
                    units.push(le16(e, 2 + j * 2));
                }
            }
            units.truncate(len);
            out.push(Entry {
                name: String::from_utf16_lossy(&units),
                is_dir: le16(set, 4) & 0x10 != 0,
                deleted,
                first: le32(set, 32 + 0x14),
                size: le64(set, 32 + 0x18),
                contiguous: set[33] & 2 != 0,
                mtime: timestamp(le32(set, 0x0C)),
            });
            i += 1 + count;
        }
        out
    }

    pub fn scan(&mut self) -> io::Result<Scan> {
        let mut scan = Scan::default();
        let root = self.read_dir(self.root_cluster, 0, false, true)?;
        let mut stack = vec![(root, String::new(), false, 0usize)];
        let mut visited = std::collections::HashSet::new();
        let mut id = 0u64;
        while let Some((buf, prefix, parent_deleted, depth)) = stack.pop() {
            for e in Self::parse_dir(&buf, &mut scan.damaged_records) {
                scan.records += 1;
                id += 1;
                let deleted = e.deleted || parent_deleted;
                let path = if prefix.is_empty() { e.name.clone() } else { format!("{prefix}/{}", e.name) };
                if e.is_dir {
                    if depth < 32 && visited.insert(e.first) {
                        if let Ok(sub) = self.read_dir(e.first, e.size, e.contiguous || deleted, false) {
                            stack.push((sub, path.clone(), deleted, depth + 1));
                        } else if deleted {
                            scan.damaged_records += 1;
                        }
                    }
                    scan.items.push(Found { id, path, name: e.name, size: 0, mtime: e.mtime, is_dir: true, deleted, rating: Rating::Intact, note: String::new(), data: Data::None });
                    continue;
                }
                let (data, rating, note) = self.locate(&e, deleted);
                scan.items.push(Found { id, path, name: e.name, size: e.size, mtime: e.mtime, is_dir: false, deleted, rating, note, data });
            }
        }
        Ok(scan)
    }

    fn locate(&self, e: &Entry, deleted: bool) -> (Data, Rating, String) {
        if e.size == 0 {
            return (Data::None, Rating::Intact, String::new());
        }
        if !self.valid(e.first) {
            return (Data::Unsupported("no valid first cluster"), Rating::Unknown, "the entry has no usable first cluster".into());
        }
        let need = e.size.div_ceil(self.cluster);
        if e.first as u64 + need > self.clusters as u64 + 2 && e.contiguous {
            return (Data::Unsupported("runs past the end of the volume"), Rating::Unknown, "the first cluster plus the size leave the volume".into());
        }
        let mut runs: Vec<Run> = Vec::new();
        let mut certain = e.contiguous;
        if e.contiguous {
            runs.push(Run { vcn: 0, lcn: Some(e.first as u64), len: need });
        } else {
            // follow the chain; a deleted file may have lost it, then it is guessed as one piece
            let mut c = e.first;
            let mut n = 0u64;
            let mut intact = true;
            while n < need {
                if !self.valid(c) {
                    intact = false;
                    break;
                }
                match runs.last_mut() {
                    Some(r) if r.lcn.unwrap() + r.len == c as u64 => r.len += 1,
                    _ => runs.push(Run { vcn: n, lcn: Some(c as u64), len: 1 }),
                }
                n += 1;
                if n < need {
                    let next = self.fat_next(c);
                    if next >= 0xFFFF_FFF8 || next == 0 {
                        intact = false;
                        break;
                    }
                    c = next;
                }
            }
            if !intact {
                if deleted {
                    runs = vec![Run { vcn: 0, lcn: Some(e.first as u64), len: need }];
                    certain = false;
                } else {
                    return (Data::Unsupported("the cluster chain is broken"), Rating::Unknown, "the cluster chain is broken or shorter than the size".into());
                }
            } else if deleted {
                certain = true;
            }
        }
        if !deleted {
            return (Data::Runs(runs), Rating::Intact, String::new());
        }
        let (mut total, mut taken, mut unknown) = (0u64, 0u64, false);
        for r in &runs {
            for c in r.lcn.unwrap()..r.lcn.unwrap() + r.len {
                total += 1;
                match if self.valid(c as u32) { self.in_use(c as u32) } else { None } {
                    Some(true) => taken += 1,
                    Some(false) => {}
                    None => unknown = true,
                }
            }
        }
        let (rating, note) = if unknown {
            (Rating::Unknown, "the allocation bitmap could not be read".to_string())
        } else if taken == 0 {
            if certain {
                (Rating::Intact, String::new())
            } else {
                (Rating::Likely, "the file was stored in pieces and its chain is gone; the rest is assumed to follow the first cluster".to_string())
            }
        } else if taken == total {
            (Rating::Overwritten, format!("all {total} clusters are in use now"))
        } else {
            (Rating::Partly, format!("{taken} of {total} clusters are in use now"))
        };
        (Data::Runs(runs), rating, note)
    }

    /// Copies one file to `dest` (which must not exist).
    pub fn recover(&mut self, f: &Found, dest: &Path) -> io::Result<Report> {
        let mut out = create_new(dest)?;
        let mut report = Report::default();
        match &f.data {
            Data::None | Data::Span { .. } => {}
            Data::Resident(bytes) => out.write_all(bytes)?,
            Data::Compressed { .. } => {
                drop(out);
                let _ = std::fs::remove_file(dest);
                return Err(io::Error::new(io::ErrorKind::Unsupported, format!("{}: compressed data belongs to NTFS only", f.name)));
            }
            Data::Unsupported(why) => {
                drop(out);
                let _ = std::fs::remove_file(dest);
                return Err(io::Error::new(io::ErrorKind::Unsupported, format!("{}: {why}", f.name)));
            }
            Data::Runs(runs) => {
                let (cluster, start) = (self.cluster, self.heap_start);
                report = copy_runs(&mut self.src, runs, f.size, cluster, &|c| start + (c - 2) * cluster, &mut out)?;
            }
        }
        out.flush()?;
        Ok(report)
    }
}
