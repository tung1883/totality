//! exFAT, read and write, written from Microsoft's published specification.
use crate::{split, Fs, FsEntry, Result, Stream};
use std::io::{Read, Seek, SeekFrom, Write};

fn err<T>(m: &str) -> Result<T> {
    Err(std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string()))
}
fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64le(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

const EOC: u32 = 0xFFFF_FFFF;
const ATTR_DIR: u16 = 0x10;
/// Largest a folder may be, from the specification.
const MAX_FOLDER: u64 = 256 << 20;

/// Days since 1970-01-01 <-> civil date (shared with the FAT driver's algorithm).
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}
fn civil(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}
fn from_dos(t: u32) -> i64 {
    let off = crate::local_offset();
    let (y, mo, d) = (1980 + (t >> 25) as i64, ((t >> 21) & 15).clamp(1, 12) as i64, ((t >> 16) & 31).max(1) as i64);
    days(y, mo, d) * 86400 + ((t >> 11) & 31) as i64 * 3600 + ((t >> 5) & 63) as i64 * 60 + ((t & 31) * 2) as i64 - off
}
fn to_dos(s: i64) -> u32 {
    let s = s + crate::local_offset();
    let (y, m, d) = civil(s.div_euclid(86400));
    let r = s.rem_euclid(86400);
    let y = y.clamp(1980, 2107) - 1980;
    ((y as u32) << 25) | ((m as u32) << 21) | ((d as u32) << 16) | ((r / 3600) as u32) << 11 | ((r / 60 % 60) as u32) << 5 | ((r % 60) / 2) as u32
}
fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn rot_add(sum: u32, b: u8) -> u32 {
    sum.rotate_right(1).wrapping_add(b as u32)
}

/// One file or folder: its directory entries (byte offsets in the volume) and what they say.
#[derive(Clone, Debug)]
struct Set {
    entries: Vec<u64>,
    attr: u16,
    first: u32,
    len: u64,
    valid: u64,
    nofat: bool,
    name: String,
    mtime: i64,
}

#[derive(Clone, Copy, Debug)]
struct Dir {
    first: u32,
    len: u64,
    nofat: bool,
}

pub struct ExFat {
    s: Box<dyn Stream>,
    writable: bool,
    cs: u64, // bytes per cluster
    #[allow(dead_code)]
    sector: u64,
    fat_off: u64,
    heap_off: u64,
    clusters: u32,
    root: Dir,
    bitmap: Vec<u32>, // clusters holding the allocation bitmap
    upcase: Vec<u16>,
    serial: u32,
    label: String,
    free: u64, // free clusters
    chain_cache: Option<(u32, Vec<u32>)>,
    next_hint: u32,
}

