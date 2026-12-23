//! Puts the disks of a RAID set back together as one source, so every scanner reads the array as if it were one disk.
//! RAID 0, 1, 4, 5 and 6 (with the four parity layouts of Linux md for 5 and 6), JBOD (disks one after another), a parity that moves
//! every few rows (`delay`) and disks that start with some metadata (`data_offset`). Disks that are gone are rebuilt from parity: one for
//! RAID 4 and 5, two for RAID 6. A read that fails on a disk that is there is rebuilt the same way when the parity allows it.
//! When the settings of an array are not known, [`detect`] tries the likely ones and ranks them by how much of a file system comes out.
//! Read-only like every other source.
use crate::gf256::Gf;
use crate::source::{CachedSource, Source};
use std::cell::RefCell;
use std::io;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Raid0,
    Raid1,
    /// the disks one after another
    Jbod,
    /// data on all disks but the last, which holds the parity
    Raid4,
    /// parity moves from the last disk to the first; data follows the parity disk (the md default)
    Raid5LeftSymmetric,
    Raid5LeftAsymmetric,
    Raid5RightSymmetric,
    Raid5RightAsymmetric,
    /// two parities (P and Q); placed as md's algorithms 2, 0, 3 and 1 for RAID 6
    Raid6LeftSymmetric,
    Raid6LeftAsymmetric,
    Raid6RightSymmetric,
    Raid6RightAsymmetric,
}

const NAMES: [(Layout, &str); 12] = [
    (Layout::Raid0, "raid0"),
    (Layout::Raid1, "raid1"),
    (Layout::Jbod, "jbod"),
    (Layout::Raid4, "raid4"),
    (Layout::Raid5LeftSymmetric, "left-symmetric"),
    (Layout::Raid5LeftAsymmetric, "left-asymmetric"),
    (Layout::Raid5RightSymmetric, "right-symmetric"),
    (Layout::Raid5RightAsymmetric, "right-asymmetric"),
    (Layout::Raid6LeftSymmetric, "raid6-left-symmetric"),
    (Layout::Raid6LeftAsymmetric, "raid6-left-asymmetric"),
    (Layout::Raid6RightSymmetric, "raid6-right-symmetric"),
    (Layout::Raid6RightAsymmetric, "raid6-right-asymmetric"),
];

impl Layout {
    /// How many disks' worth of every row is parity.
    fn parity_disks(self) -> usize {
        match self {
            Layout::Raid0 | Layout::Raid1 | Layout::Jbod => 0,
            Layout::Raid4 | Layout::Raid5LeftSymmetric | Layout::Raid5LeftAsymmetric | Layout::Raid5RightSymmetric | Layout::Raid5RightAsymmetric => 1,
            _ => 2,
        }
    }

    pub fn name(self) -> &'static str {
        NAMES.iter().find(|(l, _)| *l == self).map(|(_, n)| *n).unwrap()
    }

    pub fn from_name(s: &str) -> Option<Layout> {
        NAMES.iter().find(|(_, n)| *n == s).map(|(l, _)| *l)
    }

    fn left(self) -> bool {
        matches!(self, Layout::Raid5LeftSymmetric | Layout::Raid5LeftAsymmetric | Layout::Raid6LeftSymmetric | Layout::Raid6LeftAsymmetric)
    }

    fn symmetric(self) -> bool {
        matches!(self, Layout::Raid5LeftSymmetric | Layout::Raid5RightSymmetric | Layout::Raid6LeftSymmetric | Layout::Raid6RightSymmetric)
    }
}

/// How the array was made. `order[i]` is the index into the list of disks given that holds position `i` of the array.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raid {
    pub layout: Layout,
    /// bytes of one chunk (the stripe unit), a power of two
    pub stripe: u64,
    pub order: Vec<usize>,
    /// the parity moves to the next disk every `delay` rows (1 for md and most controllers)
    pub delay: u64,
    /// bytes at the start of every disk before the array's data (a metadata area)
    pub data_offset: u64,
}

