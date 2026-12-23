//! btrfs on one device: lists the files of the default file tree, and finds deleted ones in the older copies of the tree that
//! copy-on-write leaves on the disk. Read-only.
//!
//! btrfs never rewrites a tree node in place: a change writes new nodes and moves the root. After a delete, the old leaves
//! that listed the file stay where they were until their space is reused. The deep scan reads every node-sized block of
//! the volume, keeps the ones that claim their own address (the address is in the node header, so a block copied or left
//! over from elsewhere does not pass), and takes from them the inodes, names and extents of files the current tree no
//! longer has. When the same item exists in several copies, the newest copy wins.
//! Not handled: several devices (RAID profiles), compressed or encrypted extents, subvolumes other than the default one.
//! Node checksums are not checked; the address, the file system id and the bounds of every item are.
use crate::carve::CarveMap;
use crate::source::Source;
use crate::{copy_runs, create_new, Data, Found, Rating, Report, Run, Scan};
use std::collections::{HashMap, HashSet};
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

const SUPER_AT: u64 = 0x10000;
const HEADER: usize = 101;
const ROOT_TREE_FS: u64 = 5;
const ROOT_TREE_EXTENT: u64 = 2;
const FIRST_INODE: u64 = 256;
const INODE_ITEM: u8 = 1;
const DIR_INDEX: u8 = 96;
const EXTENT_DATA: u8 = 108;
const ROOT_ITEM: u8 = 132;
const EXTENT_ITEM: u8 = 168;
const CHUNK_ITEM: u8 = 228;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
struct Key {
    objectid: u64,
    ty: u8,
    offset: u64,
}

impl Key {
    fn read(b: &[u8], o: usize) -> Key {
        Key { objectid: le64(b, o), ty: b.get(o + 8).copied().unwrap_or(0), offset: le64(b, o + 9) }
    }
}

#[derive(Clone)]
struct Chunk {
    logical: u64,
    len: u64,
    /// (device id, byte offset on that device)
    stripes: Vec<(u64, u64)>,
}

pub struct Btrfs<S: Source> {
    src: S,
    node_size: u64,
    sector: u64,
    fsid: [u8; 16],
    devid: u64,
    num_devices: u64,
    root: u64,
    chunk_root: u64,
    chunks: Vec<Chunk>,
}

struct InodeInfo {
    size: u64,
    mode: u32,
    mtime: i64,
}

struct Extent {
    file_offset: u64,
    kind: Ex,
}

enum Ex {
    Inline(Vec<u8>),
    Disk { bytenr: u64, disk_len: u64, offset: u64, len: u64 },
    Unsupported(&'static str),
}

#[derive(Default)]
struct Tree {
    inodes: HashMap<u64, InodeInfo>,
    /// child inode -> (parent inode, name, is folder)
    names: HashMap<u64, (u64, String, bool)>,
    extents: HashMap<u64, Vec<Extent>>,
}

impl<S: Source> Btrfs<S> {
    pub fn open(mut src: S) -> io::Result<Btrfs<S>> {
        let mut sb = vec![0u8; 4096];
        src.read_at(SUPER_AT, &mut sb)?;
        if &sb[0x40..0x48] != b"_BHRfS_M" {
            return Err(bad("not a btrfs volume"));
        }
        let (sector, node_size) = (le32(&sb, 0x90) as u64, le32(&sb, 0x94) as u64);
        if !sector.is_power_of_two() || !(512..=65536).contains(&sector) || !node_size.is_power_of_two() || !(4096..=65536).contains(&node_size) || node_size < sector {
            return Err(bad("not a btrfs volume (bad sizes in the superblock)"));
        }
        let sys_len = le32(&sb, 0xA0) as usize;
        if sys_len > 2048 {
            return Err(bad("bad system chunk array size"));
        }
        let mut v = Btrfs {
            src,
            node_size,
            sector,
            fsid: sb[0x20..0x30].try_into().unwrap(),
            devid: le64(&sb, 0xC9),
            num_devices: le64(&sb, 0x88),
            root: le64(&sb, 0x50),
            chunk_root: le64(&sb, 0x58),
            chunks: Vec::new(),
        };
        // the chunks the superblock carries are the ones needed to read the chunk tree
        let arr = &sb[0x32B..0x32B + sys_len];
        let mut at = 0usize;
        while at + 17 + 48 <= arr.len() {
            let key = Key::read(arr, at);
            let c = &arr[at + 17..];
            let n = le16(c, 44) as usize;
            if key.ty != CHUNK_ITEM || n == 0 || n > 16 || 48 + n * 32 > c.len() {
                break;
            }
            v.chunks.push(Chunk { logical: key.offset, len: le64(c, 0), stripes: (0..n).map(|i| (le64(c, 48 + i * 32), le64(c, 56 + i * 32))).collect() });
            at += 17 + 48 + n * 32;
        }
        if v.chunks.is_empty() {
            return Err(bad("the superblock has no system chunk"));
        }
        let mut found = Vec::new();
        let _ = v.walk(v.chunk_root, &mut |k, d| {
            if k.ty == CHUNK_ITEM && d.len() >= 48 {
                let n = le16(d, 44) as usize;
                if n > 0 && n <= 16 && 48 + n * 32 <= d.len() {
                    found.push(Chunk { logical: k.offset, len: le64(d, 0), stripes: (0..n).map(|i| (le64(d, 48 + i * 32), le64(d, 56 + i * 32))).collect() });
                }
            }
        });
        for c in found {
            if !v.chunks.iter().any(|x| x.logical == c.logical) {
                v.chunks.push(c);
            }
        }
        Ok(v)
    }

