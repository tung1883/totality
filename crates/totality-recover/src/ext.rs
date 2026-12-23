//! ext2, ext3 and ext4: lists the files, deleted ones included, and copies them out. Read-only.
//!
//! What a delete leaves behind differs by version, and the driver uses all of it:
//! * the folder entry's name stays in the slack of the folder block (the entry before it just grows over it);
//! * ext2 keeps the block pointers of the deleted inode; ext4 empties the extent list's count but leaves the first extents
//!   where they were, and sets the size to zero;
//! * the journal (ext3 and ext4) holds older copies of inode table blocks, from before the delete.
//!
//! A file rebuilt from leftovers is never rated better than `Likely`.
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
fn be32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map_or(0, |x| u32::from_be_bytes(x.try_into().unwrap()))
}

const INCOMPAT_64BIT: u32 = 0x80;
const INCOMPAT_EXTENTS: u32 = 0x40;
const INODE_EXTENTS: u32 = 0x80000;
const INODE_INLINE: u32 = 0x1000_0000;
const JBD2_MAGIC: u32 = 0xC03B_3998;

#[derive(Clone, Copy, Default)]
struct Group {
    block_bitmap: u64,
    inode_bitmap: u64,
    inode_table: u64,
}

#[derive(Clone)]
struct Inode {
    mode: u16,
    size: u64,
    mtime: i64,
    dtime: u32,
    links: u16,
    flags: u32,
    block: [u8; 60],
}

impl Inode {
    fn parse(raw: &[u8]) -> Inode {
        let mut block = [0u8; 60];
        block.copy_from_slice(&raw[0x28..0x64]);
        Inode { mode: le16(raw, 0), size: le32(raw, 4) as u64 | (le32(raw, 0x6C) as u64) << 32, mtime: le32(raw, 0x10) as i64, dtime: le32(raw, 0x14), links: le16(raw, 0x1A), flags: le32(raw, 0x20), block }
    }
    fn is_dir(&self) -> bool {
        self.mode & 0xF000 == 0x4000
    }
    fn is_file(&self) -> bool {
        self.mode & 0xF000 == 0x8000
    }
}

struct Dirent {
    ino: u64,
    name: String,
    /// found in the slack behind a live entry: the folder no longer lists it
    stale: bool,
}

pub struct Ext<S: Source> {
    src: S,
    bs: u64,
    blocks: u64,
    first_data_block: u64,
    blocks_per_group: u64,
    inodes_per_group: u64,
    inode_size: u64,
    incompat: u32,
    groups: Vec<Group>,
    journal_inum: u64,
    has_journal: bool,
}

impl<S: Source> Ext<S> {
    pub fn open(mut src: S) -> io::Result<Ext<S>> {
        let mut sb = [0u8; 1024];
        src.read_at(1024, &mut sb)?;
        if le16(&sb, 0x38) != 0xEF53 {
            return Err(bad("not an ext volume"));
        }
        let log = le32(&sb, 0x18);
        let (bpg, ipg) = (le32(&sb, 0x20) as u64, le32(&sb, 0x28) as u64);
        if log > 6 || bpg == 0 || ipg == 0 || le32(&sb, 0) == 0 {
            return Err(bad("not an ext volume (bad superblock values)"));
        }
        let bs = 1024u64 << log;
        let incompat = le32(&sb, 0x60);
        let rev = le32(&sb, 0x4C);
        let inode_size = if rev >= 1 { le16(&sb, 0x58) as u64 } else { 128 };
        if inode_size < 128 || inode_size > bs || !inode_size.is_power_of_two() {
            return Err(bad("bad inode size"));
        }
        let hi = if incompat & INCOMPAT_64BIT != 0 { le32(&sb, 0x150) as u64 } else { 0 };
        let blocks = le32(&sb, 4) as u64 | hi << 32;
        let first = le32(&sb, 0x14) as u64;
        if blocks == 0 || blocks >= 1 << 48 || first >= blocks {
            return Err(bad("bad block count"));
        }
        let ngroups = (blocks - first).div_ceil(bpg);
        // sizes that a damaged superblock can make absurd must not become allocations
        if ngroups > 1 << 22 || ipg.saturating_mul(inode_size) > 1 << 28 || bpg > 1 << 24 || (blocks - first) / bpg.max(1) > 1 << 22 {
            return Err(bad("not an ext volume (sizes in the superblock make no sense)"));
        }
        let desc = if incompat & INCOMPAT_64BIT != 0 { (le16(&sb, 0xFE) as usize).max(64) } else { 32 };
        let mut gdt = vec![0u8; ngroups as usize * desc];
        src.read_at((first + 1) * bs, &mut gdt)?;
        let groups = (0..ngroups as usize)
            .map(|g| {
                let d = &gdt[g * desc..(g + 1) * desc];
                let wide = desc >= 64;
                let at = |lo: usize, hi: usize| le32(d, lo) as u64 | if wide { (le32(d, hi) as u64) << 32 } else { 0 };
                Group { block_bitmap: at(0, 0x20), inode_bitmap: at(4, 0x24), inode_table: at(8, 0x28) }
            })
            .collect::<Vec<_>>();
        if groups.iter().any(|g| g.inode_table == 0 || g.inode_table >= blocks || g.block_bitmap >= blocks || g.inode_bitmap >= blocks) {
            return Err(bad("the group descriptors point outside the volume"));
        }
        Ok(Ext { src, bs, blocks, first_data_block: first, blocks_per_group: bpg, inodes_per_group: ipg, inode_size, incompat, groups, journal_inum: le32(&sb, 0xE0) as u64, has_journal: le32(&sb, 0x5C) & 4 != 0 })
    }