impl Raid {
    pub fn new(layout: Layout, stripe: u64, order: Vec<usize>) -> Raid {
        Raid { layout, stripe, order, delay: 1, data_offset: 0 }
    }
}

/// Where one chunk of the array lies: which position holds it, in which row, and where that row's parities are.
struct Place {
    data: usize,
    row: u64,
    pd: Option<usize>,
    qd: Option<usize>,
}

pub struct RaidSource<S: Source> {
    disks: Vec<Option<S>>,
    cfg: Raid,
    len: u64,
    gf: Gf,
}

impl<S: Source> RaidSource<S> {
    /// `disks` in any order, `None` for a disk that is gone (as many as the level can lose).
    pub fn new(disks: Vec<Option<S>>, cfg: Raid) -> io::Result<RaidSource<S>> {
        let n = disks.len();
        let bad = |m: &str| Err(io::Error::new(io::ErrorKind::InvalidInput, m.to_string()));
        if n < 2 || cfg.order.len() != n || !cfg.stripe.is_power_of_two() || cfg.stripe < 512 || cfg.delay == 0 {
            return bad("a RAID needs two or more disks, an order for each, a stripe that is a power of two and a delay of at least 1");
        }
        let mut seen = vec![false; n];
        for &o in &cfg.order {
            if o >= n || std::mem::replace(&mut seen[o], true) {
                return bad("the order must name every disk once");
            }
        }
        let p = cfg.layout.parity_disks();
        if (p == 1 && n < 3) || (p == 2 && n < 4) {
            return bad("RAID 4 and 5 need three disks or more, RAID 6 four");
        }
        let gone = disks.iter().filter(|d| d.is_none()).count();
        let can_lose = match cfg.layout {
            Layout::Raid0 | Layout::Jbod => 0,
            Layout::Raid1 => n - 1,
            Layout::Raid6LeftSymmetric | Layout::Raid6LeftAsymmetric | Layout::Raid6RightSymmetric | Layout::Raid6RightAsymmetric => 2,
            _ => 1,
        };
        if gone > can_lose {
            return bad("more disks are missing than this level can rebuild (RAID 0 and JBOD none, RAID 4 and 5 one, RAID 6 two)");
        }
        let usable = |d: &Option<S>| d.as_ref().map(|d| d.len().saturating_sub(cfg.data_offset));
        let len = match cfg.layout {
            Layout::Jbod => disks.iter().filter_map(usable).sum(),
            _ => {
                let shortest = disks.iter().filter_map(usable).min().unwrap_or(0);
                let data = match cfg.layout {
                    Layout::Raid1 => 1,
                    Layout::Raid0 => n as u64,
                    l => (n - l.parity_disks()) as u64,
                };
                shortest / cfg.stripe * cfg.stripe * data
            }
        };
        Ok(RaidSource { disks, cfg, len, gf: Gf::new() })
    }

    /// Where chunk `s` of the array is, by the rules of the layout (Linux md's for the parity layouts).
    fn place(&self, s: u64) -> Place {
        let n = self.disks.len() as u64;
        match self.cfg.layout {
            Layout::Raid0 => Place { data: (s % n) as usize, row: s / n, pd: None, qd: None },
            Layout::Raid1 | Layout::Jbod => Place { data: 0, row: s, pd: None, qd: None },
            Layout::Raid4 => Place { data: (s % (n - 1)) as usize, row: s / (n - 1), pd: Some(n as usize - 1), qd: None },
            l => {
                let two = l.parity_disks() == 2;
                let width = n - l.parity_disks() as u64;
                let (row, idx) = (s / width, s % width);
                // the parity moves once per `delay` rows
                let step = row / self.cfg.delay;
                let pd = if l.left() { (n - 1) - step % n } else { step % n };
                let (data, qd) = if !two {
                    (if l.symmetric() { (pd + 1 + idx) % n } else { idx + u64::from(idx >= pd) }, None)
                } else if l.symmetric() {
                    ((pd + 2 + idx) % n, Some((pd + 1) % n))
                } else if pd == n - 1 {
                    // Q D D D P
                    (idx + 1, Some(0))
                } else {
                    // D D P Q D
                    (if idx >= pd { idx + 2 } else { idx }, Some(pd + 1))
                };
                Place { data: data as usize, row, pd: Some(pd as usize), qd: qd.map(|q| q as usize) }
            }
        }
    }

