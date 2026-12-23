//! HFS+ and HFSX: lists the files of the catalog, and finds deleted ones in what the catalog's B-tree leaves still hold.
//! Read-only.
//!
//! Deleting a file removes its record from a leaf node by moving the later records down; the bytes behind the last record
//! are not cleared. A record that was last in its node, or one that sat in a node the tree has since given up, can
//! therefore still be read. Such a record is found by trying to read a catalog record at every even position of the free
//! part of a node, and accepting only one that is consistent in every field it has. Everything found this way is rated
//! `Likely` at best; the volume's allocation bitmap says whether the blocks are in use again.
//! Not handled: compressed files (their data lives in an attribute), the journal, and the HFS wrapper of old volumes.
use crate::carve::CarveMap;
use crate::source::Source;
use crate::{copy_runs, create_new, Data, Found, Rating, Report, Run, Scan};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::Path;

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}
fn be16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map_or(0, |x| u16::from_be_bytes(x.try_into().unwrap()))
}
fn be32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map_or(0, |x| u32::from_be_bytes(x.try_into().unwrap()))
}
fn be64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map_or(0, |x| u64::from_be_bytes(x.try_into().unwrap()))
}

const ROOT_FOLDER: u32 = 2;
/// seconds between 1904-01-01 and 1970-01-01
const HFS_EPOCH: i64 = 2_082_844_800;

#[derive(Clone, Default)]
struct Fork {
    size: u64,
    blocks: u32,
    extents: Vec<(u32, u32)>,
}

impl Fork {
    fn parse(b: &[u8]) -> Fork {
        Fork { size: be64(b, 0), blocks: be32(b, 12), extents: (0..8).map(|i| (be32(b, 16 + i * 8), be32(b, 20 + i * 8))).filter(|e| e.1 != 0).collect() }
    }
    fn covered(&self) -> u64 {
        self.extents.iter().map(|e| e.1 as u64).sum()
    }
}

/// An extent: first block and number of blocks; and all the overflow extents of every file, by file id, with the first block each record starts at.
type Extent = (u32, u32);
type Overflow = HashMap<u32, Vec<(u32, Vec<Extent>)>>;

struct Rec {
    parent: u32,
    name: String,
    id: u32,
    is_dir: bool,
    mtime: i64,
    fork: Fork,
    stale: bool,
}

pub struct Hfs<S: Source> {
    src: S,
    bs: u64,
    total_blocks: u64,
    catalog: Fork,
    overflow: Fork,
    alloc: Fork,
    node_size: u64,
    /// the extents overflow tree has its own node size
    ov_node_size: u64,
}

impl<S: Source> Hfs<S> {
    pub fn open(mut src: S) -> io::Result<Hfs<S>> {
        let mut vh = [0u8; 512];
        src.read_at(1024, &mut vh)?;
        if !matches!(be16(&vh, 0), 0x482B | 0x4858) {
            return Err(bad("not an HFS+ volume"));
        }
        let (bs, total) = (be32(&vh, 0x28) as u64, be32(&vh, 0x2C) as u64);
        if bs < 512 || !bs.is_power_of_two() || bs > 1 << 24 || total == 0 {
            return Err(bad("not an HFS+ volume (bad volume header values)"));
        }
        let (alloc, overflow, catalog) = (Fork::parse(&vh[0x70..0xC0]), Fork::parse(&vh[0xC0..0x110]), Fork::parse(&vh[0x110..0x160]));
        if catalog.extents.is_empty() || catalog.covered() < catalog.blocks as u64 || catalog.extents.iter().any(|e| e.0 as u64 + e.1 as u64 > total) {
            return Err(bad("the catalog file's extents are missing or outside the volume"));
        }
        let mut v = Hfs { src, bs, total_blocks: total, catalog, overflow, alloc, node_size: 0, ov_node_size: 0 };
        let mut head = [0u8; 64];
        v.read_fork(&v.catalog.clone(), 0, &mut head)?;
        let ns = be16(&head, 14 + 0x12) as u64;
        if ns < 512 || !ns.is_power_of_two() || ns > 65536 {
            return Err(bad("the catalog's node size is wrong"));
        }
        v.node_size = ns;
        // the overflow tree may be empty; its header says how big its nodes are
        let mut ov = [0u8; 64];
        let o = v.overflow.clone();
        v.ov_node_size = if o.covered() > 0 && v.read_fork(&o, 0, &mut ov).is_ok() { be16(&ov, 14 + 0x12) as u64 } else { 0 };
        if v.ov_node_size != 0 && (v.ov_node_size < 512 || !v.ov_node_size.is_power_of_two() || v.ov_node_size > 65536) {
            v.ov_node_size = 0;
        }
        Ok(v)
    }