    pub(crate) fn geometry(&self) -> (u64, i64) {
        (self.bs, 0)
    }

    pub fn source(&mut self) -> &mut S {
        &mut self.src
    }

    pub fn kind(&self) -> &'static str {
        if self.incompat & INCOMPAT_EXTENTS != 0 {
            "ext4"
        } else if self.has_journal {
            "ext3"
        } else {
            "ext2"
        }
    }

    fn read_block(&mut self, b: u64) -> io::Result<Vec<u8>> {
        let mut v = vec![0u8; self.bs as usize];
        if b >= self.blocks {
            return Err(bad("block outside the volume"));
        }
        self.src.read_at(b * self.bs, &mut v)?;
        Ok(v)
    }

    fn block_bitmap(&mut self) -> io::Result<Vec<u8>> {
        // one bit per block counted from the first data block; stored per group
        let per = self.blocks_per_group as usize;
        let mut all = vec![0u8; (self.groups.len() * per).div_ceil(8) + 1];
        for g in 0..self.groups.len() {
            let blk = self.read_block(self.groups[g].block_bitmap)?;
            for i in 0..per.min(self.bs as usize * 8) {
                if blk[i / 8] >> (i % 8) & 1 != 0 {
                    let bit = g * per + i;
                    all[bit / 8] |= 1 << (bit % 8);
                }
            }
        }
        Ok(all)
    }

    fn in_use(&self, bitmap: &[u8], block: u64) -> bool {
        let bit = block.saturating_sub(self.first_data_block) as usize;
        bitmap.get(bit / 8).is_some_and(|b| b >> (bit % 8) & 1 != 0)
    }

    pub fn carve_map(&mut self) -> io::Result<CarveMap> {
        let bm = self.block_bitmap()?;
        // the map starts at the first data block, which is block 0 for 4 KB blocks
        Ok(CarveMap { start: self.first_data_block * self.bs, cluster: self.bs, count: self.blocks - self.first_data_block, used: bm })
    }

    fn inode_at(&mut self, table_block: u64, idx: u64) -> io::Result<Inode> {
        let mut raw = vec![0u8; self.inode_size as usize];
        self.src.read_at(table_block * self.bs + idx * self.inode_size, &mut raw)?;
        Ok(Inode::parse(&raw))
    }

    fn inode(&mut self, n: u64) -> io::Result<Inode> {
        let g = ((n - 1) / self.inodes_per_group) as usize;
        let group = self.groups.get(g).ok_or_else(|| bad("inode number outside the volume"))?;
        let t = group.inode_table;
        self.inode_at(t, (n - 1) % self.inodes_per_group)
    }

    fn plausible(&self, start: u64, len: u64) -> bool {
        len > 0 && start >= self.first_data_block && start.checked_add(len).is_some_and(|e| e <= self.blocks)
    }

    /// The runs of an inode's data. `stale` is for a deleted inode: the extent count is zero but the entries may still be
    /// there, so they are read and each one checked for sense.
    fn runs(&mut self, ino: &Inode, stale: bool) -> Result<Vec<Run>, &'static str> {
        if ino.flags & INODE_INLINE != 0 {
            return Err("the data is stored inside the inode (inline data), which this version cannot copy");
        }
        if ino.flags & INODE_EXTENTS != 0 {
            let mut runs = Vec::new();
            let block = ino.block;
            self.extent_node(&block, 0, stale, &mut runs)?;
            runs.sort_by_key(|r| r.vcn);
            return Ok(runs);
        }
        self.block_map(ino)
    }

    fn extent_node(&mut self, node: &[u8], depth_seen: u32, stale: bool, out: &mut Vec<Run>) -> Result<(), &'static str> {
        if le16(node, 0) != 0xF30A {
            return Err("no extent header");
        }
        let (mut entries, depth) = (le16(node, 2) as usize, le16(node, 6));
        let max = (node.len().saturating_sub(12)) / 12;
        if stale && entries == 0 {
            entries = max.min(4);
        }
        if entries > max || depth_seen > 5 {
            return Err("damaged extent tree");
        }
        for i in 0..entries {
            let e = &node[12 + i * 12..24 + i * 12];
            if depth == 0 {
                let mut len = le16(e, 4) as u64;
                let unwritten = len > 32768;
                if unwritten {
                    len -= 32768;
                }
                let start = le32(e, 8) as u64 | (le16(e, 6) as u64) << 32;
                if stale && (len == 0 || !self.plausible(start, len)) {
                    break; // the leftovers end where the entries stop making sense
                }
                if !self.plausible(start, len) {
                    return Err("an extent points outside the volume");
                }
                out.push(Run { vcn: le32(e, 0) as u64, lcn: if unwritten { None } else { Some(start) }, len });
            } else if !stale {
                let leaf = le32(e, 4) as u64 | (le16(e, 8) as u64) << 32;
                let blk = self.read_block(leaf).map_err(|_| "an extent index block cannot be read")?;
                self.extent_node(&blk, depth_seen + 1, false, out)?;
            }
        }
        Ok(())
    }

    fn block_map(&mut self, ino: &Inode) -> Result<Vec<Run>, &'static str> {
        let ptrs = ino.block;
        // a stale inode may have no size left: read as much as the pointers give, but never an absurd amount
        let limit = (ino.size.div_ceil(self.bs).max(12) as usize).min(1 << 22);
        let mut blocks: Vec<u64> = (0..12).map(|i| le32(&ptrs, i * 4) as u64).collect();
        let per = (self.bs / 4) as usize;
        for (slot, depth) in [(12usize, 1u32), (13, 2), (14, 3)] {
            if blocks.len() >= limit {
                break;
            }
            let b = le32(&ptrs, slot * 4) as u64;
            if b == 0 {
                // a hole of the right size keeps later blocks at the right place
                let n = per.saturating_pow(depth).min(limit - blocks.len());
                blocks.extend(std::iter::repeat_n(0, n));
                continue;
            }
            self.indirect(b, depth, limit, &mut blocks).map_err(|_| "an indirect block cannot be read")?;
        }
        let want = ino.size.div_ceil(self.bs) as usize;
        let mut runs: Vec<Run> = Vec::new();
        for (i, &b) in blocks.iter().enumerate() {
            if i >= want.max(12) && b == 0 {
                continue;
            }
            if b != 0 && !self.plausible(b, 1) {
                return Err("a block pointer points outside the volume");
            }
            match runs.last_mut() {
                Some(r) if b != 0 && r.lcn.is_some_and(|l| l + r.len == b) && r.vcn + r.len == i as u64 => r.len += 1,
                Some(r) if b == 0 && r.lcn.is_none() && r.vcn + r.len == i as u64 => r.len += 1,
                _ => runs.push(Run { vcn: i as u64, lcn: (b != 0).then_some(b), len: 1 }),
            }
        }
        Ok(runs)
    }

    fn indirect(&mut self, block: u64, depth: u32, limit: usize, out: &mut Vec<u64>) -> io::Result<()> {
        let per = (self.bs / 4) as usize;
        if !self.plausible(block, 1) {
            let n = per.saturating_pow(depth).min(limit.saturating_sub(out.len()));
            out.extend(std::iter::repeat_n(0, n));
            return Ok(());
        }
        let data = self.read_block(block)?;
        for i in 0..per {
            if out.len() >= limit {
                break;
            }
            let p = le32(&data, i * 4) as u64;
            if depth == 1 {
                out.push(p);
            } else if p == 0 {
                let n = per.saturating_pow(depth - 1).min(limit - out.len());
                out.extend(std::iter::repeat_n(0, n));
            } else {
                self.indirect(p, depth - 1, limit, out)?;
            }
        }
        Ok(())
    }

    fn read_runs(&mut self, runs: &[Run], size: u64) -> io::Result<Vec<u8>> {
        let mut out = vec![0u8; size as usize];
        for r in runs {
            let Some(l) = r.lcn else { continue };
            let (from, len) = (r.vcn * self.bs, r.len * self.bs);
            if from >= size {
                continue;
            }
            let n = len.min(size - from) as usize;
            self.src.read_at(l * self.bs, &mut out[from as usize..from as usize + n])?;
        }
        Ok(out)
    }

    /// The entries of a folder, and the names still lying in the slack of its blocks.
    fn dirents(&mut self, dir: &Inode, stale: bool) -> Vec<Dirent> {
        let mut out = Vec::new();
        let Ok(runs) = self.runs(dir, stale) else { return out };
        let blocks: u64 = runs.iter().map(|r| r.vcn + r.len).max().unwrap_or(0);
        let size = if dir.size > 0 { dir.size.min(blocks * self.bs) } else { blocks * self.bs };
        if size > 1 << 28 {
            return out;
        }
        let Ok(data) = self.read_runs(&runs, size) else { return out };
        for blk in data.chunks(self.bs as usize) {
            let mut at = 0usize;
            while at + 8 <= blk.len() {
                let (ino, rec, nl) = (le32(blk, at) as u64, le16(blk, at + 4) as usize, blk[at + 6] as usize);
                if rec < 8 || rec % 4 != 0 || at + rec > blk.len() {
                    break;
                }
                let real = (8 + nl).div_ceil(4) * 4;
                if ino != 0 && nl > 0 && at + 8 + nl <= blk.len() && real <= rec {
                    out.push(Dirent { ino, name: String::from_utf8_lossy(&blk[at + 8..at + 8 + nl]).into_owned(), stale: false });
                }
                // what the entry's record covers beyond its own length may hold entries that were merged into it
                let mut s = at + real;
                while s + 8 <= at + rec {
                    let (i2, r2, n2) = (le32(blk, s) as u64, le16(blk, s + 4) as usize, blk[s + 6] as usize);
                    let real2 = (8 + n2).div_ceil(4) * 4;
                    if i2 != 0 && n2 > 0 && r2 >= real2 && r2 % 4 == 0 && s + r2 <= at + rec && s + 8 + n2 <= blk.len() {
                        out.push(Dirent { ino: i2, name: String::from_utf8_lossy(&blk[s + 8..s + 8 + n2]).into_owned(), stale: true });
                        s += real2;
                    } else {
                        break;
                    }
                }
                at += rec;
            }
        }
        out.retain(|d| d.name != "." && d.name != "..");
        out
    }

    /// Copies of inode table blocks that the journal holds: `(inode table block, journal sequence, the block's bytes)`.
    fn journal_inode_blocks(&mut self) -> Vec<(u64, u32, Vec<u8>)> {
        let mut found = Vec::new();
        if self.journal_inum == 0 {
            return found;
        }
        let Ok(jino) = self.inode(self.journal_inum) else { return found };
        let Ok(runs) = self.runs(&jino, false) else { return found };
        let total = runs.iter().map(|r| r.vcn + r.len).max().unwrap_or(0);
        let physical = |this: &Self, j: u64| runs.iter().find(|r| j >= r.vcn && j < r.vcn + r.len).and_then(|r| r.lcn.map(|l| l + (j - r.vcn))).filter(|&b| b < this.blocks);
        let Some(b0) = physical(self, 0) else { return found };
        let Ok(sb) = self.read_block(b0) else { return found };
        if be32(&sb, 0) != JBD2_MAGIC {
            return found;
        }
        let (features_incompat, first, maxlen) = (be32(&sb, 0x28), be32(&sb, 0x14) as u64, (be32(&sb, 0x10) as u64).min(total));
        let (wide, v3, csum) = (features_incompat & 2 != 0, features_incompat & 0x10 != 0, features_incompat & 0x18 != 0);
        let tag_size = if v3 { 16 } else { 8 + if wide { 4 } else { 0 } };
        let tables: Vec<(u64, u64)> = self.groups.iter().map(|g| (g.inode_table, g.inode_table + (self.inodes_per_group * self.inode_size).div_ceil(self.bs))).collect();
        let mut j = first;
        while j < maxlen {
            let Some(pb) = physical(self, j) else { j += 1; continue };
            let Ok(d) = self.read_block(pb) else { j += 1; continue };
            if be32(&d, 0) != JBD2_MAGIC || be32(&d, 4) != 1 {
                j += 1;
                continue;
            }
            let seq = be32(&d, 8);
            let end = d.len() - if csum { 4 } else { 0 };
            let (mut at, mut data_at) = (12usize, j + 1);
            loop {
                if at + tag_size > end {
                    break;
                }
                let (flags, blocknr) = if v3 { (be32(&d, at + 4) as u16, be32(&d, at) as u64 | (be32(&d, at + 8) as u64) << 32) } else { (u16::from_be_bytes([d[at + 6], d[at + 7]]), be32(&d, at) as u64 | if wide { (be32(&d, at + 8) as u64) << 32 } else { 0 }) };
                at += tag_size;
                if flags & 2 == 0 {
                    at += 16; // a different file system UUID follows
                }
                if tables.iter().any(|&(a, b)| blocknr >= a && blocknr < b) {
                    if let Some(pb) = physical(self, data_at) {
                        if let Ok(mut blk) = self.read_block(pb) {
                            if flags & 1 != 0 {
                                blk[..4].copy_from_slice(&JBD2_MAGIC.to_be_bytes()); // an escaped block had its first bytes cleared
                            }
                            found.push((blocknr, seq, blk));
                        }
                    }
                }
                data_at += 1;
                if flags & 8 != 0 {
                    break;
                }
            }
            j = data_at;
        }
        found
    }

    pub fn scan(&mut self) -> io::Result<Scan> {
        self.scan_inner(false)
    }

    /// [`Ext::scan`], and the journal read for older copies of the inodes of deleted files.
    pub fn scan_deep(&mut self, progress: &mut dyn FnMut(u64, u64) -> bool) -> io::Result<Scan> {
        if !progress(0, 1) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let scan = self.scan_inner(true)?;
        progress(1, 1);
        Ok(scan)
    }

    fn scan_inner(&mut self, journal: bool) -> io::Result<Scan> {
        let bitmap = self.block_bitmap()?;
        let mut inodes: HashMap<u64, (Inode, bool)> = HashMap::new();
        let table_blocks = (self.inodes_per_group * self.inode_size).div_ceil(self.bs);
        for g in 0..self.groups.len() {
            let ib = self.read_block(self.groups[g].inode_bitmap)?;
            let mut table = vec![0u8; (table_blocks * self.bs) as usize];
            self.src.read_at(self.groups[g].inode_table * self.bs, &mut table)?;
            for i in 0..self.inodes_per_group {
                let n = g as u64 * self.inodes_per_group + i + 1;
                let used = ib[(i / 8) as usize] >> (i % 8) & 1 != 0;
                let raw = &table[(i * self.inode_size) as usize..][..self.inode_size as usize];
                let ino = Inode::parse(raw);
                if ino.mode != 0 && (n >= 11 || n == 2) {
                    inodes.insert(n, (ino, used));
                }
            }
        }
        // older copies of inodes from the journal, newest first; only used for inodes the table shows as deleted
        let mut old: HashMap<u64, Inode> = HashMap::new();
        if journal {
            let mut copies = self.journal_inode_blocks();
            copies.sort_by_key(|c| std::cmp::Reverse(c.1));
            let ipb = self.bs / self.inode_size;
            for (tb, _, blk) in copies {
                let Some(g) = self.groups.iter().position(|g| tb >= g.inode_table && tb < g.inode_table + table_blocks) else { continue };
                for k in 0..ipb {
                    let n = g as u64 * self.inodes_per_group + (tb - self.groups[g].inode_table) * ipb + k + 1;
                    let ino = Inode::parse(&blk[(k * self.inode_size) as usize..][..self.inode_size as usize]);
                    if n >= 11 && ino.mode != 0 && ino.dtime == 0 && ino.links > 0 && (ino.is_file() || ino.is_dir()) {
                        old.entry(n).or_insert(ino);
                    }
                }
            }
        }
        let is_live = |n: u64, inodes: &HashMap<u64, (Inode, bool)>| inodes.get(&n).is_some_and(|(i, used)| *used && i.links > 0 && i.dtime == 0);

        // names
        let mut names: HashMap<u64, Vec<(u64, String, bool)>> = HashMap::new();
        let dirs: Vec<u64> = inodes.iter().filter(|(_, (i, _))| i.is_dir()).map(|(n, _)| *n).collect();
        for d in dirs {
            let (dir, _) = inodes[&d].clone();
            let deleted_dir = !is_live(d, &inodes);
            let src_inode = if deleted_dir { old.get(&d).cloned().unwrap_or(dir) } else { dir };
            for e in self.dirents(&src_inode, deleted_dir) {
                names.entry(e.ino).or_default().push((d, e.name, e.stale || deleted_dir));
            }
        }
        for (n, i) in &old {
            inodes.entry(*n).or_insert_with(|| (i.clone(), false));
        }
        let name_of = |n: u64, names: &HashMap<u64, Vec<(u64, String, bool)>>| names.get(&n).and_then(|v| v.iter().find(|e| !e.2).or(v.first())).cloned();
        let path_of = |n: u64, names: &HashMap<u64, Vec<(u64, String, bool)>>| -> String {
            let mut parts = Vec::new();
            let mut cur = n;
            for _ in 0..64 {
                if cur == 2 {
                    parts.reverse();
                    return parts.join("/");
                }
                match name_of(cur, names) {
                    Some((p, name, _)) => {
                        parts.push(name);
                        cur = p;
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

        let mut scan = Scan::default();
        let mut numbers: Vec<u64> = inodes.keys().copied().collect();
        numbers.sort_unstable();
        for n in numbers {
            let (ino, _) = inodes[&n].clone();
            if !(ino.is_file() || ino.is_dir()) || n == 2 {
                continue;
            }
            scan.records += 1;
            let live = is_live(n, &inodes) && !old.contains_key(&n) || (is_live(n, &inodes));
            let from_journal = !live && old.contains_key(&n);
            let path = match name_of(n, &names) {
                Some((_, name, _)) => {
                    let parent = names[&n].iter().find(|e| e.1 == name).map(|e| e.0).unwrap_or(2);
                    let up = if parent == 2 { String::new() } else { path_of(parent, &names) };
                    if up.is_empty() { name } else { format!("{up}/{name}") }
                }
                None if ino.is_file() => format!("$Lost/inode-{n}"),
                None => continue,
            };
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            if ino.is_dir() {
                scan.items.push(Found { id: n, path, name, size: 0, mtime: ino.mtime, is_dir: true, deleted: !live, rating: Rating::Intact, note: String::new(), data: Data::None });
                continue;
            }
            let (data, mut size, mut rating, mut note) = {
                let use_ino = if from_journal { old[&n].clone() } else { ino.clone() };
                match self.runs(&use_ino, !live && !from_journal) {
                    Ok(runs) if live || from_journal => (Data::Runs(runs), use_ino.size, Rating::Intact, String::new()),
                    Ok(runs) if !runs.is_empty() => (Data::Runs(runs), use_ino.size, Rating::Likely, "the file system emptied the file's extent list when it was deleted; this is what was left of it".to_string()),
                    Ok(_) => (Data::None, 0, Rating::Unknown, "the deleted inode kept no trace of where the data was".into()),
                    Err(why) => (Data::Unsupported(why), use_ino.size, Rating::Unknown, why.to_string()),
                }
            };
            if let Data::Runs(runs) = &data {
                let covered = runs.iter().map(|r| (r.vcn + r.len) * self.bs).max().unwrap_or(0);
                if size == 0 && !live {
                    size = covered;
                    note = if from_journal { note } else { format!("{note}; the size was set to zero too, so the whole of the last block counts") };
                }
                size = size.min(covered);
                if !live {
                    let (mut total, mut taken) = (0u64, 0u64);
                    for r in runs {
                        if let Some(l) = r.lcn {
                            total += r.len;
                            taken += (l..l + r.len).filter(|&b| self.in_use(&bitmap, b)).count() as u64;
                        }
                    }
                    if taken == total && total > 0 {
                        rating = Rating::Overwritten;
                        note = format!("all {total} blocks are in use now");
                    } else if taken > 0 {
                        rating = Rating::Partly;
                        note = format!("{taken} of {total} blocks are in use now");
                    } else if from_journal {
                        rating = Rating::Likely;
                        note = "the inode comes from an older copy in the journal, from before the file was deleted".into();
                    }
                }
            }
            scan.items.push(Found { id: n, path, name, size, mtime: ino.mtime, is_dir: false, deleted: !live, rating, note, data });
        }
        let _ = HashSet::<u64>::new();
        Ok(scan)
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
                let bs = self.bs;
                report = copy_runs(&mut self.src, runs, f.size, bs, &|b| b * bs, &mut out)?;
            }
        }
        out.flush()?;
        Ok(report)
    }
}