    fn missing(&self, pos: usize) -> bool {
        self.disks[self.cfg.order[pos]].is_none()
    }

    /// Reads from the disk at array position `pos`; an error when the disk is gone.
    fn read_pos(&mut self, pos: usize, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let off = self.cfg.data_offset + at;
        match &mut self.disks[self.cfg.order[pos]] {
            Some(d) => d.read_at(off, buf),
            None => Err(io::Error::new(io::ErrorKind::NotFound, "that disk of the array is missing")),
        }
    }

    /// The data positions of a RAID 6 row in the order of their coefficients: starting just after Q, around the ring, skipping P and Q.
    fn syndrome_order(&self, pd: usize, qd: usize) -> Vec<usize> {
        let n = self.disks.len();
        (1..=n).map(|k| (qd + k) % n).filter(|&p| p != pd && p != qd).collect()
    }

    /// Rebuilds the chunk part at `at` of position `x` from the rest of its row. `lost` lists every position that cannot be read (including `x`).
    fn rebuild(&mut self, place: &Place, x: usize, lost: &[usize], at: u64, buf: &mut [u8]) -> io::Result<()> {
        let n = self.disks.len();
        let cannot = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
        let mut tmp = vec![0u8; buf.len()];
        let (pd, qd) = (place.pd.ok_or_else(|| cannot("this level has no parity"))?, place.qd);
        let Some(qd) = qd else {
            // one parity: the lost chunk is the XOR of all the others of its row
            if lost.len() > 1 {
                return Err(cannot("more than one chunk of the row is unreadable"));
            }
            buf.fill(0);
            for p in (0..n).filter(|&p| p != x) {
                self.read_pos(p, at, &mut tmp)?;
                buf.iter_mut().zip(&tmp).for_each(|(b, t)| *b ^= t);
            }
            return Ok(());
        };
        let order = self.syndrome_order(pd, qd);
        let coef = |p: usize| order.iter().position(|&q| q == p);
        let others_lost: Vec<usize> = lost.iter().copied().filter(|&p| p != x).collect();
        if lost.len() > 2 {
            return Err(cannot("more than two chunks of the row are unreadable"));
        }
        // sums over the data that can still be read, without the lost positions: S1 = XOR of D_j, S2 = sum of g^j D_j
        let mut p_acc = vec![0u8; buf.len()];
        let mut q_acc = vec![0u8; buf.len()];
        for &j in order.iter().filter(|j| !lost.contains(j)) {
            self.read_pos(j, at, &mut tmp)?;
            p_acc.iter_mut().zip(&tmp).for_each(|(a, t)| *a ^= t);
            let c = self.gf.pow2(coef(j).unwrap());
            self.gf.mul_add(&mut q_acc, &tmp, c);
        }
        let i = coef(x);
        match (i, others_lost.as_slice()) {
            // x is P or Q itself: nothing asks for them, but a row with both parities lost has no use either
            (None, _) => return Err(cannot("a parity chunk was asked for")),
            (Some(_), []) | (Some(_), [_]) if others_lost.first().is_none_or(|&y| coef(y).is_none()) => {
                let i = i.unwrap();
                if !lost.contains(&pd) {
                    // D_x = P ^ (XOR of the other data)
                    self.read_pos(pd, at, &mut tmp)?;
                    buf.iter_mut().zip(p_acc.iter().zip(&tmp)).for_each(|(b, (a, t))| *b = a ^ t);
                } else if !lost.contains(&qd) {
                    // D_x = (Q ^ sum of g^j D_j) / g^i
                    self.read_pos(qd, at, &mut tmp)?;
                    buf.iter_mut().zip(q_acc.iter().zip(&tmp)).for_each(|(b, (a, t))| *b = a ^ t);
                    let inv = self.gf.inv(self.gf.pow2(i));
                    self.gf.scale(buf, inv);
                } else {
                    return Err(cannot("both parities and a data chunk are unreadable"));
                }
            }
            (Some(a), [y]) => {
                // two data chunks lost: P and Q give two equations
                let b = coef(*y).unwrap();
                if lost.contains(&pd) || lost.contains(&qd) {
                    return Err(cannot("two data chunks and a parity are unreadable"));
                }
                self.read_pos(pd, at, &mut tmp)?;
                let p1: Vec<u8> = p_acc.iter().zip(&tmp).map(|(a, t)| a ^ t).collect(); // D_x ^ D_y
                self.read_pos(qd, at, &mut tmp)?;
                let q1: Vec<u8> = q_acc.iter().zip(&tmp).map(|(a, t)| a ^ t).collect(); // g^a D_x ^ g^b D_y
                let (ga, gb) = (self.gf.pow2(a), self.gf.pow2(b));
                let denom = ga ^ gb;
                for k in 0..buf.len() {
                    buf[k] = self.gf.div(q1[k] ^ self.gf.mul(gb, p1[k]), denom);
                }
            }
            _ => return Err(cannot("an unexpected set of lost chunks")),
        }
        Ok(())
    }

