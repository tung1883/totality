//! FAT16 and FAT32: walks the folders, deleted entries included, and copies files out. Read-only.
//!
//! Deleting a file on FAT keeps its name and its first cluster but empties its chain in the table, so where the rest of
//! the file lies is a guess: one unbroken run behind the first cluster. Such a file is rated `Likely` at best, never
//! `Intact`, because a fragmented file would come out wrong.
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Fat12,
    Fat16,
    Fat32,
}

/// Days since 1970-01-01 of a civil date.
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn dos_time(date: u16, time: u16) -> i64 {
    if date == 0 {
        return 0;
    }
    let (y, m, d) = (1980 + (date >> 9) as i64, ((date >> 5) & 15) as i64, (date & 31) as i64);
    days_from_civil(y, m.clamp(1, 12), d.max(1)) * 86_400 + (time >> 11) as i64 * 3600 + ((time >> 5) & 63) as i64 * 60 + (time & 31) as i64 * 2
}

struct Entry {
    name: String,
    is_dir: bool,
    deleted: bool,
    first: u32,
    size: u32,
    mtime: i64,
}

pub struct Fat<S: Source> {
    src: S,
    kind: Kind,
    cluster: u64,
    /// byte offset of the first data cluster (cluster number 2)
    data_start: u64,
    clusters: u32,
    root_cluster: u32,
    /// FAT16 only: the fixed root folder
    root_start: u64,
    root_len: u64,
    /// the copies of the allocation table (one or two), each with the sectors that could not be read taken from the other copy
    tables: Vec<Vec<u8>>,
    /// which of `tables` the scan follows
    active: usize,
    /// what was decided about the tables and why, for the user
    report: String,
}

/// Which copy of the allocation table to follow. FAT keeps two; after damage they can differ, and the wrong one gives wrong chains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FatTable {
    /// the one under which more live files have a chain that ends where the file's size says (the first on a tie)
    Auto,
    First,
    Second,
}

impl<S: Source> Fat<S> {
    pub fn open(mut src: S) -> io::Result<Fat<S>> {
        let mut b = [0u8; 512];
        src.read_at(0, &mut b)?;
        if b[510] != 0x55 || b[511] != 0xAA || &b[3..11] == b"NTFS    " || &b[3..11] == b"EXFAT   " {
            // FAT32 keeps a copy of its boot sector at sector 6
            let mut copy = [0u8; 512];
            if src.read_at(6 * 512, &mut copy).is_ok() && copy[510] == 0x55 && copy[511] == 0xAA && &copy[0x52..0x5A] == b"FAT32   " && le16(&copy, 0x0B) == 512 {
                b = copy;
            } else {
                return Err(bad("not a FAT volume"));
            }
        }
        let bps = le16(&b, 0x0B) as u64;
        let spc = b[0x0D] as u64;
        let reserved = le16(&b, 0x0E) as u64;
        let nfats = b[0x10] as u64;
        let root_entries = le16(&b, 0x11) as u64;
        let total = if le16(&b, 0x13) != 0 { le16(&b, 0x13) as u64 } else { le32(&b, 0x20) as u64 };
        let fat_sectors = if le16(&b, 0x16) != 0 { le16(&b, 0x16) as u64 } else { le32(&b, 0x24) as u64 };
        if !(512..=4096).contains(&bps) || !bps.is_power_of_two() || spc == 0 || !spc.is_power_of_two() || nfats == 0 || fat_sectors == 0 || total == 0 {
            return Err(bad("not a FAT volume (bad boot sector values)"));
        }
        let root_sectors = (root_entries * 32).div_ceil(bps);
        let data_sector = reserved + nfats * fat_sectors + root_sectors;
        if data_sector >= total {
            return Err(bad("not a FAT volume (no room for data)"));
        }
        let clusters = ((total - data_sector) / spc) as u32;
        let kind = if clusters < 4085 {
            Kind::Fat12
        } else if clusters < 65525 {
            Kind::Fat16
        } else {
            Kind::Fat32
        };
        // every copy of the table, read around damage; a sector one copy cannot give is taken from the other
        let mut tables: Vec<Vec<u8>> = Vec::new();
        let mut unreadable: Vec<Vec<(u64, u64)>> = Vec::new();
        for k in 0..nfats.min(2) {
            let at = (reserved + k * fat_sectors) * bps;
            let mut table = vec![0u8; (fat_sectors * bps) as usize];
            let bad = crate::source::read_best_effort(&mut src, at, &mut table, 512);
            unreadable.push(bad.into_iter().map(|(o, l)| (o - at, l)).collect());
            tables.push(table);
        }
        if tables.len() == 2 {
            let (a, b) = tables.split_at_mut(1);
            let (first, second) = (&mut a[0], &mut b[0]);
            let covered = |ranges: &[(u64, u64)], o: u64, l: u64| ranges.iter().any(|&(s, n)| s < o + l && o < s + n);
            for &(o, l) in &unreadable[0] {
                if !covered(&unreadable[1], o, l) {
                    first[o as usize..(o + l) as usize].copy_from_slice(&second[o as usize..(o + l) as usize]);
                }
            }
            for &(o, l) in &unreadable[1] {
                if !covered(&unreadable[0], o, l) {
                    second[o as usize..(o + l) as usize].copy_from_slice(&first[o as usize..(o + l) as usize]);
                }
            }
        }
        let mut vol = Fat {
            src,
            kind,
            cluster: bps * spc,
            data_start: data_sector * bps,
            clusters,
            root_cluster: if kind == Kind::Fat32 { le32(&b, 0x2C) } else { 0 },
            root_start: (reserved + nfats * fat_sectors) * bps,
            root_len: root_sectors * bps,
            tables,
            active: 0,
            report: String::new(),
        };
        vol.set_table(FatTable::Auto)?;
        Ok(vol)
    }

