//! The whole-volume search of an NTFS volume: file records the table no longer lists (the old table after a quick format,
//! records left behind when the table moved) and folder index blocks, which keep the names of files whose own records are
//! gone. The disk is visited coarse first (see `jump`), unreadable stretches are stepped around, and the work can be saved
//! now and then and resumed.
use super::*;
use crate::jump::Jump;
use crate::source::read_best_effort;
use std::collections::HashSet;
use std::time::Instant;

/// Index blocks are 4 KB in practice (the size is also in the folder's record, which may be gone).
const BLOCK: usize = 4096;

/// One name in a folder index block: what the folder says about a file even when the file's own record is gone.
#[derive(Clone, Debug)]
pub(super) struct IndxEntry {
    pub number: u64,
    pub seq: u16,
    pub parent: u64,
    pub name: String,
    pub size: u64,
    pub mtime: i64,
    pub is_dir: bool,
    /// found in the slack of the block, behind the entries the folder still lists: a name that was removed from the folder
    pub stale: bool,
}

/// FILETIME of 1995-01-01 and of 2040-01-01: a time outside this is not a real file's.
const T_MIN: u64 = 124_333_920_000_000_000;
const T_MAX: u64 = 138_534_624_000_000_000;

/// Reads the live entries of an index block. `None` when it is not an index block or its check values are wrong.
pub(super) fn parse_indx(block: &mut [u8]) -> Option<Vec<IndxEntry>> {
    if block.len() < BLOCK || &block[..4] != b"INDX" {
        return None;
    }
    unfix(&mut block[..BLOCK]).ok()?;
    let first = u32_at(block, 0x18).ok()? as usize + 0x18;
    let total = (u32_at(block, 0x1C).ok()? as usize + 0x18).min(BLOCK);
    if first < 0x28 || first >= total {
        return None;
    }
    let mut out = Vec::new();
    let mut at = first;
    while at + 0x10 <= total {
        let reference = u64_at(block, at).ok()?;
        let len = u16_at(block, at + 8).ok()? as usize;
        let key_len = u16_at(block, at + 10).ok()? as usize;
        let flags = u16_at(block, at + 12).ok()?;
        if flags & 2 != 0 || len < 0x10 || at + len > total {
            break;
        }
        let k = at + 0x10;
        if key_len >= 0x42 && k + 0x42 <= at + len {
            let name_len = block[k + 0x40] as usize;
            if name_len > 0 && k + 0x42 + name_len * 2 <= at + len {
                let units: Vec<u16> = (0..name_len).map(|i| u16::from_le_bytes([block[k + 0x42 + i * 2], block[k + 0x43 + i * 2]])).collect();
                let number = reference & 0x0000_FFFF_FFFF_FFFF;
                if number >= 16 && block[k + 0x41] != 2 {
                    // namespace 2 is the short DOS name: the same file again under a worse name
                    out.push(IndxEntry {
                        number,
                        seq: (reference >> 48) as u16,
                        parent: u64_at(block, k).ok()? & 0x0000_FFFF_FFFF_FFFF,
                        name: String::from_utf16_lossy(&units),
                        size: u64_at(block, k + 0x30).ok()?,
                        mtime: filetime_to_unix(u64_at(block, k + 0x10).ok()?),
                        is_dir: u32_at(block, k + 0x38).ok()? & 0x1000_0000 != 0,
                        stale: false,
                    });
                }
            }
        }
        at += len;
    }
    // what is left behind the last live entry: entries the folder dropped, their bytes not overwritten yet
    out.extend(slack_entries(block, total));
    (!out.is_empty()).then_some(out)
}

/// Entries lying in the slack of a block, from `from` to its end. Removing an entry moves the later ones down and writes the end marker (16 bytes)
/// after them, so what was the end of the list keeps its old bytes, except that the marker lands on the first 16 bytes of the last old entry:
/// its file number and lengths are gone while its key (folder, times, sizes, name) is intact. So an entry is judged by its key, and its
/// header only supplies the file number when it is still whole. An entry is taken only when every field is consistent, since this reads
/// bytes the file system considers free.
fn slack_entries(block: &[u8], from: usize) -> Vec<IndxEntry> {
    let mut out = Vec::new();
    let mut k = (from + 7) & !7;
    while k + 0x42 <= BLOCK {
        match stale_key(block, k) {
            Some((mut e, len)) => {
                if let Some((number, seq)) = whole_header(block, k - 0x10, len) {
                    (e.number, e.seq) = (number, seq);
                }
                out.push(e);
                k += len;
            }
            None => k += 8,
        }
    }
    out
}