    /// Does the parity of the array match its data? Looks at rows spread over the array (the first ones, and the rest evenly) until 24 of them hold data, 4 KB of each
    /// chunk, and counts the rows whose P (and for RAID 6 Q) are what the data says they should be. Rows of zeros say nothing and are not counted.
    /// Returns `(consistent rows, rows looked at)`; `None` when the layout has no parity or a disk is missing. A layout that only looks like the right
    /// one (the same data in the same places, the parity somewhere else) fails this, and it would rebuild a lost disk wrongly.
    pub fn parity_check(&mut self) -> Option<(u32, u32)> {
        let l = self.cfg.layout;
        let n = self.disks.len();
        if l.parity_disks() == 0 || (0..n).any(|p| self.missing(p)) {
            return None;
        }
        let width = (n - l.parity_disks()) as u64;
        let rows = self.len / (self.cfg.stripe * width);
        if rows == 0 {
            return Some((0, 0));
        }
        // rows are looked at until enough of them hold data: the first 64, then evenly spread ones (the free space of a disk is rows of zeros)
        let mut sample: Vec<u64> = (0..rows.min(64)).collect();
        sample.extend((0..448).map(|k| rows * k / 448));
        sample.sort_unstable();
        sample.dedup();
        let take = self.cfg.stripe.min(4096) as usize;
        let (mut good, mut checked) = (0u32, 0u32);
        for row in sample {
            let place = self.place(row * width);
            let (Some(pd), qd) = (place.pd, place.qd) else { return None };
            let at = row * self.cfg.stripe;
            let mut chunks: Vec<Vec<u8>> = Vec::with_capacity(n);
            for p in 0..n {
                let mut c = vec![0u8; take];
                if self.read_pos(p, at, &mut c).is_err() {
                    return None;
                }
                chunks.push(c);
            }
            let data_positions: Vec<usize> = match qd {
                Some(q) => self.syndrome_order(pd, q),
                None => (0..n).filter(|&p| p != pd).collect(),
            };
            if data_positions.iter().all(|&p| chunks[p].iter().all(|&b| b == 0)) {
                continue;
            }
            checked += 1;
            if checked > 24 {
                break; // enough rows to be sure
            }
            let mut p_sum = vec![0u8; take];
            let mut q_sum = vec![0u8; take];
            for (k, &p) in data_positions.iter().enumerate() {
                p_sum.iter_mut().zip(&chunks[p]).for_each(|(a, b)| *a ^= b);
                let g = self.gf.pow2(k);
                self.gf.mul_add(&mut q_sum, &chunks[p], g);
            }
            if p_sum == chunks[pd] && qd.is_none_or(|q| q_sum == chunks[q]) {
                good += 1;
            }
        }
        Some((good, checked))
    }

