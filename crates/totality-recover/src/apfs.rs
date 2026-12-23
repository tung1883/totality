//! APFS: finds deleted files from the old copies of the file tree that copy-on-write leaves on the disk. Read-only.
//!
//! APFS never edits a tree node in place, so after a delete the nodes that listed the file are still on the disk until
//! the space is reused. This reads every block of the container, keeps every valid file-tree, object-map and
//! extent-reference node (all versions), walks the newest version of the tree to learn what is live, and reports
//! everything else that was listed in older versions. A file whose extent records were removed first (macOS deletes a big
//! file from its end) is completed from the extent-reference tree, which names the blocks each file owned.
//! Encrypted volumes are not supported: their files are reported as such.
use crate::carve::CarveMap;
use crate::checkpoint::{self, Line};
use crate::source::Source;
use crate::{copy_runs, create_new, Data, Found, Rating, Report, Run, Scan};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const ROOT_DIR: u64 = 2;
const INODE: u64 = 3;
const FILE_EXTENT: u64 = 8;
const DIR_REC: u64 = 9;
const EXTENT_REF: u64 = 2;
const FS_TREE: u32 = 0x0E;
const BLOCKREF_TREE: u32 = 0x0F;
const CHUNK: u64 = 4 << 20;

/// logical offset -> (xid, length, physical block, crypto id)
type ExtentMap = HashMap<u64, (u64, u64, u64, u64)>;
type DrecKey = (u64, String, u64);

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

#[allow(clippy::chunks_exact_to_as_chunks)]
fn fletcher_ok(block: &[u8]) -> bool {
    let (mut s1, mut s2) = (0u64, 0u64);
    for w in block[8..].chunks_exact(4) {
        s1 += u32::from_le_bytes(w.try_into().unwrap()) as u64;
        s2 += s1;
    }
    let (s1, s2) = (s1 % 0xFFFF_FFFF, s2 % 0xFFFF_FFFF);
    let low = 0xFFFF_FFFF - (s1 + s2) % 0xFFFF_FFFF;
    let high = 0xFFFF_FFFF - (s1 + low) % 0xFFFF_FFFF;
    le64(block, 0) == (high << 32 | low)
}

#[derive(Clone, Debug)]
enum Rec {
    Drec { parent: u64, name: String, child: u64, is_dir: bool },
    Inode { id: u64, private: u64, size: Option<u64> },
    Extent { owner: u64, logical: u64, len: u64, phys: u64, crypto: u64 },
    Owned { phys: u64, len: u64, owner: u64 },
}

#[derive(Clone)]
struct Node {
    oid: u64,
    xid: u64,
    root: bool,
    subtype: u32,
    /// child object ids (index nodes of the file tree)
    children: Vec<u64>,
    recs: Vec<Rec>,
    /// block number of this node on the container
    block: u64,
}

/// Entries of a variable-size B-tree node as (key, value) slices.
fn entries(block: &[u8]) -> Vec<(&[u8], &[u8])> {
    let flags = le16(block, 32);
    let count = le32(block, 36) as usize;
    let (toff, tlen) = (le16(block, 40) as usize, le16(block, 42) as usize);
    let table = 56 + toff;
    let keys = table + tlen;
    let vend = block.len() - if flags & 1 != 0 { 40 } else { 0 };
    let fixed = flags & 4 != 0;
    let mut out = Vec::new();
    for i in 0..count {
        let (ko, kl, vo, vl) = if fixed {
            let o = table + 4 * i;
            if o + 4 > block.len() {
                break;
            }
            (le16(block, o) as usize, 16usize, le16(block, o + 2) as usize, 16usize)
        } else {
            let o = table + 8 * i;
            if o + 8 > block.len() {
                break;
            }
            (le16(block, o) as usize, le16(block, o + 2) as usize, le16(block, o + 4) as usize, le16(block, o + 6) as usize)
        };
        if vo == 0xFFFF || kl < 8 || keys + ko + kl > block.len() || vo > vend || vend - vo + vl > block.len() {
            continue;
        }
        out.push((&block[keys + ko..keys + ko + kl], &block[vend - vo..vend - vo + vl]));
    }
    out
}