/// The file number and sequence of the entry header at `at` when it is whole: lengths that agree with the key behind it, not the end marker.
fn whole_header(b: &[u8], at: usize, len: usize) -> Option<(u64, u16)> {
    let (hlen, key_len, flags) = (u16_at(b, at + 8).ok()? as usize, u16_at(b, at + 10).ok()? as usize, u16_at(b, at + 12).ok()?);
    let reference = u64_at(b, at).ok()?;
    let (number, seq) = (reference & 0x0000_FFFF_FFFF_FFFF, (reference >> 48) as u16);
    (flags & 2 == 0 && hlen == len && key_len + 0x10 <= len && number >= 16 && number <= u32::MAX as u64 && seq != 0).then_some((number, seq))
}

/// A file-name key at `k` (the bytes behind an entry's 16-byte header), judged on its own; the entry's length when it is one. The file
/// number of the returned entry is 0: the caller reads it from the header when that survived.
fn stale_key(b: &[u8], k: usize) -> Option<(IndxEntry, usize)> {
    let name_len = *b.get(k + 0x40)? as usize;
    let len = (0x52 + name_len * 2 + 7) & !7;
    if name_len == 0 || k - 0x10 + len > BLOCK || !matches!(b[k + 0x41], 0 | 1 | 3) {
        return None;
    }
    let units: Vec<u16> = (0..name_len).map(|i| u16::from_le_bytes([b[k + 0x42 + i * 2], b[k + 0x43 + i * 2]])).collect();
    if units.iter().any(|&u| u < 0x20 || u == 0x2F || u == 0x5C || u == 0xFFFF) {
        return None;
    }
    let parent = u64_at(b, k).ok()?;
    let (parent, parent_seq) = (parent & 0x0000_FFFF_FFFF_FFFF, (parent >> 48) as u16);
    if parent < 5 || parent > u32::MAX as u64 || parent_seq == 0 {
        return None;
    }
    for t in 0..4 {
        if !(T_MIN..=T_MAX).contains(&u64_at(b, k + 8 + t * 8).ok()?) {
            return None;
        }
    }
    let (alloc, size) = (u64_at(b, k + 0x28).ok()?, u64_at(b, k + 0x30).ok()?);
    if (alloc > 0 && size > alloc) || alloc > 1 << 50 || size > 1 << 50 {
        return None;
    }
    Some((
        IndxEntry { number: 0, seq: 0, parent, name: String::from_utf16(&units).ok()?, size, mtime: filetime_to_unix(u64_at(b, k + 0x10).ok()?), is_dir: u32_at(b, k + 0x38).ok()? & 0x1000_0000 != 0, stale: true },
        len,
    ))
}