    /// Reads part of a chunk (`take` bytes at `inside`) of the array, rebuilding it from parity when its disk is gone or fails.
    fn read_chunk(&mut self, place: &Place, inside: u64, buf: &mut [u8]) -> io::Result<()> {
        let at = place.row * self.cfg.stripe + inside;
        let direct = if self.missing(place.data) { Err(io::Error::new(io::ErrorKind::NotFound, "missing")) } else { self.read_pos(place.data, at, buf) };
        let Err(first) = direct else { return Ok(()) };
        if self.cfg.layout.parity_disks() == 0 {
            return Err(first);
        }
        // the positions that cannot be read now: the disks that are gone, and this one
        let mut lost: Vec<usize> = (0..self.disks.len()).filter(|&p| self.missing(p)).collect();
        if !lost.contains(&place.data) {
            lost.push(place.data);
        }
        self.rebuild(place, place.data, &lost, at, buf)
    }
}

impl<S: Source> Source for RaidSource<S> {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let end = off.checked_add(buf.len() as u64).filter(|&e| e <= self.len).ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "read past the end of the array"))?;
        let stripe = self.cfg.stripe;
        let mut pos = off;
        if self.cfg.layout == Layout::Jbod {
            // each disk's usable part, one after another in the given order
            while pos < end {
                let mut start = 0u64;
                let mut found = None;
                for p in 0..self.disks.len() {
                    let l = self.disks[self.cfg.order[p]].as_ref().map_or(0, |d| d.len().saturating_sub(self.cfg.data_offset));
                    if pos < start + l {
                        found = Some((p, pos - start, (start + l - pos).min(end - pos)));
                        break;
                    }
                    start += l;
                }
                let (p, at, n) = found.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "past the last disk"))?;
                let from = (pos - off) as usize;
                self.read_pos(p, at, &mut buf[from..from + n as usize])?;
                pos += n;
            }
            return Ok(());
        }
        while pos < end {
            let (s, inside) = (pos / stripe, pos % stripe);
            let take = (stripe - inside).min(end - pos) as usize;
            let from = (pos - off) as usize;
            if self.cfg.layout == Layout::Raid1 {
                // any copy that reads
                let mut last = None;
                let mut ok = false;
                for p in 0..self.disks.len() {
                    if self.missing(p) {
                        continue;
                    }
                    match self.read_pos(p, s * stripe + inside, &mut buf[from..from + take]) {
                        Ok(()) => {
                            ok = true;
                            break;
                        }
                        Err(e) => last = Some(e),
                    }
                }
                if !ok {
                    return Err(last.unwrap_or_else(|| io::Error::other("no disk of the mirror can be read")));
                }
            } else {
                let place = self.place(s);
                self.read_chunk(&place, inside, &mut buf[from..from + take])?;
            }
            pos += take as u64;
        }
        Ok(())
    }
}

/// The settings [`detect`] tries, most common first: 64 KB, 512 KB, 128 KB, 32 KB, 16 KB, 256 KB, 1 MB, 8 KB, 4 KB chunks.
pub const STRIPES: [u64; 9] = [64 << 10, 512 << 10, 128 << 10, 32 << 10, 16 << 10, 256 << 10, 1 << 20, 8 << 10, 4 << 10];

/// Where the data may start on each disk: right at the start, or after the metadata area of md (1.0/1.1 and 1.2) .
pub const DATA_OFFSETS: [u64; 3] = [0, 264 * 512, 2048 * 512];

fn permutations(n: usize) -> Vec<Vec<usize>> {
    fn go(items: &mut Vec<usize>, k: usize, out: &mut Vec<Vec<usize>>) {
        if k == items.len() {
            out.push(items.clone());
            return;
        }
        for i in k..items.len() {
            items.swap(k, i);
            go(items, k + 1, out);
            items.swap(k, i);
        }
    }
    let mut out = Vec::new();
    go(&mut (0..n).collect(), 0, &mut out);
    out
}