    pub(crate) fn geometry(&self) -> (u64, i64) {
        (self.sector, 0)
    }

    pub fn source(&mut self) -> &mut S {
        &mut self.src
    }

    /// Where a logical address lies on this device, and how many bytes follow before the chunk ends.
    fn physical(&self, logical: u64) -> Option<(u64, u64)> {
        let c = self.chunks.iter().find(|c| logical >= c.logical && logical - c.logical < c.len)?;
        let s = c.stripes.iter().find(|s| s.0 == self.devid).or_else(|| (self.num_devices <= 1).then(|| &c.stripes[0]))?;
        Some((s.1 + (logical - c.logical), c.len - (logical - c.logical)))
    }

    fn header_ok(&self, n: &[u8], logical: u64) -> bool {
        n.len() >= HEADER && n[0x20..0x30] == self.fsid && le64(n, 0x30) == logical && n[0x64] <= 8 && (le32(n, 0x60) as usize) < n.len() / 25
    }

    fn read_node(&mut self, logical: u64) -> Option<Vec<u8>> {
        let (p, left) = self.physical(logical)?;
        if left < self.node_size {
            return None;
        }
        let mut n = vec![0u8; self.node_size as usize];
        self.src.read_at(p, &mut n).ok()?;
        self.header_ok(&n, logical).then_some(n)
    }

    /// Calls `f` for every item of the tree at `root`, in key order. A node that cannot be read is skipped; loops are cut.
    fn walk(&mut self, root: u64, f: &mut dyn FnMut(Key, &[u8])) -> Result<(), &'static str> {
        let mut seen = HashSet::new();
        self.walk_node(root, 0, &mut seen, f)
    }