impl ExFat {
    pub fn open(mut s: Box<dyn Stream>, writable: bool) -> Result<ExFat> {
        let mut b = [0u8; 512];
        s.seek(SeekFrom::Start(0))?;
        s.read_exact(&mut b)?;
        if &b[3..11] != b"EXFAT   " {
            return err("not an exFAT volume");
        }
        // the sizes are powers of two given as exponents: 512 to 4096 bytes a sector, at most 32 MiB a cluster
        let (sector_shift, cluster_shift) = (u32::from(b[108]), u32::from(b[109]));
        if !(9..=12).contains(&sector_shift) || sector_shift + cluster_shift > 25 {
            return err("exFAT: implausible sector or cluster size");
        }
        let (bps, spc) = (1u64 << sector_shift, 1u64 << cluster_shift);
        let size = s.seek(SeekFrom::End(0))?;
        let (clusters, fat_at, heap_at) = (u32le(&b, 92) as u64, u32le(&b, 80) as u64 * bps, u32le(&b, 88) as u64 * bps);
        let fits = |start: u64, len: u64| start.checked_add(len).is_some_and(|end| end <= size);
        if clusters == 0 || clusters > 0xFFFF_FFF5 || !fits(fat_at, (clusters + 2) * 4) || !fits(heap_at, clusters * bps * spc) {
            return err("exFAT: the volume describes more than there is");
        }
        if !(2..clusters + 2).contains(&(u32le(&b, 96) as u64)) {
            return err("exFAT: the root folder lies outside the volume");
        }
        let mut f = ExFat {
            s,
            writable,
            cs: bps * spc,
            sector: bps,
            fat_off: u32le(&b, 80) as u64 * bps,
            heap_off: u32le(&b, 88) as u64 * bps,
            clusters: u32le(&b, 92),
            root: Dir { first: u32le(&b, 96), len: 0, nofat: false },
            bitmap: Vec::new(),
            upcase: Vec::new(),
            serial: u32le(&b, 100),
            label: String::new(),
            free: 0,
            chain_cache: None,
            next_hint: 2,
        };
        let chain = f.chain(f.root.first)?;
        f.root.len = chain.len() as u64 * f.cs;
        // the root directory names the bitmap, the up-case table and the label
        let (mut bm, mut up) = (None, None);
        for pos in f.entry_positions(f.root)? {
            let e = f.read_entry(pos)?;
            match e[0] {
                0x81 => bm = Some((u32le(&e, 20), u64le(&e, 24))),
                0x82 => up = Some((u32le(&e, 20), u64le(&e, 24))),
                0x83 => f.label = String::from_utf16_lossy(&(0..e[1].min(11) as usize).map(|i| u16le(&e, 2 + i * 2)).collect::<Vec<_>>()),
                _ => {}
            }
        }
        let Some((bc, blen)) = bm else { return err("exFAT: no allocation bitmap") };
        let needed = u64::from(f.clusters).div_ceil(8);
        if blen < needed || blen > needed + f.cs {
            return err("exFAT: the allocation bitmap has the wrong size");
        }
        f.bitmap = f.chain_n(bc, blen.div_ceil(f.cs) as usize)?;
        if let Some((uc, ulen)) = up {
            // 65536 characters of two bytes each at most
            if ulen > 128 * 1024 {
                return err("exFAT: the up-case table is too large");
            }
            let mut raw = vec![0u8; ulen as usize];
            let ucl = f.chain_n(uc, ulen.div_ceil(f.cs) as usize)?;
            f.read_clusters(&ucl, 0, &mut raw)?;
            f.upcase = (0..raw.len() / 2).map(|i| u16le(&raw, i * 2)).collect();
        }
        f.upcase = decode_upcase(&f.upcase);
        // count free clusters once
        let mut free = 0u64;
        let mut byte = vec![0u8; (f.clusters as usize).div_ceil(8)];
        f.read_clusters(&f.bitmap.clone(), 0, &mut byte)?;
        for c in 0..f.clusters as usize {
            if byte[c / 8] & (1 << (c % 8)) == 0 {
                free += 1;
            }
        }
        f.free = free;
        Ok(f)
    }