fn parse_inode(id: u64, v: &[u8]) -> Option<Rec> {
    if v.len() < 92 {
        return None;
    }
    let private = le64(v, 8);
    let mut size = None;
    if v.len() >= 96 {
        let count = le16(v, 92) as usize;
        let mut data = 96 + 4 * count;
        for i in 0..count {
            let h = v.get(96 + 4 * i..96 + 4 * i + 4)?;
            let (kind, len) = (h[0], le16(h, 2) as usize);
            let body = v.get(data..data + len);
            match (kind, body) {
                (8, Some(b)) if b.len() >= 8 => size = Some(le64(b, 0)),
                _ => {}
            }
            data += len.div_ceil(8) * 8;
        }
    }
    Some(Rec::Inode { id, private, size })
}

fn parse_node(block: &[u8], block_no: u64) -> Option<Node> {
    let (xid, oid) = (le64(block, 16), le64(block, 8));
    let (ty, subtype) = (le32(block, 24) & 0xFFFF, le32(block, 28));
    if !matches!(ty, 2 | 3) || !matches!(subtype, FS_TREE | BLOCKREF_TREE | 0x0B) || !fletcher_ok(block) {
        return None;
    }
    let (flags, level) = (le16(block, 32), le16(block, 34));
    let mut node = Node { oid, xid, root: flags & 1 != 0, subtype, children: Vec::new(), recs: Vec::new(), block: block_no };
    if subtype == 0x0B {
        return Some(node); // object-map nodes are not needed: virtual ids are matched by their own header
    }
    for (k, v) in entries(block) {
        if level > 0 {
            if subtype == FS_TREE && v.len() >= 8 {
                node.children.push(le64(v, 0));
            }
            continue;
        }
        let h = le64(k, 0);
        let (id, kind) = (h & 0x0FFF_FFFF_FFFF_FFFF, h >> 60);
        if subtype == BLOCKREF_TREE {
            if kind == EXTENT_REF && v.len() >= 16 {
                node.recs.push(Rec::Owned { phys: id, len: le64(v, 0) & 0x0FFF_FFFF_FFFF_FFFF, owner: le64(v, 8) });
            }
            continue;
        }
        match kind {
            INODE => {
                if let Some(r) = parse_inode(id, v) {
                    node.recs.push(r);
                }
            }
            FILE_EXTENT if k.len() >= 16 && v.len() >= 24 => node.recs.push(Rec::Extent { owner: id, logical: le64(k, 8), len: le64(v, 0) & 0x00FF_FFFF_FFFF_FFFF, phys: le64(v, 8), crypto: le64(v, 16) }),
            DIR_REC if k.len() > 10 && v.len() >= 18 => {
                // a name hash follows the id in one layout, only the length in the other
                let word = if k.len() >= 12 { le32(k, 8) } else { 0 };
                let start = if k.len() >= 12 && k.len() == 12 + (word & 0x3FF) as usize { 12 } else { 10 };
                let name = String::from_utf8_lossy(k[start..].split(|&c| c == 0).next().unwrap_or(&[])).to_string();
                node.recs.push(Rec::Drec { parent: id, name, child: le64(v, 0), is_dir: le16(v, 16) & 0xF == 4 });
            }
            _ => {}
        }
    }
    Some(node)
}

impl Line for Node {
    fn write(&self, w: &mut dyn Write) -> io::Result<()> {
        let kids: Vec<String> = self.children.iter().map(|c| c.to_string()).collect();
        writeln!(w, "N\t{}\t{}\t{}\t{}\t{}\t{}", self.oid, self.xid, self.root as u8, self.subtype, self.block, kids.join(","))?;
        for r in &self.recs {
            match r {
                Rec::Drec { parent, name, child, is_dir } => writeln!(w, "R\tD\t{parent}\t{}\t{child}\t{}", checkpoint::text(name), *is_dir as u8)?,
                Rec::Inode { id, private, size } => writeln!(w, "R\tI\t{id}\t{private}\t{}", size.map_or(-1i128, |s| s as i128))?,
                Rec::Extent { owner, logical, len, phys, crypto } => writeln!(w, "R\tE\t{owner}\t{logical}\t{len}\t{phys}\t{crypto}")?,
                Rec::Owned { phys, len, owner } => writeln!(w, "R\tO\t{phys}\t{len}\t{owner}")?,
            }
        }
        Ok(())
    }

    fn read_node(f: &[&str]) -> io::Result<Node> {
        let n = |i: usize| f.get(i).and_then(|s| s.parse::<u64>().ok()).ok_or_else(|| bad("bad node line in the checkpoint"));
        let children = f.get(6).map(|s| s.split(',').filter(|c| !c.is_empty()).filter_map(|c| c.parse().ok()).collect()).unwrap_or_default();
        Ok(Node { oid: n(1)?, xid: n(2)?, root: n(3)? != 0, subtype: n(4)? as u32, block: n(5)?, children, recs: Vec::new() })
    }