    fn walk_node(&mut self, logical: u64, depth: u32, seen: &mut HashSet<u64>, f: &mut dyn FnMut(Key, &[u8])) -> Result<(), &'static str> {
        if depth > 9 || !seen.insert(logical) {
            return Ok(());
        }
        let Some(n) = self.read_node(logical) else { return Err("a tree node cannot be read") };
        let (count, level) = (le32(&n, 0x60) as usize, n[0x64]);
        if level == 0 {
            for i in 0..count {
                let at = HEADER + i * 25;
                let (off, size) = (le32(&n, at + 17) as usize, le32(&n, at + 21) as usize);
                if let Some(d) = (HEADER + off).checked_add(size).and_then(|e| n.get(HEADER + off..e)) {
                    f(Key::read(&n, at), d);
                }
            }
        } else {
            for i in 0..count {
                let at = HEADER + i * 33;
                if at + 33 > n.len() {
                    break;
                }
                let _ = self.walk_node(le64(&n, at + 17), depth + 1, seen, f);
            }
        }
        Ok(())
    }

    fn tree_root(&mut self, objectid: u64) -> Option<u64> {
        let mut best: Option<(u64, u64)> = None;
        let root = self.root;
        let _ = self.walk(root, &mut |k, d| {
            if k.objectid == objectid && k.ty == ROOT_ITEM && d.len() >= 184 && best.is_none_or(|b| k.offset >= b.0) {
                best = Some((k.offset, le64(d, 176)));
            }
        });
        best.map(|b| b.1)
    }

    fn collect(tree: &mut Tree, k: Key, d: &[u8]) {
        match k.ty {
            INODE_ITEM if d.len() >= 144 => {
                tree.inodes.insert(k.objectid, InodeInfo { size: le64(d, 16), mode: le32(d, 52), mtime: le64(d, 136) as i64 });
            }
            DIR_INDEX if d.len() >= 30 => {
                let name_len = le16(d, 27) as usize;
                if let Some(name) = d.get(30..30 + name_len) {
                    let child = le64(d, 0);
                    if child >= FIRST_INODE {
                        tree.names.insert(child, (k.objectid, String::from_utf8_lossy(name).into_owned(), d[29] == 2));
                    }
                }
            }
            EXTENT_DATA if d.len() >= 21 => {
                let kind = if d[16] != 0 || d[17] != 0 {
                    Ex::Unsupported("the data is compressed or encrypted, which this version cannot copy")
                } else if d[20] == 0 {
                    Ex::Inline(d[21..].to_vec())
                } else if d.len() >= 53 {
                    Ex::Disk { bytenr: le64(d, 21), disk_len: le64(d, 29), offset: le64(d, 37), len: le64(d, 45) }
                } else {
                    Ex::Unsupported("a damaged extent item")
                };
                tree.extents.entry(k.objectid).or_default().push(Extent { file_offset: k.offset, kind: if d[20] == 2 { Ex::Disk { bytenr: 0, disk_len: 0, offset: 0, len: le64(d, 45) } } else { kind } });
            }
            _ => {}
        }
    }

    /// The addresses and sizes of all extents the extent tree lists as in use, sorted.
    fn allocated(&mut self) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        if let Some(root) = self.tree_root(ROOT_TREE_EXTENT) {
            let _ = self.walk(root, &mut |k, _| {
                if k.ty == EXTENT_ITEM {
                    out.push((k.objectid, k.offset));
                }
            });
        }
        out.sort_unstable();
        out
    }

    pub fn carve_map(&mut self) -> io::Result<CarveMap> {
        let count = self.src.len() / self.sector;
        let mut used = vec![0xFFu8; (count as usize).div_ceil(8)];
        let sector = self.sector;
        let set = move |used: &mut [u8], from: u64, len: u64, on: bool| {
            for b in from / sector..(from + len).div_ceil(sector).min(count) {
                if on {
                    used[(b / 8) as usize] |= 1 << (b % 8);
                } else {
                    used[(b / 8) as usize] &= !(1 << (b % 8));
                }
            }
        };
        let chunks = self.chunks.clone();
        for c in &chunks {
            if let Some((p, _)) = self.physical(c.logical) {
                set(&mut used, p, c.len, false);
            }
        }
        for (b, l) in self.allocated() {
            if let Some((p, _)) = self.physical(b) {
                set(&mut used, p, l, true);
            }
        }
        // the tree nodes themselves are in the extent tree as metadata items; the superblock area is not part of any chunk
        Ok(CarveMap { start: 0, cluster: self.sector, count, used })
    }

    pub fn scan(&mut self) -> io::Result<Scan> {
        self.scan_inner(false, &mut |_, _| true)
    }

    /// [`Btrfs::scan`], and a read of the whole volume for older copies of the file tree. `progress(done, total)` is in bytes.
    pub fn scan_deep(&mut self, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        self.scan_inner(true, progress)
    }

    fn scan_inner(&mut self, deep: bool, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        if self.num_devices > 1 {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "this btrfs spans several devices, which this version cannot read"));
        }
        let fs_root = self.tree_root(ROOT_TREE_FS).ok_or_else(|| bad("the file tree's root cannot be found"))?;
        let mut live = Tree::default();
        self.walk(fs_root, &mut |k, d| Self::collect(&mut live, k, d)).map_err(bad)?;
        let mut old = Tree::default();
        if deep {
            self.old_leaves(&mut old, progress)?;
        }
        let allocated = self.allocated();
        let in_use = |bytenr: u64, len: u64| allocated.iter().any(|&(b, l)| b < bytenr + len && bytenr < b + l);

        let mut scan = Scan::default();
        let path_of = |ino: u64, names: &HashMap<u64, (u64, String, bool)>| -> String {
            let mut parts = Vec::new();
            let mut cur = ino;
            for _ in 0..64 {
                if cur == FIRST_INODE {
                    parts.reverse();
                    return parts.join("/");
                }
                match names.get(&cur) {
                    Some((p, n, _)) => {
                        parts.push(n.clone());
                        cur = *p;
                    }
                    None => {
                        parts.push(format!("dir-{cur}"));
                        parts.push("$Orphan".into());
                        parts.reverse();
                        return parts.join("/");
                    }
                }
            }
            parts.push("$Orphan".into());
            parts.reverse();
            parts.join("/")
        };
        // the names: the old ones fill in what the live tree does not have
        let mut names = live.names.clone();
        for (k, v) in &old.names {
            names.entry(*k).or_insert_with(|| v.clone());
        }
        let mut list: Vec<(u64, bool)> = live.inodes.keys().map(|&i| (i, false)).collect();
        list.extend(old.inodes.keys().filter(|i| !live.inodes.contains_key(i)).map(|&i| (i, true)));
        list.sort_unstable();
        for (ino, stale) in list {
            if ino < FIRST_INODE + 1 {
                continue;
            }
            let (info, extents) = if stale { (&old.inodes[&ino], old.extents.get(&ino)) } else { (&live.inodes[&ino], live.extents.get(&ino)) };
            let is_dir = info.mode & 0xF000 == 0x4000;
            if !is_dir && info.mode & 0xF000 != 0x8000 {
                continue;
            }
            scan.records += 1;
            let path = match names.get(&ino) {
                Some((p, n, _)) => {
                    let up = if *p == FIRST_INODE { String::new() } else { path_of(*p, &names) };
                    if up.is_empty() { n.clone() } else { format!("{up}/{n}") }
                }
                None => format!("$Lost/inode-{ino}"),
            };
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            if is_dir {
                scan.items.push(Found { id: ino, path, name, size: 0, mtime: info.mtime, is_dir: true, deleted: stale, rating: Rating::Intact, note: String::new(), data: Data::None });
                continue;
            }
            let mut exts: Vec<&Extent> = extents.map(|e| e.iter().collect()).unwrap_or_default();
            exts.sort_by_key(|e| e.file_offset);
            let (data, mut rating, mut note) = self.file_data(&exts, info.size, stale, &in_use);
            if stale && matches!(data, Data::Runs(_)) && rating == Rating::Intact {
                rating = Rating::Likely;
                note = "found in an older copy of the file tree; the file system no longer lists it".into();
            } else if stale && !note.is_empty() {
                note = format!("found in an older copy of the file tree; {note}");
            }
            scan.items.push(Found { id: ino, path, name, size: info.size, mtime: info.mtime, is_dir: false, deleted: stale, rating, note, data });
        }
        Ok(scan)
    }

    fn file_data(&self, exts: &[&Extent], size: u64, stale: bool, in_use: &dyn Fn(u64, u64) -> bool) -> (Data, Rating, String) {
        if size == 0 {
            return (Data::None, Rating::Intact, String::new());
        }
        if exts.is_empty() {
            return (Data::Unsupported("no extent items for the file"), Rating::Unknown, "no extent items were found for the file".into());
        }
        if let Some(Extent { kind: Ex::Unsupported(why), .. }) = exts.iter().find(|e| matches!(e.kind, Ex::Unsupported(_))) {
            return (Data::Unsupported(why), Rating::Unknown, why.to_string());
        }
        if let Ex::Inline(bytes) = &exts[0].kind {
            return (Data::Resident(bytes[..bytes.len().min(size as usize)].to_vec()), Rating::Intact, String::new());
        }
        let mut runs: Vec<Run> = Vec::new();
        let (mut total, mut taken) = (0u64, 0u64);
        for e in exts {
            let Ex::Disk { bytenr, disk_len, offset, len } = e.kind else { continue };
            if e.file_offset % self.sector != 0 || len % self.sector != 0 || offset % self.sector != 0 {
                return (Data::Unsupported("an extent that is not aligned to sectors"), Rating::Unknown, "an extent is not aligned to sectors".into());
            }
            let lcn = if bytenr == 0 {
                None
            } else {
                match self.physical(bytenr + offset) {
                    Some((p, left)) if left >= len => Some(p / self.sector),
                    _ => return (Data::Unsupported("an extent lies on another device"), Rating::Unknown, "an extent lies outside this device".into()),
                }
            };
            if bytenr != 0 {
                total += 1;
                if stale && in_use(bytenr, disk_len.max(1)) {
                    taken += 1;
                }
            }
            runs.push(Run { vcn: e.file_offset / self.sector, lcn, len: len / self.sector });
        }
        let (rating, note) = if taken == 0 {
            (Rating::Intact, String::new())
        } else if taken == total {
            (Rating::Overwritten, "all of its extents belong to other files now".to_string())
        } else {
            (Rating::Partly, format!("{taken} of {total} extents belong to other files now"))
        };
        (Data::Runs(runs), rating, note)
    }

    /// Reads every node-sized block of every chunk, keeps the leaves of the file tree that carry their own address, and
    /// takes their items. Between copies of one item the newer leaf wins.
    fn old_leaves(&mut self, tree: &mut Tree, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<()> {
        // a damaged chunk item can claim any length: only the part that lies on the device is read
        let device = self.src.len();
        let mut chunks = self.chunks.clone();
        for c in &mut chunks {
            c.len = match self.physical(c.logical) {
                Some((p, _)) => c.len.min(device.saturating_sub(p)),
                None => 0,
            };
        }
        let total: u64 = chunks.iter().map(|c| c.len).sum();
        let mut done = 0u64;
        let mut newest: HashMap<Key, (u64, Vec<u8>)> = HashMap::new();
        let step = (4u64 << 20).max(self.node_size);
        for c in &chunks {
            let Some((phys, _)) = self.physical(c.logical) else { continue };
            let mut at = 0u64;
            while at < c.len {
                let n = step.min(c.len - at) as usize;
                let mut buf = vec![0u8; n];
                crate::source::read_best_effort(&mut self.src, phys + at, &mut buf, self.sector);
                for (i, node) in buf.chunks_exact(self.node_size as usize).enumerate() {
                    let logical = c.logical + at + (i as u64) * self.node_size;
                    if node[0x64] != 0 || le64(node, 0x58) != ROOT_TREE_FS || !self.header_ok(node, logical) {
                        continue;
                    }
                    let generation = le64(node, 0x50);
                    for j in 0..le32(node, 0x60) as usize {
                        let a = HEADER + j * 25;
                        let (off, size) = (le32(node, a + 17) as usize, le32(node, a + 21) as usize);
                        let Some(d) = (HEADER + off).checked_add(size).and_then(|e| node.get(HEADER + off..e)) else { continue };
                        let k = Key::read(node, a);
                        if matches!(k.ty, INODE_ITEM | DIR_INDEX | EXTENT_DATA) && k.objectid >= FIRST_INODE && newest.get(&k).is_none_or(|o| o.0 < generation) {
                            newest.insert(k, (generation, d.to_vec()));
                        }
                    }
                }
                at += n as u64;
                done += n as u64;
                if !progress(done, total) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
                }
            }
        }
        let mut keys: Vec<&Key> = newest.keys().collect();
        keys.sort_unstable();
        for k in keys {
            Self::collect(tree, *k, &newest[k].1);
        }
        Ok(())
    }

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
                let s = self.sector;
                report = copy_runs(&mut self.src, runs, f.size, s, &|b| b * s, &mut out)?;
            }
        }
        out.flush()?;
        Ok(report)
    }
}