/// A disk shared by all the attempts of [`detect`], with a cache in front, so the same first sectors are not read again for every try.
pub struct SharedDisk<S: Source>(Rc<RefCell<CachedSource<S>>>);

impl<S: Source> Source for SharedDisk<S> {
    fn len(&self) -> u64 {
        self.0.borrow().len()
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.borrow_mut().read_at(off, buf)
    }
}

/// Does the start of an assembled array look like the start of a disk or a volume? A wrong setting puts some other chunk first, which
/// almost never looks like anything, so this throws most settings out for the price of a few small reads. What it can check is checked
/// hard: a GPT must have both of its checksums right (its table is 16 KB, so it spans chunks and also tells stripe sizes apart), an NTFS
/// boot sector must point at a file table that starts with `FILE` (which lies far away, so it tells layouts and orders apart). What it does
/// not know it accepts when the start is a boot sector or the first structure of ext, HFS+, APFS or btrfs.
fn plausible_start<S: Source>(src: &mut RaidSource<S>) -> bool {
    // the start first: it is a few small reads and throws out most settings
    if !start_looks_right(src) {
        return false;
    }
    // the parity of a healthy array matches its data everywhere; a setting that is wrong about it does not
    match src.parity_check() {
        Some((good, checked)) => !(checked >= 3 && good * 4 < checked * 3),
        None => true,
    }
}

fn start_looks_right<S: Source>(src: &mut RaidSource<S>) -> bool {
    let mut b = [0u8; 4096];
    if src.len() < 4096 || src.read_at(0, &mut b).is_err() {
        return false;
    }
    if &b[512..520] == b"EFI PART" {
        return gpt_holds(src, &b);
    }
    if let Some(known) = volume_start(src, 0, &b[..512]) {
        return known;
    }
    let le16 = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    if le16(1024 + 0x38) == 0xEF53 || matches!(&b[1024..1026], b"H+" | b"HX") || &b[32..36] == b"NXSB" {
        return true;
    }
    if b[510] == 0x55 && b[511] == 0xAA {
        // an MBR: the first partition's start must hold a volume that makes sense, if it is one this knows
        for e in 0..4 {
            let at = 446 + e * 16;
            let start = u32::from_le_bytes(b[at + 8..at + 12].try_into().unwrap()) as u64 * 512;
            let mut s = [0u8; 512];
            if b[at + 4] != 0 && start > 0 && src.read_at(start, &mut s).is_ok() {
                if let Some(ok) = volume_start(src, start, &s) {
                    return ok;
                }
            }
        }
        return true;
    }
    let mut m = [0u8; 8];
    src.len() > 0x10048 && src.read_at(0x10040, &mut m).is_ok() && &m == b"_BHRfS_M"
}

/// For a boot sector at byte `at` of the array: `Some(ok)` when it is an NTFS one (ok: its file table starts with `FILE`), `Some(true)` for exFAT or FAT
/// with their signatures, `None` when it is not a boot sector this knows.
fn volume_start<S: Source>(src: &mut RaidSource<S>, at: u64, s: &[u8]) -> Option<bool> {
    if s.len() < 512 || s[510] != 0x55 || s[511] != 0xAA {
        return None;
    }
    if &s[3..11] == b"NTFS    " {
        let bps = u16::from_le_bytes([s[0x0B], s[0x0C]]) as u64;
        let bpc = bps * s[0x0D] as u64;
        let (mft, mirror) = (u64::from_le_bytes(s[0x30..0x38].try_into().unwrap()), u64::from_le_bytes(s[0x38..0x40].try_into().unwrap()));
        let sectors = u64::from_le_bytes(s[0x28..0x30].try_into().unwrap());
        let has_file = |src: &mut RaidSource<S>, lcn: u64| -> bool {
            let mut sig = [0u8; 4];
            at.checked_add(lcn.saturating_mul(bpc)).is_some_and(|off| off + 4 <= src.len() && src.read_at(off, &mut sig).is_ok() && &sig == b"FILE")
        };
        // three places far from each other must agree: the file table, its mirror, the copy of the boot sector after the last sector
        let backup = {
            let mut c = [0u8; 512];
            at.checked_add(sectors.saturating_mul(bps)).is_some_and(|off| off + 512 <= src.len() && src.read_at(off, &mut c).is_ok() && c[..] == s[..512])
        };
        return Some(has_file(src, mft) && (has_file(src, mirror) || backup));
    }
    if &s[3..11] == b"EXFAT   " || &s[0x52..0x5A] == b"FAT32   " || &s[0x36..0x3E] == b"FAT16   " {
        return Some(true);
    }
    None
}