/// Adds the files only a folder index remembers: their own record is gone (overwritten, or never found), so only the name,
/// size and time are known and the data cannot be located.
pub(super) fn add_named_only(items: &mut Vec<Found>, parsed: &[Parsed], by_number: &HashMap<u64, usize>, indx: Vec<IndxEntry>) {
    let mut seen: HashSet<(u64, u16)> = HashSet::new();
    let mut seen_names: HashSet<(u64, String)> = HashSet::new();
    // what the records and the entries that still list a file already say, by folder and name (for entries whose file number is gone)
    let known_names: HashSet<(u64, String)> = parsed.iter().filter_map(|p| p.name.as_ref().map(|(parent, _, n)| (*parent, n.to_lowercase()))).collect();
    let listed: HashSet<(u64, String)> = indx.iter().filter(|e| !e.stale).map(|e| (e.parent, e.name.to_lowercase())).collect();
    let mut entries: Vec<IndxEntry> = Vec::new();
    // entries the folder still lists come before the leftovers, and among leftovers the one with the newest time: the first of a file wins
    let mut indx = indx;
    indx.sort_by_key(|e| (e.stale, e.number == 0, std::cmp::Reverse(e.mtime)));
    for e in indx {
        if e.number == 0 {
            let key = (e.parent, e.name.to_lowercase());
            if !known_names.contains(&key) && !listed.contains(&key) && seen_names.insert(key) {
                entries.push(e);
            }
            continue;
        }
        let known = by_number.get(&e.number).map(|&i| &parsed[i]).is_some_and(|p| p.seq == e.seq || (!p.in_use && p.seq == e.seq.wrapping_add(1)));
        if !known && seen.insert((e.number, e.seq)) && !seen_names.contains(&(e.parent, e.name.to_lowercase())) {
            seen_names.insert((e.parent, e.name.to_lowercase()));
            entries.push(e);
        }
    }
    let folder_of: HashMap<u64, &IndxEntry> = entries.iter().filter(|e| e.is_dir).map(|e| (e.number, e)).collect();
    for e in &entries {
        let mut parts = vec![e.name.clone()];
        let mut parent = e.parent;
        let mut rooted = false;
        for _ in 0..64 {
            if parent == ROOT {
                rooted = true;
                break;
            }
            if let Some(q) = by_number.get(&parent).map(|&i| &parsed[i]).filter(|q| q.is_dir && q.name.is_some()) {
                let (pp, _, n) = q.name.as_ref().unwrap();
                parts.push(n.clone());
                parent = *pp;
            } else if let Some(q) = folder_of.get(&parent) {
                parts.push(q.name.clone());
                parent = q.parent;
            } else {
                break;
            }
        }
        if !rooted {
            parts.push(format!("dir-{parent}"));
            parts.push("$Orphan".into());
        }
        parts.reverse();
        items.push(Found {
            id: e.number,
            path: parts.join("/"),
            name: e.name.clone(),
            size: e.size,
            mtime: e.mtime,
            is_dir: e.is_dir,
            deleted: true,
            rating: Rating::Unknown,
            note: if e.stale { "the name is left over in a folder's index; the file's own record is gone, so its data cannot be located" } else { "only the folder remembers this file: its own record is gone, so its data cannot be located" }.into(),
            data: Data::Unsupported("the file's record is gone; only its name is known"),
        });
    }
}

#[derive(Default)]
struct Search {
    stray: HashMap<u64, Parsed>,
    indx: Vec<IndxEntry>,
    /// where records and index blocks were seen: (kind, byte offset), for the checkpoint
    hits: Vec<(char, u64)>,
    damaged: u64,
    unreadable: u64,
}

struct Saved {
    stride: u64,
    k: u64,
    done: u64,
    hits: Vec<(char, u64)>,
    unreadable: u64,
}

fn save_checkpoint(path: &Path, total_clusters: u64, record_size: usize, jump: &Jump, done: u64, s: &Search) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut w = io::BufWriter::new(std::fs::File::create(&tmp)?);
        writeln!(w, "TOTALITY-NTFSDEEP 1")?;
        writeln!(w, "V\t{total_clusters}\t{record_size}")?;
        let (stride, k) = jump.state();
        writeln!(w, "P\t{stride}\t{k}\t{done}\t{}", s.unreadable)?;
        for (kind, off) in &s.hits {
            writeln!(w, "{kind}\t{off}")?;
        }
        w.flush()?;
    }
    std::fs::rename(&tmp, path)
}

fn load_checkpoint(path: &Path, total_clusters: u64, record_size: usize) -> Option<Saved> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    if lines.next()? != "TOTALITY-NTFSDEEP 1" {
        return None;
    }
    let v: Vec<u64> = lines.next()?.strip_prefix("V\t")?.split('\t').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    if v.len() != 2 || v[0] != total_clusters || v[1] != record_size as u64 {
        return None;
    }
    let p: Vec<u64> = lines.next()?.strip_prefix("P\t")?.split('\t').map(|x| x.parse().ok()).collect::<Option<_>>()?;
    if p.len() != 4 {
        return None;
    }
    let mut hits = Vec::new();
    for l in lines {
        let (kind, off) = l.split_once('\t')?;
        hits.push((kind.chars().next().filter(|c| *c == 'F' || *c == 'I')?, off.parse().ok()?));
    }
    Some(Saved { stride: p[0], k: p[1], done: p[2], hits, unreadable: p[3] })
}