    fn deny(&self) -> Result<()> {
        if self.writable {
            Ok(())
        } else {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "opened read-only"))
        }
    }

    fn up(&self, c: u16) -> u16 {
        self.upcase.get(c as usize).copied().unwrap_or(c)
    }

    fn name_hash(&self, name: &str) -> u16 {
        let mut h = 0u16;
        for c in name.encode_utf16() {
            for b in self.up(c).to_le_bytes() {
                h = h.rotate_right(1).wrapping_add(b as u16);
            }
        }
        h
    }

    fn same(&self, a: &str, b: &str) -> bool {
        let (x, y): (Vec<u16>, Vec<u16>) = (a.encode_utf16().map(|c| self.up(c)).collect(), b.encode_utf16().map(|c| self.up(c)).collect());
        x == y
    }

    // -- raw access --------------------------------------------------------------------------------
    fn rd(&mut self, off: u64, buf: &mut [u8]) -> Result<()> {
        self.s.seek(SeekFrom::Start(off))?;
        self.s.read_exact(buf)
    }
    fn wr(&mut self, off: u64, buf: &[u8]) -> Result<()> {
        self.s.seek(SeekFrom::Start(off))?;
        self.s.write_all(buf)
    }
    fn coff(&self, c: u32) -> u64 {
        self.heap_off + (c as u64 - 2) * self.cs
    }
    fn fat_get(&mut self, c: u32) -> Result<u32> {
        let mut b = [0u8; 4];
        self.rd(self.fat_off + c as u64 * 4, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn fat_set(&mut self, c: u32, v: u32) -> Result<()> {
        self.wr(self.fat_off + c as u64 * 4, &v.to_le_bytes())
    }

    /// True for a cluster number the volume has.
    fn inside(&self, c: u32) -> bool {
        c >= 2 && u64::from(c) < u64::from(self.clusters) + 2
    }

    /// The `n` clusters from `first`, for data kept in one piece.
    fn contiguous(&self, first: u32, n: u64) -> Result<Vec<u32>> {
        let end = u64::from(first).checked_add(n);
        if first < 2 || end.is_none_or(|end| end > u64::from(self.clusters) + 2) {
            return err("exFAT: data lies outside the volume");
        }
        Ok((0..n as u32).map(|i| first + i).collect())
    }

    /// The whole FAT chain starting at `first`.
    fn chain(&mut self, first: u32) -> Result<Vec<u32>> {
        if let Some((f, v)) = &self.chain_cache {
            if *f == first {
                return Ok(v.clone());
            }
        }
        let mut v = Vec::new();
        let mut c = first;
        while self.inside(c) {
            v.push(c);
            if v.len() > self.clusters as usize {
                return err("exFAT: loop in a cluster chain");
            }
            c = self.fat_get(c)?;
        }
        self.chain_cache = Some((first, v.clone()));
        Ok(v)
    }

    /// `n` clusters from `first`, as a contiguous run when the entry says so (no FAT lookups).
    fn chain_n(&mut self, first: u32, n: usize) -> Result<Vec<u32>> {
        let v = self.chain(first)?;
        if v.len() >= n {
            Ok(v[..n].to_vec())
        } else {
            self.contiguous(first, n as u64) // a contiguous file (bitmap / up-case / NoFatChain)
        }
    }

    fn clusters_of(&mut self, first: u32, len: u64, nofat: bool) -> Result<Vec<u32>> {
        if first < 2 || len == 0 {
            return Ok(Vec::new());
        }
        let wanted = len.div_ceil(self.cs);
        if wanted > u64::from(self.clusters) {
            return err("exFAT: a file is larger than the volume");
        }
        let n = wanted as usize;
        if nofat {
            self.contiguous(first, wanted)
        } else {
            let mut v = self.chain(first)?;
            v.truncate(n.max(v.len().min(n)));
            Ok(v)
        }
    }

    fn read_clusters(&mut self, cl: &[u32], off: u64, buf: &mut [u8]) -> Result<()> {
        let mut done = 0usize;
        while done < buf.len() {
            let pos = off + done as u64;
            let (ci, within) = ((pos / self.cs) as usize, pos % self.cs);
            let Some(&c) = cl.get(ci).filter(|&&c| self.inside(c)) else { return err("exFAT: read past the end of a chain") };
            // merge consecutive clusters into one read
            let mut run = 1usize;
            while cl.get(ci + run).is_some_and(|&n| n == cl[ci + run - 1] + 1) && (run as u64 * self.cs) < (buf.len() - done) as u64 + within {
                run += 1;
            }
            let n = ((run as u64 * self.cs - within) as usize).min(buf.len() - done);
            let o = self.coff(c) + within;
            self.rd(o, &mut buf[done..done + n])?;
            done += n;
        }
        Ok(())
    }

    // -- directories -------------------------------------------------------------------------------
    fn dir_clusters(&mut self, d: Dir) -> Result<Vec<u32>> {
        let cl = if d.nofat { self.contiguous(d.first, d.len.div_ceil(self.cs))? } else { self.chain(d.first)? };
        if cl.len() as u64 > MAX_FOLDER / self.cs {
            return err("exFAT: a folder is larger than exFAT allows");
        }
        Ok(cl)
    }

    /// Byte offsets of every 32-byte entry slot of a directory.
    fn entry_positions(&mut self, d: Dir) -> Result<Vec<u64>> {
        let cl = self.dir_clusters(d)?;
        let per = self.cs / 32;
        Ok(cl.iter().flat_map(|&c| (0..per).map(move |i| (c, i))).map(|(c, i)| self.coff(c) + i * 32).collect())
    }

    fn read_entry(&mut self, pos: u64) -> Result<[u8; 32]> {
        let mut e = [0u8; 32];
        self.rd(pos, &mut e)?;
        Ok(e)
    }

    fn sets(&mut self, d: Dir) -> Result<Vec<Set>> {
        let pos = self.entry_positions(d)?;
        // read the directory in big gulps
        let cl = self.dir_clusters(d)?;
        let mut raw = vec![0u8; cl.len() * self.cs as usize];
        self.read_clusters(&cl, 0, &mut raw)?;
        let mut out = Vec::new();
        let mut i = 0;
        while i < pos.len() {
            let e = &raw[i * 32..i * 32 + 32];
            match e[0] {
                0x00 => break,
                0x85 => {
                    let n = e[1] as usize;
                    if i + n >= pos.len() {
                        break;
                    }
                    // a file entry is followed by its stream entry and at least one name entry
                    if n < 2 {
                        i += 1;
                        continue;
                    }
                    let attr = u16le(e, 4);
                    let mtime = from_dos(u32le(e, 12));
                    let (mut first, mut len, mut valid, mut nofat, mut name) = (0, 0, 0, false, Vec::<u16>::new());
                    let mut nlen = 0usize;
                    for k in 1..=n {
                        let s = &raw[(i + k) * 32..(i + k) * 32 + 32];
                        match s[0] {
                            0xC0 => {
                                nofat = s[1] & 2 != 0;
                                nlen = s[3] as usize;
                                valid = u64le(s, 8);
                                first = u32le(s, 20);
                                len = u64le(s, 24);
                            }
                            0xC1 => name.extend((0..15).map(|j| u16le(s, 2 + j * 2))),
                            _ => {}
                        }
                    }
                    name.truncate(nlen);
                    out.push(Set { entries: pos[i..=i + n].to_vec(), attr, first, len, valid, nofat, name: String::from_utf16_lossy(&name), mtime });
                    i += n + 1;
                }
                _ => i += 1,
            }
        }
        Ok(out)
    }

    fn dir_of(&self, s: &Set) -> Dir {
        Dir { first: s.first, len: s.len, nofat: s.nofat }
    }

    fn find(&mut self, path: &str) -> Result<Option<(Dir, Option<Set>)>> {
        // returns (the directory that holds the item, the item); the item is None for the root itself
        let mut dir = self.root;
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return Ok(Some((dir, None)));
        }
        for (i, p) in parts.iter().enumerate() {
            let sets = self.sets(dir)?;
            let Some(s) = sets.into_iter().find(|s| self.same(&s.name, p)) else { return Ok(None) };
            if i + 1 == parts.len() {
                return Ok(Some((dir, Some(s))));
            }
            if s.attr & ATTR_DIR == 0 {
                return Ok(None);
            }
            dir = self.dir_of(&s);
        }
        Ok(None)
    }

    fn entry_of(&self, s: &Set) -> FsEntry {
        FsEntry { name: s.name.clone(), is_dir: s.attr & ATTR_DIR != 0, size: if s.attr & ATTR_DIR != 0 { 0 } else { s.len }, mtime: s.mtime }
    }

    // -- allocation --------------------------------------------------------------------------------
    /// The byte of the allocation bitmap that holds cluster `c`, and the bit in it.
    fn bit_place(&self, c: u32) -> Result<(u64, u8)> {
        if !self.inside(c) {
            return err("exFAT: no such cluster");
        }
        let i = u64::from(c - 2);
        let Some(&holder) = self.bitmap.get((i / 8 / self.cs) as usize) else { return err("exFAT: the allocation bitmap is too short") };
        Ok((self.coff(holder) + i / 8 % self.cs, 1 << (i % 8)))
    }
    fn bit(&mut self, c: u32) -> Result<bool> {
        let (o, mask) = self.bit_place(c)?;
        let mut b = [0u8; 1];
        self.rd(o, &mut b)?;
        Ok(b[0] & mask != 0)
    }
    fn set_bit(&mut self, c: u32, v: bool) -> Result<()> {
        let (o, mask) = self.bit_place(c)?;
        let mut b = [0u8; 1];
        self.rd(o, &mut b)?;
        if v {
            b[0] |= mask
        } else {
            b[0] &= !mask
        }
        self.wr(o, &b)
    }

    /// One free cluster, preferring `near` (so files stay in one piece).
    fn alloc(&mut self, near: Option<u32>) -> Result<u32> {
        if self.free == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "the volume is full"));
        }
        let start = near.map_or(self.next_hint, |n| n.saturating_add(1)).max(2);
        let total = self.clusters;
        for k in 0..total {
            let c = 2 + ((u64::from(start - 2) + u64::from(k)) % u64::from(total)) as u32;
            if !self.bit(c)? {
                self.set_bit(c, true)?;
                self.free = self.free.saturating_sub(1);
                self.next_hint = c.saturating_add(1);
                return Ok(c);
            }
        }
        Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "the volume is full"))
    }

    fn free_chain(&mut self, cl: &[u32]) -> Result<()> {
        for &c in cl {
            self.set_bit(c, false)?;
            self.free += 1;
        }
        self.chain_cache = None;
        Ok(())
    }

    /// Writes the data of a new (or growing) object into freshly allocated clusters; returns (first, clusters, contiguous).
    fn store(&mut self, src: &mut dyn Read) -> Result<(u32, Vec<u32>, u64)> {
        let mut cl: Vec<u32> = Vec::new();
        let mut buf = vec![0u8; self.cs as usize * 8];
        let mut total = 0u64;
        loop {
            let mut n = 0;
            while n < buf.len() {
                match src.read(&mut buf[n..])? {
                    0 => break,
                    k => n += k,
                }
            }
            if n == 0 {
                break;
            }
            let need = n.div_ceil(self.cs as usize);
            let mut fresh = Vec::with_capacity(need);
            for _ in 0..need {
                let c = self.alloc(cl.last().or(fresh.last()).copied())?;
                fresh.push(c);
            }
            // pad the last cluster with zeros
            let padded = need * self.cs as usize;
            buf[n..padded].fill(0);
            let mut o = 0;
            while o < need {
                let mut run = 1;
                while o + run < need && fresh[o + run] == fresh[o + run - 1] + 1 {
                    run += 1;
                }
                let at = self.coff(fresh[o]);
                self.wr(at, &buf[o * self.cs as usize..(o + run) * self.cs as usize])?;
                o += run;
            }
            cl.extend(fresh);
            total += n as u64;
            if n < buf.len() {
                break;
            }
        }
        Ok((cl.first().copied().unwrap_or(0), cl, total))
    }

    fn link(&mut self, cl: &[u32]) -> Result<()> {
        for w in cl.windows(2) {
            self.fat_set(w[0], w[1])?;
        }
        if let Some(&l) = cl.last() {
            self.fat_set(l, EOC)?;
        }
        Ok(())
    }

    // -- directory entry sets ----------------------------------------------------------------------
    fn build(&self, name: &str, attr: u16, first: u32, len: u64, valid: u64, nofat: bool, mtime: i64) -> Vec<[u8; 32]> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let nsec = 1 + units.len().div_ceil(15);
        let mut v = vec![[0u8; 32]; 1 + nsec];
        let t = to_dos(mtime);
        v[0][0] = 0x85;
        v[0][1] = nsec as u8;
        v[0][4..6].copy_from_slice(&attr.to_le_bytes());
        for o in [8, 12, 16] {
            v[0][o..o + 4].copy_from_slice(&t.to_le_bytes());
        }
        v[1][0] = 0xC0;
        v[1][1] = 1 | if nofat { 2 } else { 0 };
        v[1][3] = units.len() as u8;
        v[1][4..6].copy_from_slice(&self.name_hash(name).to_le_bytes());
        v[1][8..16].copy_from_slice(&valid.to_le_bytes());
        v[1][20..24].copy_from_slice(&first.to_le_bytes());
        v[1][24..32].copy_from_slice(&len.to_le_bytes());
        for (k, ch) in units.chunks(15).enumerate() {
            let e = &mut v[2 + k];
            e[0] = 0xC1;
            for (j, u) in ch.iter().enumerate() {
                e[2 + j * 2..4 + j * 2].copy_from_slice(&u.to_le_bytes());
            }
        }
        let mut sum = 0u16;
        for (i, e) in v.iter().enumerate() {
            for (j, &b) in e.iter().enumerate() {
                if i == 0 && (j == 2 || j == 3) {
                    continue;
                }
                sum = sum.rotate_right(1).wrapping_add(b as u16);
            }
        }
        v[0][2..4].copy_from_slice(&sum.to_le_bytes());
        v
    }

    /// Writes an entry set into the first run of free slots of `d` (deleted entries, or the unused tail), growing the
    /// directory when there is none.
    fn insert(&mut self, d: Dir, set: &[[u8; 32]], owner: Option<&Set>) -> Result<()> {
        let pos = self.entry_positions(d)?;
        let cl = self.dir_clusters(d)?;
        let mut raw = vec![0u8; cl.len() * self.cs as usize];
        self.read_clusters(&cl, 0, &mut raw)?;
        let mut run = 0usize;
        for i in 0..pos.len() {
            if raw[i * 32] & 0x80 == 0 {
                run += 1;
                if run == set.len() {
                    return self.put(&pos[i + 1 - run..=i], set);
                }
            } else {
                run = 0;
            }
        }
        if owner.is_none() && d.first != self.root.first {
            return err("exFAT: cannot grow this directory");
        }
        // free slots at the end of the directory stay part of the new set: an unused (0x00) slot ends a listing
        self.grow_dir(d, owner.cloned(), set, run)
    }

    fn put(&mut self, at: &[u64], set: &[[u8; 32]]) -> Result<()> {
        // secondaries first, the primary last: a half-written set must not look in use
        for i in (0..set.len()).rev() {
            self.wr(at[i], &set[i])?;
        }
        Ok(())
    }

    fn grow_dir(&mut self, d: Dir, owner: Option<Set>, set: &[[u8; 32]], tail: usize) -> Result<()> {
        let mut cl = self.dir_clusters(d)?;
        let new = self.alloc(cl.last().copied())?;
        let zero = vec![0u8; self.cs as usize];
        let at = self.coff(new);
        self.wr(at, &zero)?;
        if d.nofat {
            self.link(&cl)?; // becomes a FAT chain
        }
        if let Some(&l) = cl.last() {
            self.fat_set(l, new)?;
        }
        self.fat_set(new, EOC)?;
        cl.push(new);
        self.chain_cache = None;
        // update the owner's stream extension (length, and drop NoFatChain)
        if let Some(o) = owner {
            let mut e = self.read_entry(o.entries[1])?;
            e[1] &= !2;
            e[8..16].copy_from_slice(&(cl.len() as u64 * self.cs).to_le_bytes());
            e[24..32].copy_from_slice(&(cl.len() as u64 * self.cs).to_le_bytes());
            self.wr(o.entries[1], &e)?;
            self.refresh_checksum(&o)?;
        } else {
            self.root.len = cl.len() as u64 * self.cs;
        }
        let pos = self.entry_positions(Dir { first: d.first, len: cl.len() as u64 * self.cs, nofat: false })?;
        let Some(start) = pos.len().checked_sub((self.cs / 32) as usize + tail) else { return err("exFAT: the folder did not grow as expected") };
        if start + set.len() > pos.len() {
            return err("exFAT: the entry set does not fit in one new cluster");
        }
        self.put(&pos[start..start + set.len()], set)
    }

    fn refresh_checksum(&mut self, s: &Set) -> Result<()> {
        let mut all = Vec::new();
        for &p in &s.entries {
            all.push(self.read_entry(p)?);
        }
        let mut sum = 0u16;
        for (i, e) in all.iter().enumerate() {
            for (j, &b) in e.iter().enumerate() {
                if i == 0 && (j == 2 || j == 3) {
                    continue;
                }
                sum = sum.rotate_right(1).wrapping_add(b as u16);
            }
        }
        let mut p = all[0];
        p[2..4].copy_from_slice(&sum.to_le_bytes());
        self.wr(s.entries[0], &p)
    }

    fn drop_set(&mut self, s: &Set) -> Result<()> {
        for &p in s.entries.iter() {
            let mut e = self.read_entry(p)?;
            e[0] &= 0x7F;
            self.wr(p, &e)?;
        }
        Ok(())
    }

    fn parent(&mut self, path: &str) -> Result<(Dir, Option<Set>, String)> {
        let (dir, name) = split(path);
        match self.find(dir)? {
            Some((_, None)) => Ok((self.root, None, name.to_string())),
            Some((_, Some(s))) if s.attr & ATTR_DIR != 0 => Ok((self.dir_of(&s), Some(s), name.to_string())),
            _ => err("the folder does not exist"),
        }
    }
}