    pub(crate) fn geometry(&self) -> (u64, i64) {
        (self.bs, 0)
    }

    pub fn source(&mut self) -> &mut S {
        &mut self.src
    }

    fn read_fork(&mut self, f: &Fork, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0usize;
        while done < buf.len() {
            let pos = off + done as u64;
            let mut skip = pos / self.bs;
            let mut found = None;
            for &(s, n) in &f.extents {
                if skip < n as u64 {
                    found = Some((s as u64 + skip, n as u64 - skip));
                    break;
                }
                skip -= n as u64;
            }
            let (blk, left) = found.ok_or_else(|| bad("read past the fork's extents"))?;
            let inside = pos % self.bs;
            let n = ((left * self.bs - inside) as usize).min(buf.len() - done);
            self.src.read_at(blk * self.bs + inside, &mut buf[done..done + n])?;
            done += n;
        }
        Ok(())
    }

    fn node(&mut self, f: &Fork, n: u64, size: u64) -> Option<Vec<u8>> {
        let mut v = vec![0u8; size as usize];
        (size != 0 && n * size + size <= f.covered() * self.bs && self.read_fork(f, n * size, &mut v).is_ok()).then_some(v)
    }

    /// The records of a node by the offset table at its end, or None when the table makes no sense.
    fn records(node: &[u8]) -> Option<Vec<(usize, usize)>> {
        let n = be16(node, 10) as usize;
        if 14 + (n + 1) * 2 > node.len() {
            return None;
        }
        let off = |i: usize| be16(node, node.len() - 2 * (i + 1)) as usize;
        let mut out = Vec::new();
        for i in 0..n {
            let (a, b) = (off(i), off(i + 1));
            if a < 14 || b < a || b > node.len() - 2 * (n + 1) {
                return None;
            }
            out.push((a, b));
        }
        Some(out)
    }

    /// One catalog record, if `b` starts with one that is consistent. `strict` for the search in free space.
    fn parse_record(&self, b: &[u8], strict: bool) -> Option<Rec> {
        let key_len = be16(b, 0) as usize;
        let name_len = be16(b, 6) as usize;
        if !(6..=516).contains(&key_len) || (strict && key_len != 6 + name_len * 2) || 2 + key_len > b.len() || name_len > 255 || 8 + name_len * 2 > b.len() {
            return None;
        }
        let units: Vec<u16> = (0..name_len).map(|i| be16(b, 8 + i * 2)).collect();
        if strict && (name_len == 0 || units.iter().any(|&u| u < 0x20 || u == 0x2F || u == 0xFFFF)) {
            return None;
        }
        let name = String::from_utf16(&units).ok()?;
        let parent = be32(b, 2);
        let d = &b[(2 + key_len + 1) & !1..];
        match be16(d, 0) {
            1 if d.len() >= 16 => Some(Rec { parent, name, id: be32(d, 8), is_dir: true, mtime: be32(d, 16) as i64 - HFS_EPOCH, fork: Fork::default(), stale: false }),
            2 if d.len() >= 168 => {
                let fork = Fork::parse(&d[88..168]);
                let id = be32(d, 8);
                if strict {
                    let sane = id >= 16 && parent >= 1 && fork.blocks as u64 <= self.total_blocks && fork.size <= fork.blocks as u64 * self.bs && fork.covered() <= fork.blocks as u64 && fork.extents.iter().all(|e| e.0 as u64 + e.1 as u64 <= self.total_blocks) && (fork.size == 0) == (fork.blocks == 0);
                    if !sane {
                        return None;
                    }
                }
                Some(Rec { parent, name, id, is_dir: false, mtime: be32(d, 16) as i64 - HFS_EPOCH, fork, stale: false })
            }
            _ => None,
        }
    }