/// A GUID partition table with the right checksums, and at least one entry. The header is at byte 512, its entries wherever it says.
fn gpt_holds<S: Source>(src: &mut RaidSource<S>, first: &[u8]) -> bool {
    use crate::verify::crc32;
    let h = &first[512..512 + 92];
    let size = u32::from_le_bytes(h[12..16].try_into().unwrap()) as usize;
    if !(92..=512).contains(&size) {
        return false;
    }
    let mut hdr = first[512..512 + size].to_vec();
    let want = u32::from_le_bytes(hdr[16..20].try_into().unwrap());
    hdr[16..20].fill(0);
    if crc32(&hdr) != want {
        return false;
    }
    let (lba, count, esize) = (u64::from_le_bytes(h[72..80].try_into().unwrap()), u32::from_le_bytes(h[80..84].try_into().unwrap()) as usize, u32::from_le_bytes(h[84..88].try_into().unwrap()) as usize);
    if count == 0 || count > 1024 || !(128..=1024).contains(&esize) {
        return false;
    }
    let mut table = vec![0u8; count * esize];
    if lba.checked_mul(512).is_none_or(|o| o + table.len() as u64 > src.len()) || src.read_at(lba * 512, &mut table).is_err() || crc32(&table) != u32::from_le_bytes(h[88..92].try_into().unwrap()) {
        return false;
    }
    // the first partition that holds a volume this knows must start with a sound boot sector
    for e in table.chunks(esize).filter(|e| e[..16].iter().any(|&b| b != 0)).take(4) {
        let start = u64::from_le_bytes(e[32..40].try_into().unwrap()) * 512;
        let mut s = [0u8; 512];
        if start + 512 <= src.len() && src.read_at(start, &mut s).is_ok() {
            if let Some(ok) = volume_start(src, start, &s) {
                return ok;
            }
        }
    }
    true
}