    /// Chooses the copy of the allocation table to follow (see [`FatTable`]) and says what it found in [`Fat::table_report`].
    pub fn set_table(&mut self, which: FatTable) -> io::Result<()> {
        let n = self.tables.len();
        match which {
            FatTable::First => {
                self.active = 0;
                self.report = "following the first FAT, as asked".into();
            }
            FatTable::Second => {
                if n < 2 {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "this volume has only one FAT"));
                }
                self.active = 1;
                self.report = "following the second FAT, as asked".into();
            }
            FatTable::Auto if n < 2 => {
                self.active = 0;
                self.report = "the volume has one FAT".into();
            }
            FatTable::Auto if self.tables[0] == self.tables[1] => {
                self.active = 0;
                self.report = "the two FATs are the same".into();
            }
            FatTable::Auto => {
                // follow each copy through the live files and count the chains that hold together
                let mut score = [0i64; 2];
                for (i, s) in score.iter_mut().enumerate() {
                    self.active = i;
                    if let Ok(scan) = self.scan_inner(false, &mut |_, _| true) {
                        for f in scan.items.iter().filter(|f| !f.is_dir && !f.deleted) {
                            *s += if matches!(f.data, Data::Runs(_) | Data::None) { 1 } else { -1 };
                        }
                    }
                }
                self.active = if score[1] > score[0] { 1 } else { 0 };
                self.report = format!("the two FATs differ: {} live files have a sound chain under the first, {} under the second; following the {}", score[0], score[1], if self.active == 0 { "first" } else { "second" });
            }
        }
        Ok(())
    }

    /// What was decided about the two copies of the allocation table, and why.
    pub fn table_report(&self) -> &str {
        &self.report
    }

    fn table(&self) -> &[u8] {
        &self.tables[self.active]
    }

    /// Which clusters are in use, for the signature search.
    pub fn carve_map(&mut self) -> io::Result<CarveMap> {
        let mut used = vec![0u8; (self.clusters as usize).div_ceil(8)];
        for i in 0..self.clusters {
            if self.entry(i + 2) != 0 {
                used[(i / 8) as usize] |= 1 << (i % 8);
            }
        }
        Ok(CarveMap { start: self.data_start, cluster: self.cluster, count: self.clusters as u64, used })
    }

    pub(crate) fn geometry(&self) -> (u64, i64) {
        (self.cluster, self.data_start as i64 - 2 * self.cluster as i64)
    }

    pub fn source(&mut self) -> &mut S {
        &mut self.src
    }

    pub fn kind(&self) -> &'static str {
        match self.kind {
            Kind::Fat12 => "FAT12",
            Kind::Fat16 => "FAT16",
            Kind::Fat32 => "FAT32",
        }
    }

    fn entry(&self, c: u32) -> u32 {
        match self.kind {
            Kind::Fat32 => self.table().get(c as usize * 4..c as usize * 4 + 4).map_or(0x0FFF_FFF7, |x| le32(x, 0) & 0x0FFF_FFFF),
            Kind::Fat16 => self.table().get(c as usize * 2..c as usize * 2 + 2).map_or(0xFFF7, |x| le16(x, 0) as u32),
            Kind::Fat12 => {
                let at = c as usize + c as usize / 2;
                self.table().get(at..at + 2).map_or(0xFF7, |x| {
                    let v = le16(x, 0) as u32;
                    if c.is_multiple_of(2) {
                        v & 0xFFF
                    } else {
                        v >> 4
                    }
                })
            }
        }
    }

    fn end_of_chain(&self, v: u32) -> bool {
        match self.kind {
            Kind::Fat32 => v >= 0x0FFF_FFF8,
            Kind::Fat16 => v >= 0xFFF8,
            Kind::Fat12 => v >= 0xFF8,
        }
    }

    fn valid(&self, c: u32) -> bool {
        c >= 2 && c < self.clusters + 2
    }

    fn offset(&self, c: u32) -> u64 {
        self.data_start + (c as u64 - 2) * self.cluster
    }

    /// The clusters of a live chain, or None when it is broken or loops.
    fn chain(&self, first: u32) -> Option<Vec<u32>> {
        let mut out = Vec::new();
        let mut c = first;
        while self.valid(c) {
            out.push(c);
            if out.len() > self.clusters as usize {
                return None;
            }
            let next = self.entry(c);
            if self.end_of_chain(next) {
                return Some(out);
            }
            c = next;
        }
        None
    }

    fn read_clusters(&mut self, list: &[u32]) -> io::Result<Vec<u8>> {
        let mut out = vec![0u8; list.len() * self.cluster as usize];
        for (i, &c) in list.iter().enumerate() {
            let at = self.offset(c);
            self.src.read_at(at, &mut out[i * self.cluster as usize..(i + 1) * self.cluster as usize])?;
        }
        Ok(out)
    }

    fn parse_dir(buf: &[u8]) -> Vec<Entry> {
        let mut out = Vec::new();
        let n = buf.len() / 32;
        for i in 0..n {
            let e = &buf[i * 32..i * 32 + 32];
            if e[0] == 0 {
                break;
            }
            let attr = e[11];
            if attr == 0x0F || attr & 0x08 != 0 {
                continue;
            }
            let deleted = e[0] == 0xE5;
            let checksum = |first: u8| {
                let mut raw = [0u8; 11];
                raw.copy_from_slice(&e[..11]);
                raw[0] = first;
                raw.iter().fold(0u8, |s, &c| s.rotate_right(1).wrapping_add(c))
            };
            // Long name parts sit in front of the short entry, nearest part first. A deleted entry lost its first
            // character, so the check value cannot be recomputed; the parts all carry the same one, and exactly one first
            // character fits it, which also gives the lost character back.
            let mut target: Option<u8> = (!deleted).then(|| checksum(e[0]));
            let mut units: Vec<u16> = Vec::new();
            let mut j = i;
            while j > 0 {
                let p = &buf[(j - 1) * 32..j * 32];
                if p[11] != 0x0F || (deleted && p[0] != 0xE5) {
                    break;
                }
                match target {
                    Some(t) if p[13] != t => break,
                    None => target = Some(p[13]),
                    _ => {}
                }
                for r in [1..11, 14..26, 28..32] {
                    for k in r.step_by(2) {
                        units.push(le16(p, k));
                    }
                }
                j -= 1;
            }
            let lost_first = if deleted && !units.is_empty() { target.and_then(|t| (0..=255u8).find(|&b| checksum(b) == t)) } else { None };
            // walking backwards meets part 1 first, so the units are already in reading order
            let long: Option<String> = (!units.is_empty()).then(|| {
                let stop = units.iter().position(|&u| u == 0 || u == 0xFFFF).unwrap_or(units.len());
                String::from_utf16_lossy(&units[..stop])
            });
            let name = long.unwrap_or_else(|| {
                let mut raw = e[..11].to_vec();
                if raw[0] == 0x05 {
                    raw[0] = 0xE5;
                }
                if deleted {
                    raw[0] = lost_first.filter(|b| b.is_ascii_graphic()).unwrap_or(b'_');
                }
                let lower = |s: &[u8], on: bool| s.iter().map(|&c| if on { c.to_ascii_lowercase() } else { c }).collect::<Vec<u8>>();
                let base = lower(&raw[..8], e[12] & 0x08 != 0);
                let ext = lower(&raw[8..11], e[12] & 0x10 != 0);
                let base: String = base.iter().map(|&c| c as char).collect::<String>().trim_end().to_string();
                let ext: String = ext.iter().map(|&c| c as char).collect::<String>().trim_end().to_string();
                if ext.is_empty() {
                    base
                } else {
                    format!("{base}.{ext}")
                }
            });
            if name == "." || name == ".." {
                continue;
            }
            let first = ((le16(e, 0x14) as u32) << 16) | le16(e, 0x1A) as u32;
            out.push(Entry { name, is_dir: attr & 0x10 != 0, deleted, first, size: le32(e, 0x1C), mtime: dos_time(le16(e, 0x18), le16(e, 0x16)) });
        }
        out
    }

    /// The first `need` free clusters from `first` on, in order, as runs, and how many in-use clusters lay in between. A deleted
    /// file's own clusters are free again, and a live file's are not, so a file that was stored around live files comes out
    /// whole; two deleted files that were interleaved cannot be told apart this way (the result is only ever called `likely`).
    fn free_walk(&self, first: u32, need: u64) -> Option<(Vec<Run>, u64)> {
        let mut runs: Vec<Run> = Vec::new();
        let (mut got, mut skipped) = (0u64, 0u64);
        let mut c = first;
        while got < need {
            if !self.valid(c) {
                return None;
            }
            if self.entry(c) == 0 {
                match runs.last_mut() {
                    Some(r) if r.lcn.unwrap() + r.len == c as u64 => r.len += 1,
                    _ => runs.push(Run { vcn: got, lcn: Some(c as u64), len: 1 }),
                }
                got += 1;
            } else {
                skipped += 1;
            }
            c += 1;
        }
        Some((runs, skipped))
    }

    fn rate(&self, runs: &[Run], live: bool) -> (Rating, String) {
        if live {
            return (Rating::Intact, String::new());
        }
        let (mut total, mut free) = (0u64, 0u64);
        for r in runs {
            if let Some(l) = r.lcn {
                for c in l..l + r.len {
                    total += 1;
                    if self.valid(c as u32) && self.entry(c as u32) == 0 {
                        free += 1;
                    }
                }
            }
        }
        let note = "FAT keeps only the first cluster of a deleted file; the rest is assumed to follow it".to_string();
        if free == total {
            (Rating::Likely, note)
        } else if free == 0 {
            (Rating::Overwritten, format!("all {total} clusters are in use now"))
        } else {
            (Rating::Partly, format!("{} of {total} clusters are in use now", total - free))
        }
    }

    pub fn scan(&mut self) -> io::Result<Scan> {
        self.scan_inner(false, &mut |_, _| true)
    }

    /// [`Fat::scan`], and then a look at every cluster of the volume for folders nothing lists any more (the root folder
    /// was wiped, or the entry naming the folder was overwritten). They are listed under `$Lost/dir-<cluster>` with
    /// their contents, deleted entries included. `progress(done, total)` is in bytes; it returns false to cancel.
    pub fn scan_deep(&mut self, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        self.scan_inner(true, progress)
    }

    /// Clusters that begin like a folder: a "." entry that names this very cluster, then "..". Returns each with the
    /// cluster of its parent as ".." says it (0 for the root folder).
    fn find_folders(&mut self, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Vec<(u32, u32)>> {
        let per = ((1u64 << 20) / self.cluster).max(1) as u32;
        let mut buf = vec![0u8; (per as u64 * self.cluster) as usize];
        let mut found = Vec::new();
        let mut c = 2u32;
        let total = self.clusters as u64 * self.cluster;
        while c < self.clusters + 2 {
            let n = per.min(self.clusters + 2 - c);
            let bytes = (n as u64 * self.cluster) as usize;
            let at = self.offset(c);
            crate::source::read_best_effort(&mut self.src, at, &mut buf[..bytes], 512);
            for i in 0..n {
                let h = &buf[(i as u64 * self.cluster) as usize..][..64];
                let dot = &h[..32];
                let dotdot = &h[32..64];
                let is_dir = |e: &[u8]| e[11] & 0x10 != 0 && e[11] != 0x0F;
                if dot[0] == b'.' && dot[1..11].iter().all(|&b| b == b' ') && is_dir(dot) && dotdot[..2] == *b".." && dotdot[2..11].iter().all(|&b| b == b' ') && is_dir(dotdot) {
                    let first = |e: &[u8]| (le16(e, 0x14) as u32) << 16 | le16(e, 0x1A) as u32;
                    let first = |e: &[u8]| if self.kind == Kind::Fat32 { first(e) } else { le16(e, 0x1A) as u32 };
                    if first(dot) == c + i {
                        found.push((c + i, first(dotdot)));
                    }
                }
            }
            c += n;
            if !progress((c as u64 - 2) * self.cluster, total) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
        }
        Ok(found)
    }

    fn scan_inner(&mut self, deep: bool, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        let mut scan = Scan::default();
        let root = if self.kind != Kind::Fat32 {
            let mut buf = vec![0u8; self.root_len as usize];
            self.src.read_at(self.root_start, &mut buf)?;
            buf
        } else {
            let list = self.chain(self.root_cluster).ok_or_else(|| bad("the root folder's chain is broken"))?;
            self.read_clusters(&list)?
        };
        let mut stack: Vec<(Vec<u8>, String, bool, usize)> = vec![(root, String::new(), false, 0)];
        let mut visited = std::collections::HashSet::new();
        let mut id = 0u64;
        let mut lost: Option<Vec<(u32, u32)>> = None;
        loop {
        while let Some((buf, prefix, parent_deleted, depth)) = stack.pop() {
            for e in Self::parse_dir(&buf) {
                scan.records += 1;
                let deleted = e.deleted || parent_deleted;
                let path = if prefix.is_empty() { e.name.clone() } else { format!("{prefix}/{}", e.name) };
                id += 1;
                if e.is_dir {
                    if self.valid(e.first) && depth < 32 && visited.insert(e.first) {
                        let list = if deleted { Some(vec![e.first]) } else { self.chain(e.first) };
                        if let Some(list) = list {
                            if let Ok(sub) = self.read_clusters(&list) {
                                // a reused folder cluster no longer starts with "." and ".."
                                if sub.len() >= 64 && sub[0] == b'.' && sub[32] == b'.' && sub[33] == b'.' {
                                    stack.push((sub, path.clone(), deleted, depth + 1));
                                } else if deleted {
                                    scan.damaged_records += 1;
                                }
                            }
                        }
                    }
                    scan.items.push(Found { id, path, name: e.name, size: 0, mtime: e.mtime, is_dir: true, deleted, rating: Rating::Intact, note: String::new(), data: Data::None });
                    continue;
                }
                let (data, rating, note) = if e.size == 0 {
                    (Data::None, Rating::Intact, String::new())
                } else if !self.valid(e.first) {
                    (Data::Unsupported("no valid first cluster"), Rating::Unknown, "the entry has no usable first cluster".into())
                } else if !deleted {
                    match self.chain(e.first) {
                        Some(list) if list.len() as u64 * self.cluster >= e.size as u64 => {
                            let mut runs: Vec<Run> = Vec::new();
                            for (i, &c) in list.iter().enumerate() {
                                match runs.last_mut() {
                                    Some(r) if r.lcn.unwrap() + r.len == c as u64 => r.len += 1,
                                    _ => runs.push(Run { vcn: i as u64, lcn: Some(c as u64), len: 1 }),
                                }
                            }
                            (Data::Runs(runs), Rating::Intact, String::new())
                        }
                        _ => (Data::Unsupported("the cluster chain is broken"), Rating::Unknown, "the cluster chain is broken or shorter than the size".into()),
                    }
                } else {
                    let need = (e.size as u64).div_ceil(self.cluster);
                    if e.first as u64 + need > self.clusters as u64 + 2 {
                        (Data::Unsupported("runs past the end of the volume"), Rating::Unknown, "the first cluster plus the size leave the volume".into())
                    } else if self.entry(e.first) != 0 {
                        // the first cluster belongs to another file now: the start of the file is gone
                        let runs = vec![Run { vcn: 0, lcn: Some(e.first as u64), len: need }];
                        let (r, n) = self.rate(&runs, false);
                        (Data::Runs(runs), r, n)
                    } else {
                        match self.free_walk(e.first, need) {
                            Some((runs, skipped)) => {
                                let note = if skipped == 0 {
                                    "FAT keeps only the first cluster of a deleted file; the rest is assumed to follow it".to_string()
                                } else {
                                    format!("FAT keeps only the first cluster of a deleted file; the next free clusters are assumed to be the rest, skipping {skipped} that other files use")
                                };
                                (Data::Runs(runs), Rating::Likely, note)
                            }
                            None => (Data::Unsupported("not enough free clusters after the first"), Rating::Unknown, "there are fewer free clusters after the first one than the file needs".into()),
                        }
                    }
                };
                scan.items.push(Found { id, path, name: e.name, size: e.size as u64, mtime: e.mtime, is_dir: false, deleted, rating, note, data });
            }
        }
            if !deep {
                break;
            }
            if lost.is_none() {
                lost = Some(self.find_folders(progress)?);
            }
            // a folder found by its first cluster that no listing reached: start a new tree there. A folder whose parent is
            // also unlisted is left for the parent's own entries to reach; if they do not, the next round takes it.
            let all: std::collections::HashSet<u32> = lost.as_ref().unwrap().iter().map(|l| l.0).collect();
            let unreached: Vec<(u32, u32)> = lost.as_ref().unwrap().iter().copied().filter(|l| !visited.contains(&l.0)).collect();
            let roots: Vec<(u32, u32)> = if unreached.iter().any(|l| !all.contains(&l.1) || !unreached.iter().any(|u| u.0 == l.1)) {
                unreached.iter().copied().filter(|l| !unreached.iter().any(|u| u.0 == l.1)).collect()
            } else {
                unreached.iter().copied().take(1).collect() // a loop of folders pointing at each other: break it anywhere
            };
            if roots.is_empty() {
                break;
            }
            for (c, _) in roots {
                visited.insert(c);
                let list = self.chain(c).unwrap_or_else(|| vec![c]);
                if let Ok(sub) = self.read_clusters(&list) {
                    // listed by nothing: a folder whose own clusters are free is a deleted one
                    let gone = self.entry(c) == 0;
                    stack.push((sub, format!("$Lost/dir-{c}"), gone, 1));
                }
            }
        }
        Ok(scan)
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
                let (cluster, start) = (self.cluster, self.data_start);
                report = copy_runs(&mut self.src, runs, f.size, cluster, &|c| start + (c - 2) * cluster, &mut out)?;
            }
        }
        out.flush()?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem(Vec<u8>);
    impl Source for Mem {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }
        fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
            let (o, e) = (off as usize, off as usize + buf.len());
            buf.copy_from_slice(self.0.get(o..e).ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "past the end"))?);
            Ok(())
        }
    }

    /// A 100-sector FAT12 volume: 1 reserved sector, one 2-sector FAT, a 1-sector root folder (16 entries), then data.
    fn floppy() -> Vec<u8> {
        let mut d = vec![0u8; 100 * 512];
        d[3..11].copy_from_slice(b"MSDOS5.0");
        d[0x0B..0x0D].copy_from_slice(&512u16.to_le_bytes());
        d[0x0D] = 1;
        d[0x0E..0x10].copy_from_slice(&1u16.to_le_bytes());
        d[0x10] = 1;
        d[0x11..0x13].copy_from_slice(&16u16.to_le_bytes());
        d[0x13..0x15].copy_from_slice(&100u16.to_le_bytes());
        d[0x16..0x18].copy_from_slice(&2u16.to_le_bytes());
        d[510] = 0x55;
        d[511] = 0xAA;
        // FAT12: entries 0, 1 reserved; file KEEP.TXT = clusters 2 -> 3 -> end; DELETED = clusters 4, 5 (chain emptied)
        let fat = 512;
        let set = |d: &mut Vec<u8>, c: usize, v: u16| {
            let at = fat + c + c / 2;
            let cur = u16::from_le_bytes([d[at], d[at + 1]]);
            let new = if c.is_multiple_of(2) { (cur & 0xF000) | v } else { (cur & 0x000F) | (v << 4) };
            d[at..at + 2].copy_from_slice(&new.to_le_bytes());
        };
        set(&mut d, 0, 0xFF8);
        set(&mut d, 1, 0xFFF);
        set(&mut d, 2, 3);
        set(&mut d, 3, 0xFFF);
        let root = 512 * 3;
        let entry = |d: &mut Vec<u8>, i: usize, name: &[u8; 11], first: u16, size: u32| {
            let e = root + i * 32;
            d[e..e + 11].copy_from_slice(name);
            d[e + 0x1A..e + 0x1C].copy_from_slice(&first.to_le_bytes());
            d[e + 0x1C..e + 0x20].copy_from_slice(&size.to_le_bytes());
        };
        entry(&mut d, 0, b"KEEP    TXT", 2, 700);
        entry(&mut d, 1, b"\xE5ONE    TXT", 4, 900);
        // data starts at sector 4: cluster 2 is sector 4
        let data = 512 * 4;
        d[data..data + 700].fill(b'k');
        d[data + 1024..data + 1024 + 900].fill(b'g');
        d
    }

    #[test]
    fn fat12_live_and_deleted_files() {
        let mut v = Fat::open(Mem(floppy())).unwrap();
        assert_eq!(v.kind(), "FAT12");
        let scan = v.scan().unwrap();
        let keep = scan.items.iter().find(|f| f.name == "KEEP.TXT" || f.name == "keep.txt").expect("the live file");
        assert!(!keep.deleted && keep.size == 700 && keep.rating == Rating::Intact);
        let gone = scan.items.iter().find(|f| f.deleted).expect("the deleted file");
        assert_eq!(gone.size, 900);
        assert_eq!(gone.rating, Rating::Likely);
        let dir = std::env::temp_dir().join(format!("totality-fat12-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let r = v.recover(gone, &dir.join("gone.txt")).unwrap();
        assert_eq!(r.missing, 0);
        assert_eq!(std::fs::read(dir.join("gone.txt")).unwrap(), vec![b'g'; 900]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn set12(d: &mut [u8], c: usize, v: u16) {
        let at = 512 + c + c / 2;
        let cur = u16::from_le_bytes([d[at], d[at + 1]]);
        let new = if c.is_multiple_of(2) { (cur & 0xF000) | v } else { (cur & 0x000F) | (v << 4) };
        d[at..at + 2].copy_from_slice(&new.to_le_bytes());
    }

    /// A deleted file stored in clusters 4, 6 and 7 with a live file in cluster 5 between them: skipping the live cluster
    /// gives the whole file back, where reading three clusters in a row would give part of the live file instead.
    #[test]
    fn a_deleted_file_stored_around_a_live_one() {
        let mut d = floppy();
        let root = 512 * 3;
        // the deleted entry: first cluster 4, 1500 bytes (three clusters of 512)
        d[root + 32 + 0x1A..root + 32 + 0x1C].copy_from_slice(&4u16.to_le_bytes());
        d[root + 32 + 0x1C..root + 32 + 0x20].copy_from_slice(&1500u32.to_le_bytes());
        // a live file of one cluster at 5
        let e = root + 64;
        d[e..e + 11].copy_from_slice(b"LIVE    TXT");
        d[e + 0x1A..e + 0x1C].copy_from_slice(&5u16.to_le_bytes());
        d[e + 0x1C..e + 0x20].copy_from_slice(&300u32.to_le_bytes());
        set12(&mut d, 5, 0xFFF);
        let data = |c: usize| 2048 + (c - 2) * 512;
        d[data(4)..data(4) + 512].fill(b'a');
        d[data(5)..data(5) + 300].fill(b'L');
        d[data(6)..data(6) + 512].fill(b'b');
        d[data(7)..data(7) + 476].fill(b'c');

        let mut v = Fat::open(Mem(d)).unwrap();
        let scan = v.scan().unwrap();
        let gone = scan.items.iter().find(|f| f.deleted).expect("the deleted file");
        assert_eq!(gone.rating, Rating::Likely);
        assert!(gone.note.contains("skipping 1"), "{}", gone.note);
        let dir = std::env::temp_dir().join(format!("totality-fat-around-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let r = v.recover(gone, &dir.join("gone.txt")).unwrap();
        assert_eq!(r.missing, 0);
        let got = std::fs::read(dir.join("gone.txt")).unwrap();
        let mut want = vec![b'a'; 512];
        want.extend(vec![b'b'; 512]);
        want.extend(vec![b'c'; 476]);
        assert_eq!(got, want);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