impl<S: Source> Ntfs<S> {
    /// Where the whole-volume search saves its progress and how often. A later search of the same volume that finds the
    /// file goes on from there. The file is removed when a search finishes.
    pub fn set_checkpoint(&mut self, path: impl Into<std::path::PathBuf>, every: std::time::Duration) {
        self.checkpoint = Some((path.into(), every));
    }

    fn note_record(&self, s: &mut Search, live: &HashSet<u64>, off: Option<u64>, raw: &[u8]) {
        let mut rec = raw.to_vec();
        let baad = &rec[..4] == b"BAAD"; // chkdsk's mark on a record it found damaged; still worth reading
        if baad {
            rec[..4].copy_from_slice(b"FILE");
        }
        let clean = if baad { unfix_lenient(&mut rec).map(|_| true) } else { unfix(&mut rec).map(|_| true) };
        let number = u32_at(&rec, 0x2C).map(|n| n as u64);
        match (number, clean) {
            (Ok(number), Ok(_)) => {
                if !live.contains(&number) {
                    if let Ok(mut p) = self.parse(number, &rec) {
                        p.stray = true;
                        p.repaired = baad;
                        p.from_log = off.is_none();
                        if let Some(off) = off {
                            s.hits.push(('F', off));
                        }
                        if s.stray.get(&number).is_none_or(|old| p.lsn > old.lsn) {
                            s.stray.insert(number, p);
                        }
                    }
                }
            }
            _ => s.damaged += 1,
        }
    }

    fn note_indx(&self, s: &mut Search, off: Option<u64>, raw: &[u8]) {
        let mut block = raw.to_vec();
        if let Some(mut entries) = parse_indx(&mut block) {
            match off {
                Some(off) => s.hits.push(('I', off)),
                // an index page inside the log is an old copy: everything in it is a leftover
                None => entries.iter_mut().for_each(|e| e.stale = true),
            }
            s.indx.extend(entries);
        }
    }

    /// The file system's log (record 2) holds, among much else, whole images of file records and index pages as they were before a change.
    /// This does not read the log as a log: it looks, at every 8 bytes, for an image that holds together (valid update sequence for a record,
    /// valid page for an index), up to the first GiB of the log. What it finds is an old copy, so it is rated `Likely` and labelled.
    fn scan_log(&mut self, s: &mut Search, live: &HashSet<u64>) {
        let Ok(mut rec) = self.read_record(2) else { return };
        if &rec[..4] != b"FILE" || unfix(&mut rec).is_err() {
            return;
        }
        let list = attrs(&rec);
        let Some(d) = list.iter().find(|a| a.ty == DATA && a.name_len == 0 && a.nonres) else { return };
        let (Ok(size), Ok(first)) = (u64_at(d.raw, 0x30), u16_at(d.raw, 0x20)) else { return };
        let Ok(runs) = parse_runs(d.raw.get(first as usize..).unwrap_or(&[]), u64_at(d.raw, 0x10).unwrap_or(0), self.total_clusters) else { return };
        let size = size.min(1 << 30);
        let (rs, piece) = (self.record_size, CHUNK as usize);
        let overlap = rs.max(BLOCK);
        let mut buf = vec![0u8; piece + overlap];
        let mut pos = 0u64;
        while pos < size {
            let n = ((piece + overlap) as u64).min(size - pos) as usize;
            if self.read_runs(&runs, pos, &mut buf[..n]).is_ok() {
                let mut at = 0usize;
                while at + 8 <= n && at < piece {
                    match &buf[at..at + 4] {
                        b"FILE" if at + rs <= n => {
                            let img = buf[at..at + rs].to_vec();
                            self.note_record(s, live, None, &img);
                        }
                        b"INDX" if at + BLOCK <= n => {
                            let img = buf[at..at + BLOCK].to_vec();
                            self.note_indx(s, None, &img);
                        }
                        _ => {}
                    }
                    at += 8;
                }
            }
            pos += piece as u64;
        }
    }