    fn read_record(&mut self, f: &[&str]) -> io::Result<()> {
        let n = |i: usize| f.get(i).and_then(|s| s.parse::<u64>().ok()).ok_or_else(|| bad("bad record in the checkpoint"));
        let rec = match f.get(1).copied() {
            Some("D") => Rec::Drec { parent: n(2)?, name: checkpoint::untext(f.get(3).copied().unwrap_or("")), child: n(4)?, is_dir: n(5)? != 0 },
            Some("I") => Rec::Inode { id: n(2)?, private: n(3)?, size: f.get(4).and_then(|s| s.parse::<i128>().ok()).filter(|v| *v >= 0).map(|v| v as u64) },
            Some("E") => Rec::Extent { owner: n(2)?, logical: n(3)?, len: n(4)?, phys: n(5)?, crypto: n(6)? },
            Some("O") => Rec::Owned { phys: n(2)?, len: n(3)?, owner: n(4)? },
            _ => return Err(bad("unknown record in the checkpoint")),
        };
        self.recs.push(rec);
        Ok(())
    }
}

pub struct Apfs<S: Source> {
    src: S,
    bs: u64,
    /// where a long scan saves its progress, and how often (see `with_checkpoint`)
    checkpoint: Option<(PathBuf, Duration)>,
    /// blocks that live files and live tree nodes use, one bit per block; filled by `scan`, read by `carve_map`
    used: Option<Vec<u8>>,
    /// every tree node the last `scan` found, kept so that the volume can be looked at as of an earlier transaction without reading the disk again
    nodes: Vec<Node>,
}

impl<S: Source> Apfs<S> {
    pub fn open(mut src: S) -> io::Result<Apfs<S>> {
        let mut b = [0u8; 4096];
        src.read_at(0, &mut b)?;
        if &b[32..36] != b"NXSB" {
            return Err(bad("not an APFS container"));
        }
        let bs = le32(&b, 36) as u64;
        if !(4096..=65536).contains(&bs) || !bs.is_power_of_two() {
            return Err(bad("not an APFS container (bad block size)"));
        }
        Ok(Apfs { src, bs, used: None, checkpoint: None, nodes: Vec::new() })
    }

    /// Saves the progress of `scan` to `path` every `every` and when it is stopped; a later scan with the same path goes on from
    /// there. The file is removed when a scan finishes.
    pub fn with_checkpoint(mut self, path: impl Into<PathBuf>, every: Duration) -> Self {
        self.checkpoint = Some((path.into(), every));
        self
    }

    pub fn set_checkpoint(&mut self, path: impl Into<PathBuf>, every: Duration) {
        self.checkpoint = Some((path.into(), every));
    }

    pub(crate) fn geometry(&self) -> (u64, i64) {
        (self.bs, 0)
    }

    pub fn source(&mut self) -> &mut S {
        &mut self.src
    }

    /// Reads every block of the container. `progress(done, total)` is in bytes; it returns false to cancel.
    pub fn scan(&mut self, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        let total = self.src.len() / self.bs * self.bs;
        let bs = self.bs as usize;
        let mut nodes: Vec<Node> = Vec::new();
        let mut buf = vec![0u8; CHUNK as usize];
        let mut off = 0u64;
        if let Some((path, _)) = &self.checkpoint {
            // a checkpoint of this very container: take up where it stopped
            if let Ok(saved) = checkpoint::load::<Node>(path) {
                if saved.total == total && saved.block_size == self.bs && saved.position <= total {
                    off = saved.position;
                    nodes = saved.nodes;
                }
            }
        }
        let mut last_save = Instant::now();
        while off < total {
            let n = (CHUNK.min(total - off) as usize) / bs * bs;
            if self.src.read_at(off, &mut buf[..n]).is_ok() {
                for i in (0..n).step_by(bs) {
                    let blk = &buf[i..i + bs];
                    // cheap test first: a tree node has object type 2 or 3 and one of the subtypes we use
                    let ty = le32(blk, 24) & 0xFFFF;
                    if matches!(ty, 2 | 3) {
                        if let Some(node) = parse_node(blk, (off + i as u64) / self.bs) {
                            nodes.push(node);
                        }
                    }
                }
            }
            off += n as u64;
            let go_on = progress(off, total);
            if let Some((path, every)) = &self.checkpoint {
                if !go_on || last_save.elapsed() >= *every {
                    // a checkpoint that cannot be written is not worth stopping for
                    let _ = checkpoint::save(path, off, total, self.bs, &nodes);
                    last_save = Instant::now();
                }
            }
            if !go_on {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
            }
        }
        if let Some((path, _)) = &self.checkpoint {
            let _ = std::fs::remove_file(path);
        }
        let (scan, used) = self.assemble(&nodes);
        self.nodes = nodes;
        self.used = Some(used);
        Ok(scan)
    }