fn decode_upcase(t: &[u16]) -> Vec<u16> {
    // 0xFFFF followed by N means "the next N characters map to themselves"
    let mut out: Vec<u16> = Vec::new();
    let mut i = 0;
    while i < t.len() {
        if t[i] == 0xFFFF && i + 1 < t.len() {
            let n = t[i + 1] as usize;
            let base = out.len();
            out.extend((0..n).map(|k| (base + k) as u16));
            i += 2;
            if out.len() > 0x1_0000 {
                break;
            }
        } else {
            out.push(t[i]);
            i += 1;
        }
    }
    out
}

impl Fs for ExFat {
    fn kind(&self) -> &'static str {
        "exFAT"
    }
    fn label(&mut self) -> String {
        self.label.clone()
    }
    fn serial(&self) -> String {
        format!("{:08x}", self.serial)
    }

    fn list(&mut self, path: &str) -> Result<Vec<FsEntry>> {
        let Some((_, item)) = self.find(path)? else { return err("folder not found") };
        let dir = match item {
            None => self.root,
            Some(s) if s.attr & ATTR_DIR != 0 => self.dir_of(&s),
            Some(_) => return err("not a folder"),
        };
        let sets = self.sets(dir)?;
        Ok(sets.iter().map(|s| self.entry_of(s)).collect())
    }

    fn stat(&mut self, path: &str) -> Result<Option<FsEntry>> {
        Ok(match self.find(path)? {
            Some((_, None)) => Some(FsEntry { name: String::new(), is_dir: true, size: 0, mtime: 0 }),
            Some((_, Some(s))) => Some(self.entry_of(&s)),
            None => None,
        })
    }

    fn read(&mut self, path: &str, off: u64, buf: &mut [u8]) -> Result<usize> {
        let Some((_, Some(s))) = self.find(path)? else { return err("file not found") };
        if s.attr & ATTR_DIR != 0 {
            return err("is a folder");
        }
        let size = s.len;
        if off >= size {
            return Ok(0);
        }
        let n = buf.len().min((size - off) as usize);
        let cl = self.clusters_of(s.first, s.len, s.nofat)?;
        // read only the clusters covering the range
        let first = (off / self.cs) as usize;
        let last = ((off + n as u64 - 1) / self.cs) as usize;
        let slice = cl.get(first..=last.min(cl.len().saturating_sub(1))).map(<[u32]>::to_vec).unwrap_or_default();
        self.read_clusters(&slice, off - first as u64 * self.cs, &mut buf[..n])?;
        Ok(n)
    }

    fn write_file(&mut self, path: &str, src: &mut dyn Read, mtime: i64) -> Result<u64> {
        self.deny()?;
        let (dir, owner, name) = self.parent(path)?;
        if name.encode_utf16().count() > 255 || name.is_empty() {
            return err("invalid file name");
        }
        // an existing file of that name is replaced
        if let Some(old) = self.sets(dir)?.into_iter().find(|s| self.same(&s.name, &name)) {
            if old.attr & ATTR_DIR != 0 {
                return err("a folder has that name");
            }
            let cl = self.clusters_of(old.first, old.len, old.nofat)?;
            self.drop_set(&old)?;
            self.free_chain(&cl)?;
        }
        let (first, cl, total) = self.store(src)?;
        let contiguous = cl.windows(2).all(|w| w[1] == w[0] + 1);
        if !contiguous {
            self.link(&cl)?;
        }
        let when = if mtime > 0 { mtime } else { now() };
        let set = if total == 0 { self.build(&name, 0x20, 0, 0, 0, false, when) } else { self.build(&name, 0x20, first, total, total, contiguous, when) };
        self.insert(dir, &set, owner.as_ref())?;
        Ok(total)
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        self.deny()?;
        let (dir, owner, name) = self.parent(path)?;
        if name.encode_utf16().count() > 255 || name.is_empty() {
            return err("invalid file name");
        }
        if self.sets(dir)?.iter().any(|s| self.same(&s.name, &name)) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "already exists"));
        }
        let c = self.alloc(None)?;
        let zero = vec![0u8; self.cs as usize];
        let at = self.coff(c);
        self.wr(at, &zero)?;
        self.fat_set(c, EOC)?;
        let set = self.build(&name, ATTR_DIR, c, self.cs, self.cs, false, now());
        self.insert(dir, &set, owner.as_ref())
    }

    fn remove(&mut self, path: &str) -> Result<()> {
        self.deny()?;
        let Some((_, Some(s))) = self.find(path)? else { return err("not found") };
        if s.attr & ATTR_DIR != 0 && !self.sets(self.dir_of(&s))?.is_empty() {
            return Err(std::io::Error::new(std::io::ErrorKind::DirectoryNotEmpty, "folder is not empty"));
        }
        let cl = self.clusters_of(s.first, s.len, s.nofat)?;
        self.drop_set(&s)?;
        self.free_chain(&cl)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.deny()?;
        let Some((_, Some(s))) = self.find(from)? else { return err("not found") };
        let (ndir, owner, name) = self.parent(to)?;
        if name.encode_utf16().count() > 255 || name.is_empty() {
            return err("invalid file name");
        }
        if self.sets(ndir)?.iter().any(|x| self.same(&x.name, &name)) {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "the target exists"));
        }
        let set = self.build(&name, s.attr, s.first, s.len, s.valid, s.nofat, s.mtime);
        self.insert(ndir, &set, owner.as_ref())?;
        // remove the old entries by position (the insert may have shifted nothing: it only used free slots)
        self.drop_set(&s)
    }

    fn free_total(&mut self) -> Result<(u64, u64)> {
        Ok((self.free * self.cs, self.clusters as u64 * self.cs))
    }

    fn flush(&mut self) -> Result<()> {
        self.s.flush()
    }
}