    /// Reads the file table, then looks at every 512 bytes of the whole volume for file records that are not part of it
    /// any more: the old table after a quick format, records left behind when the table moved. A record of the live
    /// table always wins over a stray copy; between stray copies the newer one (larger log sequence number) wins. Folder
    /// index blocks found on the way give the names of files whose records are gone. The volume is visited coarse first,
    /// stretches that cannot be read are stepped around (and counted in `Scan::unreadable_bytes`).
    /// `progress(done, total)` is called now and then, in bytes; it returns false to cancel.
    pub fn scan_deep(&mut self, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        let (mut parsed, records, damaged0) = self.collect()?;
        let live: HashSet<u64> = parsed.iter().map(|p| p.number).collect();
        let total = self.total_clusters * self.cluster;
        let chunks = total.div_ceil(CHUNK);
        let rs = self.record_size;
        let overlap = rs.max(BLOCK);
        let mut s = Search::default();
        let mut jump = Jump::new(chunks);
        let mut done = 0u64;

        if let Some(saved) = self.checkpoint.as_ref().and_then(|(p, _)| load_checkpoint(p, self.total_clusters, rs)) {
            if let Some(j) = Jump::from_state(chunks, saved.stride, saved.k) {
                jump = j;
                done = saved.done;
                s.unreadable = saved.unreadable;
                let mut raw = vec![0u8; BLOCK.max(rs)];
                for (kind, off) in saved.hits {
                    let n = if kind == 'F' { rs } else { BLOCK };
                    if off + n as u64 <= total && self.src.read_at(off, &mut raw[..n]).is_ok() {
                        let copy = raw[..n].to_vec();
                        if kind == 'F' {
                            self.note_record(&mut s, &live, Some(off), &copy);
                        } else {
                            self.note_indx(&mut s, Some(off), &copy);
                        }
                    }
                }
            }
        }

        // the log first: it is small and its images need no search of the disk
        self.scan_log(&mut s, &live);

        let mut buf = vec![0u8; CHUNK as usize + overlap];
        let mut last_save = Instant::now();
        while let Some(ci) = jump.next() {
            let off = ci * CHUNK;
            let n = (CHUNK + overlap as u64).min(total - off) as usize;
            let bad = read_best_effort(&mut self.src, off, &mut buf[..n], 512);
            // the next piece is known: let the source read it while this one is parsed
            if let Some(next) = jump.clone().next() {
                let noff = next * CHUNK;
                self.src.prefetch(noff, ((CHUNK + overlap as u64).min(total - noff)) as usize);
            }
            s.unreadable += bad.iter().map(|&(o, l)| (o + l).min(off + CHUNK).saturating_sub(o.max(off))).sum::<u64>();
            let mut at = 0usize;
            while at + 512 <= n && (at as u64) < CHUNK {
                match &buf[at..at + 4] {
                    b"FILE" | b"BAAD" if at + rs <= n => {
                        let rec = buf[at..at + rs].to_vec();
                        self.note_record(&mut s, &live, Some(off + at as u64), &rec);
                    }
                    b"INDX" if at + BLOCK <= n => {
                        let blk = buf[at..at + BLOCK].to_vec();
                        self.note_indx(&mut s, Some(off + at as u64), &blk);
                    }
                    _ => {}
                }
                at += 512;
            }
            done += 1;
            let keep_going = progress((done * CHUNK).min(total), total);
            if let Some((path, every)) = &self.checkpoint {
                if !keep_going || last_save.elapsed() >= *every {
                    // a failed save must not lose the scan
                    let _ = save_checkpoint(path, self.total_clusters, rs, &jump, done, &s);
                    last_save = Instant::now();
                }
            }
            if !keep_going {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
        }
        if let Some((path, _)) = &self.checkpoint {
            let _ = std::fs::remove_file(path);
        }
        let (damaged, unreadable, indx) = (damaged0 + s.damaged, s.unreadable, std::mem::take(&mut s.indx));
        parsed.extend(s.stray.into_values());
        let mut scan = self.finish(parsed, records, damaged, indx)?;
        scan.unreadable_bytes = unreadable;
        Ok(scan)
    }
}