    /// The transactions after which the file tree was written, newest first: each is a state the volume was in, and still can be looked at while
    /// the nodes of it have not been reused. Known after `scan`.
    pub fn versions(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self.nodes.iter().filter(|n| n.subtype == FS_TREE && n.root).map(|n| n.xid).collect();
        v.sort_unstable_by(|a, b| b.cmp(a));
        v.dedup();
        v
    }

    /// The volume as it was after transaction `xid`: what a scan lists when only the tree nodes written up to then are looked at, so the files
    /// deleted later are live again (as far as their nodes survive). Needs a `scan` first, which reads the disk; this does not.
    pub fn scan_at(&mut self, xid: u64) -> io::Result<Scan> {
        if self.nodes.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "scan the volume first"));
        }
        let kept: Vec<Node> = self.nodes.iter().filter(|n| n.xid <= xid).cloned().collect();
        let (scan, used) = self.assemble(&kept);
        self.used = Some(used);
        Ok(scan)
    }

    /// The free blocks for a signature search: everything the live files and tree nodes of the last `scan` do not use.
    pub fn carve_map(&self) -> io::Result<CarveMap> {
        let used = self.used.clone().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "scan the volume before searching its free space"))?;
        Ok(CarveMap { start: 0, cluster: self.bs, count: self.src.len() / self.bs, used })
    }

    fn assemble(&self, nodes: &[Node]) -> (Scan, Vec<u8>) {
        let bs = self.bs;
        // every version of every tree object, newest first
        let mut versions: HashMap<(u32, u64), Vec<usize>> = HashMap::new();
        for (i, n) in nodes.iter().enumerate() {
            versions.entry((n.subtype, n.oid)).or_default().push(i);
        }
        for v in versions.values_mut() {
            v.sort_by_key(|&i| std::cmp::Reverse(nodes[i].xid));
        }
        // the live tree of each volume: from the newest root, each child in the newest version not newer than its parent
        let mut roots: Vec<usize> = Vec::new();
        for ((sub, _), v) in &versions {
            if *sub == FS_TREE {
                if let Some(&r) = v.iter().find(|&&i| nodes[i].root) {
                    roots.push(r);
                }
            }
        }
        let mut live_nodes: HashSet<usize> = HashSet::new();
        let mut missing = 0u64;
        for &r in &roots {
            let mut stack = vec![r];
            while let Some(i) = stack.pop() {
                if !live_nodes.insert(i) {
                    continue;
                }
                for &c in &nodes[i].children {
                    match versions.get(&(FS_TREE, c)).and_then(|v| v.iter().find(|&&j| nodes[j].xid <= nodes[i].xid)) {
                        Some(&j) => stack.push(j),
                        None => missing += 1,
                    }
                }
            }
        }
        let mut live_blocks: Vec<u64> = live_nodes.iter().map(|&i| nodes[i].block).collect();
        live_blocks.sort_unstable();

        // what is live
        let mut live_drec: HashSet<DrecKey> = HashSet::new();
        let mut live_ext: Vec<(u64, u64)> = Vec::new();
        for &i in &live_nodes {
            for r in &nodes[i].recs {
                match r {
                    Rec::Drec { parent, name, child, .. } => {
                        live_drec.insert((*parent, name.clone(), *child));
                    }
                    Rec::Extent { len, phys, .. } if *phys != 0 => live_ext.push((*phys, phys + len.div_ceil(bs))),
                    _ => {}
                }
            }
        }
        live_ext.sort();
        // longest end among the extents that start before each position, so "does anything cover [a, b)" is one lookup
        let mut reach: Vec<u64> = Vec::with_capacity(live_ext.len());
        for &(_, e) in &live_ext {
            reach.push(reach.last().map_or(e, |&m| m.max(e)));
        }

        // everything ever listed, newest version winning
        let mut inode: HashMap<u64, (u64, Rec)> = HashMap::new();
        let mut extents: HashMap<u64, ExtentMap> = HashMap::new();
        let mut owned: HashMap<u64, HashMap<u64, (u64, u64)>> = HashMap::new(); // owner -> phys -> (xid, len)
        let mut drecs: HashMap<DrecKey, (u64, bool)> = HashMap::new();
        for n in nodes {
            for r in &n.recs {
                match r {
                    Rec::Inode { id, .. } => {
                        if inode.get(id).is_none_or(|(x, _)| n.xid >= *x) {
                            inode.insert(*id, (n.xid, r.clone()));
                        }
                    }
                    Rec::Extent { owner, logical, len, phys, crypto } => {
                        let e = extents.entry(*owner).or_default();
                        if e.get(logical).is_none_or(|(x, ..)| n.xid >= *x) {
                            e.insert(*logical, (n.xid, *len, *phys, *crypto));
                        }
                    }
                    Rec::Owned { phys, len, owner } => {
                        let e = owned.entry(*owner).or_default();
                        if e.get(phys).is_none_or(|(x, _)| n.xid >= *x) {
                            e.insert(*phys, (n.xid, *len));
                        }
                    }
                    Rec::Drec { parent, name, child, is_dir } => {
                        let e = drecs.entry((*parent, name.clone(), *child)).or_insert((0, *is_dir));
                        e.0 = e.0.max(n.xid);
                    }
                }
            }
        }
        // where each id hangs: live entries first, then the newest old one
        let mut place: HashMap<u64, (u64, String)> = HashMap::new();
        let mut ranked: Vec<(&DrecKey, &(u64, bool))> = drecs.iter().collect();
        // macOS parks a file that is deleted while open under a made-up name in the private folder (id 3); its real name wins
        const PRIVATE_DIR: u64 = 3;
        ranked.sort_by_key(|(k, v)| (live_drec.contains(*k), k.0 != PRIVATE_DIR, v.0));
        let named: HashSet<u64> = drecs.keys().filter(|k| k.0 != PRIVATE_DIR).map(|k| k.2).collect();
        for (k, _) in ranked {
            place.insert(k.2, (k.0, k.1.clone()));
        }
        let path_of = |child: u64| -> String {
            let mut parts = Vec::new();
            let mut cur = child;
            for _ in 0..64 {
                let Some((p, name)) = place.get(&cur) else {
                    parts.push("$Orphan".to_string());
                    break;
                };
                parts.push(name.clone());
                if *p == ROOT_DIR {
                    break;
                }
                cur = *p;
            }
            parts.reverse();
            parts.join("/")
        };
        let in_live = |a: u64, b: u64| -> bool {
            let i = live_ext.partition_point(|&(s, _)| s < b);
            let j = live_blocks.partition_point(|&x| x < a);
            (i > 0 && reach[i - 1] > a) || live_blocks.get(j).is_some_and(|&x| x < b)
        };

        let mut used = vec![0u8; ((self.src.len() / bs) as usize).div_ceil(8)];
        let mut mark = |a: u64, b: u64| {
            for blk in a..b {
                if let Some(byte) = used.get_mut((blk / 8) as usize) {
                    *byte |= 1 << (blk % 8);
                }
            }
        };
        for &(a, b) in &live_ext {
            mark(a, b);
        }
        for &blk in &live_blocks {
            mark(blk, blk + 1);
        }
        let mut scan = Scan { records: nodes.len() as u64, damaged_records: missing, ..Scan::default() };
        for ((parent, name, child), (_, is_dir)) in &drecs {
            if *parent == PRIVATE_DIR && named.contains(child) {
                continue;
            }
            let live = live_drec.contains(&(*parent, name.clone(), *child));
            let path = path_of(*child);
            let (mut data, mut rating, mut note, mut size) = (Data::None, Rating::Intact, String::new(), 0u64);
            if !*is_dir {
                if let Some((_, Rec::Inode { private, size: s, .. })) = inode.get(child) {
                    size = s.unwrap_or(0);
                    let (d, r, n) = self.locate(*private, size, extents.get(private), owned.get(private), &in_live, live);
                    (data, rating, note) = (d, r, n);
                } else {
                    (data, rating, note) = (Data::Unsupported("no inode record left"), Rating::Unknown, "the file's record is gone; only its name is left".into());
                }
            }
            scan.items.push(Found { id: *child, path, name: name.clone(), size, mtime: 0, is_dir: *is_dir, deleted: !live, rating, note, data });
        }
        (scan, used)
    }

    /// The runs of a file, from its extent records plus, for a deleted file, the blocks the ownership tree names.
    fn locate(&self, _private: u64, size: u64, ext: Option<&ExtentMap>, owned: Option<&HashMap<u64, (u64, u64)>>, in_live: &dyn Fn(u64, u64) -> bool, live: bool) -> (Data, Rating, String) {
        let bs = self.bs;
        if size == 0 {
            return (Data::None, Rating::Intact, String::new());
        }
        let need = size.div_ceil(bs);
        let mut runs: Vec<Run> = Vec::new();
        let mut covered = 0u64; // blocks from the front that the extent records account for
        let mut head_blocks: HashSet<u64> = HashSet::new();
        if let Some(e) = ext {
            let mut keys: Vec<_> = e.iter().collect();
            keys.sort_by_key(|(l, _)| **l);
            for (&logical, &(_, len, phys, crypto)) in keys {
                if crypto != 0 {
                    return (Data::Unsupported("encrypted"), Rating::Unknown, "the volume is encrypted (not supported)".into());
                }
                if logical % bs != 0 || logical / bs != covered {
                    break; // a gap: what follows cannot be placed from these records
                }
                let blocks = len.div_ceil(bs);
                runs.push(Run { vcn: covered, lcn: if phys == 0 { None } else { Some(phys) }, len: blocks });
                if phys != 0 {
                    head_blocks.extend(phys..phys + blocks);
                }
                covered += blocks;
            }
        }
        let mut note = String::new();
        let mut complete = covered >= need;
        if !complete && !live {
            // a big file loses its last extent records first; the blocks it owned are still named by the ownership tree
            if let Some(o) = owned {
                let mut tail: Vec<u64> = Vec::new();
                for (&p, &(_, len)) in o {
                    for b in p..p + len.max(1) {
                        if !head_blocks.contains(&b) {
                            tail.push(b);
                        }
                    }
                }
                tail.sort_unstable();
                tail.dedup();
                if covered + tail.len() as u64 == need {
                    for b in tail {
                        match runs.last_mut() {
                            Some(r) if r.lcn.is_some_and(|l| l + r.len == b) && r.vcn + r.len == covered => {
                                r.len += 1;
                                covered += 1;
                            }
                            _ => {
                                runs.push(Run { vcn: covered, lcn: Some(b), len: 1 });
                                covered += 1;
                            }
                        }
                    }
                    complete = true;
                    note = "the end of the file was completed from the blocks the ownership tree lists".into();
                } else if covered + (tail.len() as u64) > need && !tail.is_empty() {
                    note = format!("{} blocks are owned beyond what the size needs; not used", covered + tail.len() as u64 - need);
                }
            }
        }
        if !complete {
            let why = format!("only {covered} of {need} blocks can be placed");
            return (Data::Runs(runs), Rating::Partly, if note.is_empty() { why } else { format!("{why}; {note}") });
        }
        if live {
            return (Data::Runs(runs), Rating::Intact, note);
        }
        let (mut total, mut taken) = (0u64, 0u64);
        for r in &runs {
            if let Some(l) = r.lcn {
                total += r.len;
                // checked against the blocks live files and live tree nodes use now; the space bitmap is not read
                if in_live(l, l + r.len) {
                    taken += (l..l + r.len).filter(|&b| in_live(b, b + 1)).count() as u64;
                }
            }
        }
        let (rating, extra) = if taken == 0 {
            (Rating::Likely, String::new())
        } else if taken == total {
            (Rating::Overwritten, format!("all {total} blocks are used by live files now"))
        } else {
            (Rating::Partly, format!("{taken} of {total} blocks are used by live files now"))
        };
        let note = [note, extra].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("; ");
        (Data::Runs(runs), rating, note)
    }

    /// Copies one file to `dest` (which must not exist).
    pub fn recover(&mut self, f: &Found, dest: &Path) -> io::Result<Report> {
        let mut out = create_new(dest)?;
        let mut report = Report::default();
        match &f.data {
            Data::None | Data::Span { .. } => {}
            Data::Resident(b) => out.write_all(b)?,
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
                report = copy_runs(&mut self.src, runs, f.size, bs, &|c| c * bs, &mut out)?;
            }
        }
        out.flush()?;
        Ok(report)
    }
}