/// Tries the likely settings for `count` disks and ranks them by `score` (higher is better; 0 means nothing sensible came out). `make(i)`
/// gives a fresh source for disk `i` (read once and cached for all the tries); `missing` is a disk that is gone. Returns only settings
/// that scored. Settings are first filtered by [`plausible_start`]; only when nothing passes it are all of them scored. More than six disks
/// are not tried in every order (that would be thousands): only the order given.
pub fn detect<S: Source>(make: &dyn Fn(usize) -> io::Result<S>, count: usize, missing: Option<usize>, score: &dyn Fn(RaidSource<SharedDisk<S>>) -> u32) -> io::Result<Vec<(Raid, u32)>> {
    let disks: Vec<Option<Rc<RefCell<CachedSource<S>>>>> = (0..count).map(|i| if Some(i) == missing { Ok(None) } else { make(i).map(|s| Some(Rc::new(RefCell::new(CachedSource::new(s, 64 << 10, 256))))) }).collect::<io::Result<_>>()?;
    let assemble = |cfg: &Raid| RaidSource::new(disks.iter().map(|d| d.as_ref().map(|d| SharedDisk(d.clone()))).collect(), cfg.clone());
    let orders = if count <= 6 { permutations(count) } else { vec![(0..count).collect()] };
    let layouts: Vec<Layout> = match count {
        2 => vec![Layout::Raid0, Layout::Raid1, Layout::Jbod],
        3 => vec![Layout::Raid5LeftSymmetric, Layout::Raid5LeftAsymmetric, Layout::Raid5RightSymmetric, Layout::Raid5RightAsymmetric, Layout::Raid4, Layout::Raid0, Layout::Jbod],
        _ => vec![
            Layout::Raid5LeftSymmetric,
            Layout::Raid5LeftAsymmetric,
            Layout::Raid5RightSymmetric,
            Layout::Raid5RightAsymmetric,
            Layout::Raid6LeftSymmetric,
            Layout::Raid6LeftAsymmetric,
            Layout::Raid6RightSymmetric,
            Layout::Raid6RightAsymmetric,
            Layout::Raid4,
            Layout::Raid0,
            Layout::Jbod,
        ],
    };
    let mut candidates: Vec<Raid> = Vec::new();
    for &stripe in &STRIPES {
        for &layout in &layouts {
            for &data_offset in &DATA_OFFSETS {
                for order in &orders {
                    // the same disks in another order are the same mirror
                    if layout == Layout::Raid1 && order != &orders[0] {
                        continue;
                    }
                    candidates.push(Raid { layout, stripe, order: order.clone(), delay: 1, data_offset });
                }
            }
        }
    }
    let mut ranked: Vec<(Raid, u32)> = Vec::new();
    // TOTALITY_RAID_TRACE=1 prints how the time went
    let trace = std::env::var_os("TOTALITY_RAID_TRACE").is_some();
    for pass in 0..2 {
        let (mut filtered, mut passed, mut t_filter, mut t_score) = (0u64, 0u64, std::time::Duration::ZERO, std::time::Duration::ZERO);
        for cfg in &candidates {
            let Ok(mut src) = assemble(cfg) else { continue };
            filtered += 1;
            if pass == 0 {
                let t = std::time::Instant::now();
                let ok = plausible_start(&mut src);
                t_filter += t.elapsed();
                if !ok {
                    continue;
                }
            }
            passed += 1;
            let t = std::time::Instant::now();
            let s = score(src);
            t_score += t.elapsed();
            if s > 0 {
                ranked.push((cfg.clone(), s));
            }
        }
        if trace {
            eprintln!("raid pass {pass}: {filtered} settings assembled, {passed} scored; filter {t_filter:.2?}, scoring {t_score:.2?}, {} gave a volume", ranked.len());
        }
        // the second pass is for arrays whose start is not any of the things looked for (a container, an encrypted volume)
        if !ranked.is_empty() {
            break;
        }
    }
    ranked.sort_by_key(|r| std::cmp::Reverse(r.1)); // the sort is stable, so ties keep the order of likelihood
    Ok(ranked)
}

/// A score for [`detect`]: a file system that opens is worth one point, each file or folder it lists another, and each of
/// up to 16 files spread over the volume whose contents check out (see `verify`) ten more. The last is what tells settings
/// apart that agree on the first chunks, where the file system's own tables lie, and differ later, where the files are.
pub fn volume_score<S: Source + 'static>(src: RaidSource<S>) -> u32 {
    use crate::volume::open_source;
    // the opener asks for a fresh source several times (the partition table, each partition, the search for volumes); all of them
    // read the same array
    struct Shared<S: Source>(Rc<RefCell<RaidSource<S>>>);
    impl<S: Source> Source for Shared<S> {
        fn len(&self) -> u64 {
            self.0.borrow().len()
        }
        fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
            self.0.borrow_mut().read_at(off, buf)
        }
    }
    let shared = Rc::new(RefCell::new(src));
    let make = || Ok(Box::new(Shared(shared.clone())) as Box<dyn Source>);
    let Ok(mut vol) = open_source(&make, None) else { return 0 };
    crate::volume::quality(&mut vol).score()
}
