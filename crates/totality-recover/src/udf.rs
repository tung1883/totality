//! UDF (the file system of DVDs, Blu-ray discs and many USB and image files): lists the files, deleted ones included, and copies them
//! out. Read-only. Covers UDF 1.02 to 2.60 on media with an ordinary physical partition. Not covered: the virtual partition of
//! write-once and rewritable media, the sparing partition, the metadata partition of UDF 2.50 and later, and chains of file entries
//! (those are reported as unsupported, not guessed).
//!
//! Deleting a file in UDF sets the "deleted" flag of its entry in the folder and frees its space in the space bitmap; what else is
//! cleared depends on the program: some leave the file's entry and data in place, some also zero the folder entry's pointer to the file.
//! A deleted entry whose file entry still reads is listed with its data; one whose pointer is gone is listed by name only. The deep search
//! also looks at every sector of the partition for file entries no folder points to.
use crate::carve::CarveMap;
use crate::fat::days_from_civil;
use crate::source::Source;
use crate::{copy_runs, create_new, Data, Found, Rating, Report, Run, Scan};
use std::collections::HashSet;
use std::io::{self, Write};
use std::path::Path;

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}
fn le16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map_or(0, |x| u16::from_le_bytes(x.try_into().unwrap()))
}
fn le32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map_or(0, |x| u32::from_le_bytes(x.try_into().unwrap()))
}
fn le64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map_or(0, |x| u64::from_le_bytes(x.try_into().unwrap()))
}

const TAG_AVDP: u16 = 2;
const TAG_PD: u16 = 5;
const TAG_LVD: u16 = 6;
const TAG_FSD: u16 = 256;
const TAG_FID: u16 = 257;
const TAG_FE: u16 = 261;
const TAG_SBD: u16 = 264;
const TAG_EFE: u16 = 266;

/// The descriptor tag every UDF structure starts with: its id, when its checksum (the sum of the other 15 bytes) is right and, if given,
/// its location field says `expect`.
fn tag(b: &[u8], expect: Option<u32>) -> Option<u16> {
    if b.len() < 16 {
        return None;
    }
    let sum = b[..16].iter().enumerate().filter(|&(i, _)| i != 4).fold(0u8, |s, (_, &x)| s.wrapping_add(x));
    (sum == b[4] && expect.is_none_or(|e| le32(b, 12) == e)).then(|| le16(b, 0))
}

/// A timestamp of 12 bytes: type and zone, year, month, day, hour, minute, second, and fractions.
fn time(b: &[u8]) -> i64 {
    if b.len() < 12 {
        return 0;
    }
    let year = i16::from_le_bytes([b[2], b[3]]) as i64;
    if !(1970..=2200).contains(&year) || b[4] == 0 || b[4] > 12 || b[5] == 0 {
        return 0;
    }
    days_from_civil(year, b[4] as i64, b[5] as i64) * 86_400 + b[6] as i64 * 3600 + b[7] as i64 * 60 + b[8] as i64
}