/// Puts a new exFAT filesystem on a stream of `size` bytes.
pub fn format(s: &mut dyn Stream, size: u64, label: &str) -> Result<()> {
    let sector = 512u64;
    let total_sectors = size / sector;
    if total_sectors < 4096 {
        return err("too small for exFAT");
    }
    let cs: u64 = if size < 256 << 20 { 4096 } else if size < 32 << 30 { 32 * 1024 } else { 128 * 1024 };
    let spc = cs / sector;
    let fat_off = 128u64; // sectors; leaves room for the boot regions, aligned
    let est = (total_sectors - fat_off) / spc;
    let fat_len = ((est + 2) * 4).div_ceil(sector);
    let heap_off = (fat_off + fat_len).div_ceil(spc) * spc;
    let clusters = ((total_sectors - heap_off) / spc) as u32;
    let bitmap_bytes = (clusters as u64).div_ceil(8);
    let bitmap_cl = bitmap_bytes.div_ceil(cs) as u32;
    let up = upcase_table();
    let up_bytes: Vec<u8> = up.iter().flat_map(|u| u.to_le_bytes()).collect();
    let up_cl = (up_bytes.len() as u64).div_ceil(cs) as u32;
    let (bm_first, up_first, root_first) = (2u32, 2 + bitmap_cl, 2 + bitmap_cl + up_cl);
    let serial = (now() as u32) ^ 0x5AA5_1234;

    let mut boot = [0u8; 512];
    boot[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
    boot[3..11].copy_from_slice(b"EXFAT   ");
    boot[64..72].copy_from_slice(&2048u64.to_le_bytes()); // where VeraCrypt's own formatter says the volume starts
    boot[72..80].copy_from_slice(&total_sectors.to_le_bytes());
    boot[80..84].copy_from_slice(&(fat_off as u32).to_le_bytes());
    boot[84..88].copy_from_slice(&(fat_len as u32).to_le_bytes());
    boot[88..92].copy_from_slice(&(heap_off as u32).to_le_bytes());
    boot[92..96].copy_from_slice(&clusters.to_le_bytes());
    boot[96..100].copy_from_slice(&root_first.to_le_bytes());
    boot[100..104].copy_from_slice(&serial.to_le_bytes());
    boot[104..106].copy_from_slice(&0x0100u16.to_le_bytes());
    boot[108] = 9;
    boot[109] = spc.trailing_zeros() as u8;
    boot[110] = 1;
    boot[111] = 0x80;
    boot[112] = 0;
    boot[510] = 0x55;
    boot[511] = 0xAA;
    let mut region = vec![0u8; 12 * 512];
    region[..512].copy_from_slice(&boot);
    for i in 1..=8 {
        region[i * 512 + 508..i * 512 + 512].copy_from_slice(&[0, 0, 0x55, 0xAA]);
    }
    let mut sum = 0u32;
    for (i, &b) in region[..11 * 512].iter().enumerate() {
        if i == 106 || i == 107 || i == 112 {
            continue;
        }
        sum = rot_add(sum, b);
    }
    for k in 0..128 {
        region[11 * 512 + k * 4..11 * 512 + k * 4 + 4].copy_from_slice(&sum.to_le_bytes());
    }
    s.seek(SeekFrom::Start(0))?;
    s.write_all(&region)?;
    s.write_all(&region)?; // backup boot region
    // FAT: media entries, then the chains of the three system files
    let mut fat = vec![0u8; (fat_len * sector) as usize];
    let mut put = |c: u32, v: u32| fat[c as usize * 4..c as usize * 4 + 4].copy_from_slice(&v.to_le_bytes());
    put(0, 0xFFFF_FFF8);
    put(1, EOC);
    for (first, n) in [(bm_first, bitmap_cl), (up_first, up_cl), (root_first, 1)] {
        for k in 0..n {
            put(first + k, if k + 1 == n { EOC } else { first + k + 1 });
        }
    }
    s.seek(SeekFrom::Start(fat_off * sector))?;
    s.write_all(&fat)?;
    // allocation bitmap
    let mut bm = vec![0u8; (bitmap_cl as u64 * cs) as usize];
    for c in 0..(bitmap_cl + up_cl + 1) as usize {
        bm[c / 8] |= 1 << (c % 8);
    }
    let coff = |c: u32| (heap_off * sector) + (c as u64 - 2) * cs;
    s.seek(SeekFrom::Start(coff(bm_first)))?;
    s.write_all(&bm)?;
    let mut upb = up_bytes.clone();
    upb.resize((up_cl as u64 * cs) as usize, 0);
    s.seek(SeekFrom::Start(coff(up_first)))?;
    s.write_all(&upb)?;
    // root directory: label, bitmap, up-case
    let mut root = vec![0u8; cs as usize];
    let units: Vec<u16> = label.encode_utf16().take(11).collect();
    // no label: leave the slot as a deleted label entry, as Windows does
    root[0] = if units.is_empty() { 0x03 } else { 0x83 };
    root[1] = units.len() as u8;
    for (i, u) in units.iter().enumerate() {
        root[2 + i * 2..4 + i * 2].copy_from_slice(&u.to_le_bytes());
    }
    root[32] = 0x81;
    root[52..56].copy_from_slice(&bm_first.to_le_bytes());
    root[56..64].copy_from_slice(&bitmap_bytes.to_le_bytes());
    root[64] = 0x82;
    let ucs = up_bytes.chunks(1).fold(0u32, |a, b| rot_add(a, b[0]));
    root[68..72].copy_from_slice(&ucs.to_le_bytes());
    root[84..88].copy_from_slice(&up_first.to_le_bytes());
    root[88..96].copy_from_slice(&(up_bytes.len() as u64).to_le_bytes());
    s.seek(SeekFrom::Start(coff(root_first)))?;
    s.write_all(&root)?;
    s.flush()
}

/// The standard up-case table (compressed: 0xFFFF, n = "the next n characters map to themselves"), exactly as the
/// exFAT specification publishes it; Windows mounts a volume with any other table read-only.
fn upcase_table() -> Vec<u16> {
    include_bytes!("upcase.bin").chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}