    /// Every catalog record, live ones from the leaf chain, and `stale` ones from free space and from leaves the chain no longer reaches.
    fn catalog_records(&mut self, deep: bool) -> io::Result<Vec<Rec>> {
        let cat = self.catalog.clone();
        let head = self.node(&cat, 0, self.node_size).ok_or_else(|| bad("the catalog header cannot be read"))?;
        let (first, total_nodes) = (be32(&head, 14 + 0x0A) as u64, be32(&head, 14 + 0x16) as u64);
        let mut out = Vec::new();
        let mut reached = HashSet::new();
        let mut n = first;
        while n != 0 && reached.insert(n) {
            let Some(node) = self.node(&cat, n, self.node_size) else { break };
            if node[8] != 0xFF {
                break;
            }
            for (a, b) in Self::records(&node).unwrap_or_default() {
                if let Some(r) = self.parse_record(&node[a..b], false) {
                    out.push(r);
                }
            }
            n = be32(&node, 0) as u64;
        }
        if deep {
            for n in 1..total_nodes.min(cat.covered() * self.bs / self.node_size) {
                let Some(node) = self.node(&cat, n, self.node_size) else { continue };
                if node[8] != 0xFF {
                    continue;
                }
                let recs = Self::records(&node);
                // an unreached leaf is old: all its records count; a live leaf contributes only its free space
                let from = if reached.contains(&n) { recs.as_ref().and_then(|r| r.last()).map_or(14, |l| l.1) } else { 14 };
                let to = node.len() - 2 * (recs.as_ref().map_or(0, |r| r.len()) + 1);
                let mut at = (from + 1) & !1;
                while at + 20 < to {
                    if let Some(mut r) = self.parse_record(&node[at..to], true) {
                        if !r.is_dir {
                            r.stale = true;
                            let step = 2 + be16(&node, at) as usize;
                            out.push(r);
                            at += (step + 1) & !1;
                            continue;
                        }
                    }
                    at += 2;
                }
            }
        }
        Ok(out)
    }

    /// Extents beyond the eighth, from the extents overflow file: `(file id, first block) -> extents`.
    fn overflow_extents(&mut self) -> Overflow {
        let mut out: Overflow = HashMap::new();
        let ov = self.overflow.clone();
        let Some(head) = self.node(&ov, 0, self.ov_node_size) else { return out };
        let mut n = be32(&head, 14 + 0x0A) as u64;
        let mut seen = HashSet::new();
        while n != 0 && seen.insert(n) {
            let Some(node) = self.node(&ov, n, self.ov_node_size) else { break };
            if node[8] != 0xFF {
                break;
            }
            for (a, b) in Self::records(&node).unwrap_or_default() {
                let r = &node[a..b];
                if be16(r, 0) == 10 && r[2] == 0 && b - a >= 12 + 64 {
                    let ext = (0..8).map(|i| (be32(r, 12 + i * 8), be32(r, 16 + i * 8))).filter(|e| e.1 != 0).collect();
                    out.entry(be32(r, 4)).or_default().push((be32(r, 8), ext));
                }
            }
            n = be32(&node, 0) as u64;
        }
        out
    }

    fn bitmap(&mut self) -> io::Result<Vec<u8>> {
        let size = (self.alloc.size.min(self.total_blocks.div_ceil(8) + 4096)) as usize;
        let mut v = vec![0u8; size];
        let a = self.alloc.clone();
        self.read_fork(&a, 0, &mut v)?;
        Ok(v)
    }

    fn used(bitmap: &[u8], block: u64) -> bool {
        bitmap.get((block / 8) as usize).is_some_and(|b| b & (0x80 >> (block % 8)) != 0)
    }

    pub fn carve_map(&mut self) -> io::Result<CarveMap> {
        // the allocation bitmap counts blocks from the most significant bit; the carve map counts from the least
        let bm = self.bitmap()?;
        let mut used = vec![0u8; (self.total_blocks as usize).div_ceil(8)];
        for b in 0..self.total_blocks {
            if Self::used(&bm, b) {
                used[(b / 8) as usize] |= 1 << (b % 8);
            }
        }
        Ok(CarveMap { start: 0, cluster: self.bs, count: self.total_blocks, used })
    }

    pub fn scan(&mut self) -> io::Result<Scan> {
        self.scan_inner(false)
    }

    /// [`Hfs::scan`], and a search of the catalog's free space and unused nodes for records the tree no longer lists.
    pub fn scan_deep(&mut self, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        if !progress(0, 1) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let s = self.scan_inner(true)?;
        progress(1, 1);
        Ok(s)
    }