/// A name as UDF stores it: a byte that says 8 or 16 bits per character, then the characters (16 bits are big-endian).
fn dstring(b: &[u8]) -> String {
    match b.first() {
        Some(8) => b[1..].iter().map(|&c| c as char).collect(),
        Some(16) => String::from_utf16_lossy(&b[1..].chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        _ => String::from_utf8_lossy(b).into_owned(),
    }
}

/// One file entry, read.
struct Entry {
    dir: bool,
    size: u64,
    mtime: i64,
    data: Data,
    /// extents as `(first block of the volume, blocks)` for the rating; `None` for a hole
    blocks: Vec<(u64, u64)>,
}

struct Fid {
    name: String,
    dir: bool,
    deleted: bool,
    /// logical block of the file's entry in the partition, and whether the pointer is gone (zeroed)
    icb: u64,
    pointer_gone: bool,
}

/// A partition descriptor, read: its number, the first sector and the length of the partition, and the descriptor itself.
type PartitionDescriptor = (u16, u64, u64, Vec<u8>);

pub struct Udf<S: Source> {
    src: S,
    bs: u64,
    /// the partition: its first sector and its length in blocks
    part_start: u64,
    part_len: u64,
    root: u64,
    /// bit set = free, one bit per block of the partition (when the volume has a space bitmap)
    free: Option<Vec<u8>>,
}

impl<S: Source> Udf<S> {
    pub fn open(mut src: S) -> io::Result<Udf<S>> {
        // the anchor lies at sector 256, whatever the sector size, and again 256 sectors before the end
        let mut found = None;
        for bs in [2048u64, 512, 1024, 4096] {
            let mut head = [0u8; 512];
            let last = (src.len() / bs).saturating_sub(256);
            for sector in [256u64, last] {
                if sector * bs + 512 <= src.len() && src.read_at(sector * bs, &mut head).is_ok() && tag(&head, Some(sector as u32)) == Some(TAG_AVDP) {
                    found = Some((bs, head));
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        let (bs, avdp) = found.ok_or_else(|| bad("not a UDF volume"))?;
        // the sequence of volume descriptors: main extent, then the reserve one
        let (mut part, mut lvd): (Option<PartitionDescriptor>, Option<Vec<u8>>) = (None, None);
        for ext in [8usize, 16] {
            let (len, loc) = ((le32(&avdp, ext) & 0x3FFF_FFFF) as u64, le32(&avdp, ext + 4) as u64);
            for s in 0..(len / bs).min(256) {
                let mut d = vec![0u8; bs as usize];
                if (loc + s + 1) * bs > src.len() || src.read_at((loc + s) * bs, &mut d).is_err() {
                    break;
                }
                match tag(&d, Some((loc + s) as u32)) {
                    Some(TAG_PD) if part.is_none() => part = Some((le16(&d, 22), le32(&d, 188) as u64, le32(&d, 192) as u64, d)),
                    Some(TAG_LVD) if lvd.is_none() => lvd = Some(d),
                    Some(8) => break,
                    _ => {}
                }
            }
            if part.is_some() && lvd.is_some() {
                break;
            }
        }
        let (Some((pnum, part_start, part_len, pd)), Some(lvd)) = (part, lvd) else { return Err(bad("the volume descriptors of the UDF volume are missing or damaged")) };
        if le32(&lvd, 212) as u64 != bs {
            return Err(bad("the logical block size is not the sector size"));
        }
        // the partition maps: only an ordinary physical partition is understood
        let (maps, mut p) = (le32(&lvd, 268), 440usize);
        for _ in 0..maps.min(8) {
            let (kind, len) = (lvd.get(p).copied().unwrap_or(0), lvd.get(p + 1).copied().unwrap_or(0) as usize);
            if kind != 1 || len < 6 || le16(&lvd, p + 4) != pnum {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "this UDF volume uses a virtual, sparable or metadata partition (rewritable or sequential media, or UDF 2.50 and later), which this version cannot read"));
            }
            p += len;
        }
        if part_start * bs >= src.len() {
            return Err(bad("the partition lies outside the source"));
        }
        let part_len = part_len.min(src.len() / bs - part_start);
        let mut vol = Udf { src, bs, part_start, part_len, root: 0, free: None };
        // the file set descriptor names the root folder
        let (fsd_loc, _) = (le32(&lvd, 252) as u64, le32(&lvd, 248));
        let mut fsd = vec![0u8; bs as usize];
        vol.read_block(fsd_loc, &mut fsd)?;
        if tag(&fsd, None) != Some(TAG_FSD) {
            return Err(bad("the file set descriptor is missing"));
        }
        vol.root = le32(&fsd, 404) as u64;
        // the partition header says where the space bitmap is
        let (bm_len, bm_pos) = ((le32(&pd, 184 + 8) & 0x3FFF_FFFF) as u64, le32(&pd, 184 + 12) as u64);
        if (24..=1 << 26).contains(&bm_len) {
            let mut d = vec![0u8; bm_len.div_ceil(bs) as usize * bs as usize];
            if vol.read_block(bm_pos, &mut d).is_ok() && tag(&d, None) == Some(TAG_SBD) {
                let bytes = (le32(&d, 20) as usize).min(d.len() - 24);
                vol.free = Some(d[24..24 + bytes].to_vec());
            }
        }
        Ok(vol)
    }

    pub fn source(&mut self) -> &mut S {
        &mut self.src
    }

    pub(crate) fn geometry(&self) -> (u64, i64) {
        (self.bs, 0)
    }

    /// Reads from the block `lbn` of the partition, as many blocks as `buf` holds.
    fn read_block(&mut self, lbn: u64, buf: &mut [u8]) -> io::Result<()> {
        if lbn >= self.part_len {
            return Err(bad("a block outside the partition"));
        }
        self.src.read_at((self.part_start + lbn) * self.bs, buf)
    }

    /// Which of the blocks `(first block of the volume, count)` are free according to the space bitmap: `(free, in use)`; `None` without a bitmap.
    fn free_blocks(&self, blocks: &[(u64, u64)]) -> Option<(u64, u64)> {
        let bm = self.free.as_ref()?;
        let (mut free, mut used) = (0, 0);
        for &(first, n) in blocks {
            for b in first..first + n {
                let bit = b.checked_sub(self.part_start).filter(|&x| x < self.part_len)?;
                if bm.get((bit / 8) as usize).is_some_and(|x| x >> (bit % 8) & 1 != 0) {
                    free += 1;
                } else {
                    used += 1;
                }
            }
        }
        Some((free, used))
    }

    /// The file entry at block `lbn` of the partition, if one that holds together lies there.
    fn entry(&mut self, lbn: u64) -> Option<Entry> {
        let mut d = vec![0u8; self.bs as usize];
        self.read_block(lbn, &mut d).ok()?;
        let extended = match tag(&d, Some(lbn as u32))? {
            TAG_FE => false,
            TAG_EFE => true,
            _ => return None,
        };
        let (file_type, flags) = (d[27], le16(&d, 34));
        let (size, mtime) = (le64(&d, 56), time(d.get(if extended { 92 } else { 84 }..)?));
        let (l_ea, l_ad) = if extended { (le32(&d, 208) as usize, le32(&d, 212) as usize) } else { (le32(&d, 168) as usize, le32(&d, 172) as usize) };
        let start = if extended { 216 } else { 176 } + l_ea;
        let ads = d.get(start..start.checked_add(l_ad)?)?;
        let dir = file_type == 4;
        if !matches!(file_type, 0 | 4 | 5) {
            return None;
        }
        let (data, blocks) = match flags & 7 {
            // the data is inside the entry
            3 => (Data::Resident(ads[..(size as usize).min(ads.len())].to_vec()), Vec::new()),
            kind @ (0 | 1) => {
                let step = if kind == 0 { 8 } else { 16 };
                let mut runs: Vec<Run> = Vec::new();
                let mut blocks = Vec::new();
                let mut vcn = 0u64;
                for ad in ads.chunks_exact(step) {
                    let (raw, pos) = (le32(ad, 0), le32(ad, 4) as u64);
                    let (len, ty) = ((raw & 0x3FFF_FFFF) as u64, raw >> 30);
                    if ty == 3 {
                        return Some(Entry { dir, size, mtime, data: Data::Unsupported("the file's extents continue in another block, which this version cannot follow"), blocks: Vec::new() });
                    }
                    if len == 0 {
                        break;
                    }
                    let n = len.div_ceil(self.bs);
                    if ty == 0 {
                        // the position is a block of the partition (a long descriptor also names the partition: only one is read)
                        if pos + n > self.part_len {
                            return None;
                        }
                        runs.push(Run { vcn, lcn: Some(self.part_start + pos), len: n });
                        blocks.push((self.part_start + pos, n));
                    } else {
                        runs.push(Run { vcn, lcn: None, len: n });
                    }
                    vcn += n;
                }
                (if size == 0 { Data::None } else { Data::Runs(runs) }, blocks)
            }
            _ => return Some(Entry { dir, size, mtime, data: Data::Unsupported("extended allocation descriptors, which this version cannot read"), blocks: Vec::new() }),
        };
        Some(Entry { dir, size, mtime, data, blocks })
    }

    /// The bytes of a folder.
    fn folder_bytes(&mut self, e: &Entry) -> Option<Vec<u8>> {
        match &e.data {
            Data::Resident(b) => Some(b.clone()),
            Data::Runs(runs) => {
                let size = e.size.min(1 << 26) as usize;
                let mut out = vec![0u8; size];
                for r in runs {
                    let Some(l) = r.lcn else { continue };
                    let from = (r.vcn * self.bs) as usize;
                    if from >= size {
                        break;
                    }
                    let n = ((r.len * self.bs) as usize).min(size - from);
                    self.src.read_at(l * self.bs, &mut out[from..from + n]).ok()?;
                }
                Some(out)
            }
            Data::None => Some(Vec::new()),
            _ => None,
        }
    }

    /// The names a folder lists, deleted ones too.
    fn fids(&self, bytes: &[u8]) -> Vec<Fid> {
        let mut out = Vec::new();
        let mut at = 0usize;
        while at + 38 <= bytes.len() {
            let Some(TAG_FID) = tag(&bytes[at..at + 16], None) else { break };
            let (chars, l_fi, l_iu) = (bytes[at + 18], bytes[at + 19] as usize, le16(bytes, at + 36) as usize);
            let total = (38 + l_iu + l_fi + 3) & !3;
            if at + 38 + l_iu + l_fi > bytes.len() {
                break;
            }
            if chars & 0x08 == 0 {
                let (icb_len, icb) = (le32(bytes, at + 20), le32(bytes, at + 24) as u64);
                out.push(Fid { name: dstring(&bytes[at + 38 + l_iu..at + 38 + l_iu + l_fi]), dir: chars & 0x02 != 0, deleted: chars & 0x04 != 0, icb, pointer_gone: icb_len & 0x3FFF_FFFF == 0 && icb == 0 });
            }
            at += total;
        }
        out
    }

    /// The rating and the note of a file that has data in `blocks`.
    fn rate(&self, deleted: bool, blocks: &[(u64, u64)]) -> (Rating, String) {
        if !deleted {
            return (Rating::Intact, String::new());
        }
        match self.free_blocks(blocks) {
            Some((_, 0)) => (Rating::Likely, "a deleted file: its space is still free".into()),
            Some((0, used)) if used > 0 => (Rating::Overwritten, format!("all {used} blocks are in use now")),
            Some((free, used)) => (Rating::Partly, format!("{used} of {} blocks are in use now", free + used)),
            None => (Rating::Likely, "a deleted file; the volume has no space bitmap to say whether its blocks were reused".into()),
        }
    }

    pub fn scan(&mut self) -> io::Result<Scan> {
        let mut scan = Scan::default();
        let mut seen: HashSet<u64> = HashSet::new();
        let mut stack: Vec<(u64, String, bool, usize)> = vec![(self.root, String::new(), false, 0)];
        seen.insert(self.root);
        while let Some((lbn, prefix, parent_deleted, depth)) = stack.pop() {
            let Some(dir) = self.entry(lbn) else { continue };
            let Some(bytes) = self.folder_bytes(&dir) else { continue };
            for f in self.fids(&bytes) {
                scan.records += 1;
                let deleted = f.deleted || parent_deleted;
                let path = if prefix.is_empty() { f.name.clone() } else { format!("{prefix}/{}", f.name) };
                let entry = if f.pointer_gone { None } else { self.entry(f.icb) };
                let id = f.icb;
                let Some(e) = entry else {
                    // a name with nothing behind it
                    scan.damaged_records += u64::from(!f.deleted);
                    if f.deleted || parent_deleted {
                        scan.items.push(Found { id, path, name: f.name, size: 0, mtime: 0, is_dir: f.dir, deleted: true, rating: Rating::Unknown, note: "only the name is left: the folder's pointer to the file is gone, or the file's entry was overwritten".into(), data: Data::Unsupported("the file's entry is gone; only its name is known") });
                    }
                    continue;
                };
                if e.dir {
                    if depth < 64 && seen.insert(f.icb) {
                        stack.push((f.icb, path.clone(), deleted, depth + 1));
                    }
                    scan.items.push(Found { id, path, name: f.name, size: 0, mtime: e.mtime, is_dir: true, deleted, rating: Rating::Intact, note: String::new(), data: Data::None });
                    continue;
                }
                let (rating, note) = if matches!(e.data, Data::Unsupported(_)) { (Rating::Unknown, "its extents cannot be read by this version".to_string()) } else { self.rate(deleted, &e.blocks) };
                scan.items.push(Found { id, path, name: f.name, size: e.size, mtime: e.mtime, is_dir: false, deleted, rating, note, data: e.data });
            }
        }
        Ok(scan)
    }

    /// [`Udf::scan`], and a look at every sector of the partition for file entries no folder lists (a folder that is gone, or one whose entry was
    /// overwritten). They are listed under `$Lost`. `progress(done, total)` is in bytes; it returns false to cancel.
    pub fn scan_deep(&mut self, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        let mut scan = self.scan()?;
        let known: HashSet<u64> = scan.items.iter().map(|f| f.id).collect();
        let total = self.part_len * self.bs;
        let piece = (1u64 << 20) / self.bs * self.bs;
        let mut buf = vec![0u8; piece as usize];
        let mut at = 0u64;
        while at < total {
            let n = piece.min(total - at) as usize;
            crate::source::read_best_effort(&mut self.src, self.part_start * self.bs + at, &mut buf[..n], self.bs.min(512));
            for (i, sector) in buf[..n].chunks_exact(self.bs as usize).enumerate() {
                let lbn = at / self.bs + i as u64;
                if !matches!(le16(sector, 0), TAG_FE | TAG_EFE) || known.contains(&lbn) {
                    continue;
                }
                if let Some(e) = self.entry(lbn) {
                    if e.dir || matches!(e.data, Data::Unsupported(_)) {
                        continue;
                    }
                    let (rating, note) = self.rate(true, &e.blocks);
                    let rating = if rating == Rating::Intact { Rating::Likely } else { rating };
                    scan.items.push(Found { id: lbn, path: format!("$Lost/entry-{lbn}"), name: format!("entry-{lbn}"), size: e.size, mtime: e.mtime, is_dir: false, deleted: true, rating, note: format!("a file entry that no folder lists{}{}", if note.is_empty() { "" } else { "; " }, note), data: e.data });
                }
            }
            at += n as u64;
            if !progress(at, total) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
        }
        Ok(scan)
    }

    /// Which blocks are in use, for the signature search: those the space bitmap does not call free (all of them when the volume has none).
    pub fn carve_map(&mut self) -> io::Result<CarveMap> {
        let count = self.part_len;
        let mut used = vec![0xFFu8; (count as usize).div_ceil(8)];
        if let Some(free) = &self.free {
            for b in 0..count as usize {
                if free.get(b / 8).is_some_and(|x| x >> (b % 8) & 1 != 0) {
                    used[b / 8] &= !(1 << (b % 8));
                }
            }
        }
        Ok(CarveMap { start: self.part_start * self.bs, cluster: self.bs, count, used })
    }

    pub fn recover(&mut self, f: &Found, dest: &Path) -> io::Result<Report> {
        let mut out = create_new(dest)?;
        let mut report = Report::default();
        match &f.data {
            Data::None | Data::Span { .. } => {}
            Data::Resident(bytes) => {
                out.write_all(bytes)?;
                report.written = bytes.len() as u64;
            }
            Data::Unsupported(why) => {
                drop(out);
                let _ = std::fs::remove_file(dest);
                return Err(io::Error::new(io::ErrorKind::Unsupported, format!("{}: {why}", f.name)));
            }
            Data::Compressed { .. } => {
                drop(out);
                let _ = std::fs::remove_file(dest);
                return Err(io::Error::new(io::ErrorKind::Unsupported, format!("{}: compressed data belongs to NTFS only", f.name)));
            }
            Data::Runs(runs) => {
                let bs = self.bs;
                report = copy_runs(&mut self.src, runs, f.size, bs, &|b| b * bs, &mut out)?;
            }
        }
        out.flush()?;
        Ok(report)
    }
}