    fn scan_inner(&mut self, deep: bool) -> io::Result<Scan> {
        let recs = self.catalog_records(deep)?;
        let overflow = self.overflow_extents();
        let bitmap = self.bitmap().unwrap_or_default();
        let folders: HashMap<u32, (u32, String)> = recs.iter().filter(|r| r.is_dir).map(|r| (r.id, (r.parent, r.name.clone()))).collect();
        let path_of = |parent: u32, name: &str| -> String {
            let mut parts = vec![name.to_string()];
            let mut cur = parent;
            for _ in 0..64 {
                if cur == ROOT_FOLDER || cur == 1 {
                    parts.reverse();
                    return parts.join("/");
                }
                match folders.get(&cur) {
                    Some((p, n)) => {
                        parts.push(n.clone());
                        cur = *p;
                    }
                    None => {
                        parts.push(format!("dir-{cur}"));
                        break;
                    }
                }
            }
            parts.push("$Orphan".into());
            parts.reverse();
            parts.join("/")
        };
        let mut scan = Scan::default();
        let mut seen: HashSet<(u32, bool)> = HashSet::new();
        // live records first, so a stale copy of the same file never shadows the real one
        let mut ordered: Vec<&Rec> = recs.iter().collect();
        ordered.sort_by_key(|r| r.stale);
        for r in ordered {
            scan.records += 1;
            if !seen.insert((r.id, r.is_dir)) || r.id == ROOT_FOLDER && r.is_dir {
                continue;
            }
            let path = path_of(r.parent, &r.name);
            if r.is_dir {
                scan.items.push(Found { id: r.id as u64, path, name: r.name.clone(), size: 0, mtime: r.mtime, is_dir: true, deleted: false, rating: Rating::Intact, note: String::new(), data: Data::None });
                continue;
            }
            let mut extents = r.fork.extents.clone();
            let mut covered = r.fork.covered();
            if covered < r.fork.blocks as u64 {
                // the rest of the extents are in the overflow file; they are only there for a file the catalog still lists
                if let Some(list) = overflow.get(&r.id) {
                    let mut list = list.clone();
                    list.sort_by_key(|e| e.0);
                    for (start, ext) in list {
                        if start as u64 == covered {
                            for e in ext {
                                covered += e.1 as u64;
                                extents.push(e);
                            }
                        }
                    }
                }
            }
            let mut runs: Vec<Run> = Vec::new();
            let mut vcn = 0u64;
            for &(s, n) in &extents {
                match runs.last_mut() {
                    Some(l) if l.lcn.unwrap() + l.len == s as u64 => l.len += n as u64,
                    _ => runs.push(Run { vcn, lcn: Some(s as u64), len: n as u64 }),
                }
                vcn += n as u64;
            }
            let whole = covered >= r.fork.blocks as u64;
            let size = if whole { r.fork.size } else { r.fork.size.min(covered * self.bs) };
            let (mut rating, mut note) = if r.stale { (Rating::Likely, "found in leftover bytes of the catalog; the file system no longer lists it".to_string()) } else { (Rating::Intact, String::new()) };
            if !whole {
                rating = Rating::Partly;
                note = format!("{note}{}only the first {covered} of {} blocks are known (the rest of its extents are gone)", if note.is_empty() { "" } else { "; " }, r.fork.blocks);
            }
            if r.stale && !bitmap.is_empty() {
                let (total, taken) = runs.iter().fold((0u64, 0u64), |(t, k), run| (t + run.len, k + (run.lcn.unwrap()..run.lcn.unwrap() + run.len).filter(|&b| Self::used(&bitmap, b)).count() as u64));
                if total > 0 && taken == total {
                    rating = Rating::Overwritten;
                    note = format!("all {total} blocks are in use now");
                } else if taken > 0 {
                    rating = Rating::Partly;
                    note = format!("{taken} of {total} blocks are in use now");
                }
            }
            scan.items.push(Found { id: r.id as u64, path, name: r.name.clone(), size, mtime: r.mtime, is_dir: false, deleted: r.stale, rating, note, data: if runs.is_empty() { Data::None } else { Data::Runs(runs) } });
        }
        Ok(scan)
    }

    pub fn recover(&mut self, f: &Found, dest: &Path) -> io::Result<Report> {
        let mut out = create_new(dest)?;
        let mut report = Report::default();
        match &f.data {
            Data::None | Data::Span { .. } | Data::Resident(_) => {}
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
                let bs = self.bs;
                report = copy_runs(&mut self.src, runs, f.size, bs, &|b| b * bs, &mut out)?;
            }
        }
        out.flush()?;
        Ok(report)
    }
}
