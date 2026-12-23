//! Builds small disk images in memory for tests: an NTFS volume whose every byte is known, so a test can say exactly what a
//! scan must find. Nothing here is used by the recovery code itself.
use crate::source::{MemSource, Source};
use std::io;

pub const CLUSTER: u64 = 4096;
pub const RECORD: usize = 1024;
pub const MFT_CLUSTER: u64 = 4;
pub const MFT_RECORDS: u64 = 64;
const BITMAP_CLUSTER: u64 = MFT_CLUSTER + MFT_RECORDS * RECORD as u64 / CLUSTER;
const FIRST_FREE: u64 = BITMAP_CLUSTER + 4;
pub const TOTAL_CLUSTERS: u64 = 512;

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// `(length, first cluster)` pairs as an NTFS run list.
pub fn encode_runs(runs: &[(u64, u64)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut prev = 0i64;
    for &(len, lcn) in runs {
        let delta = lcn as i64 - prev;
        prev = lcn as i64;
        let size = |v: i64| -> usize {
            (1..=8).find(|&n| {
                let lo = -(1i128 << (8 * n - 1));
                let hi = (1i128 << (8 * n - 1)) - 1;
                (v as i128) >= lo && (v as i128) <= hi
            }).unwrap()
        };
        let ls = (1..=8).find(|&n| len < 1u64 << (8 * n)).unwrap();
        let os = size(delta);
        out.push((os as u8) << 4 | ls as u8);
        out.extend_from_slice(&len.to_le_bytes()[..ls]);
        out.extend_from_slice(&delta.to_le_bytes()[..os]);
    }
    out.push(0);
    out
}

/// Like [`encode_runs`] but a run may be sparse (`None`): it has a length and no offset, and the next run's offset is still counted from the last real one.
pub fn encode_runs_sparse(runs: &[(u64, Option<u64>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut prev = 0i64;
    for &(len, lcn) in runs {
        let ls = (1..=8).find(|&n| len < 1u64 << (8 * n)).unwrap();
        match lcn {
            None => {
                out.push(ls as u8);
                out.extend_from_slice(&len.to_le_bytes()[..ls]);
            }
            Some(lcn) => {
                let delta = lcn as i64 - prev;
                prev = lcn as i64;
                let os = (1..=8).find(|&n| (delta as i128) >= -(1i128 << (8 * n - 1)) && (delta as i128) < (1i128 << (8 * n - 1))).unwrap();
                out.push((os as u8) << 4 | ls as u8);
                out.extend_from_slice(&len.to_le_bytes()[..ls]);
                out.extend_from_slice(&delta.to_le_bytes()[..os]);
            }
        }
    }
    out.push(0);
    out
}

fn align8(v: usize) -> usize {
    v.div_ceil(8) * 8
}

fn resident(ty: u32, id: u16, value: &[u8]) -> Vec<u8> {
    let len = align8(0x18 + value.len());
    let mut a = vec![0u8; len];
    put32(&mut a, 0, ty);
    put32(&mut a, 4, len as u32);
    put16(&mut a, 0x0E, id);
    put32(&mut a, 0x10, value.len() as u32);
    put16(&mut a, 0x14, 0x18);
    a[0x18..0x18 + value.len()].copy_from_slice(value);
    a
}

fn nonresident(ty: u32, id: u16, runs: &[(u64, u64)], size: u64) -> Vec<u8> {
    let enc = encode_runs(runs);
    let len = align8(0x40 + enc.len());
    let mut a = vec![0u8; len];
    put32(&mut a, 0, ty);
    put32(&mut a, 4, len as u32);
    a[8] = 1;
    put16(&mut a, 0x0E, id);
    let clusters: u64 = runs.iter().map(|r| r.0).sum();
    put64(&mut a, 0x18, clusters.saturating_sub(1));
    put16(&mut a, 0x20, 0x40);
    put64(&mut a, 0x28, clusters * CLUSTER);
    put64(&mut a, 0x30, size);
    put64(&mut a, 0x38, size);
    a[0x40..0x40 + enc.len()].copy_from_slice(&enc);
    a
}

fn nonresident_compressed(id: u16, runs: &[(u64, Option<u64>)], size: u64, unit_log: u16, stored: u64) -> Vec<u8> {
    let enc = encode_runs_sparse(runs);
    let len = align8(0x48 + enc.len());
    let mut a = vec![0u8; len];
    put32(&mut a, 0, 0x80);
    put32(&mut a, 4, len as u32);
    a[8] = 1;
    put16(&mut a, 0x0C, 0x0001); // compressed
    put16(&mut a, 0x0E, id);
    let clusters: u64 = runs.iter().map(|r| r.0).sum();
    put64(&mut a, 0x18, clusters.saturating_sub(1));
    put16(&mut a, 0x20, 0x48);
    put16(&mut a, 0x22, unit_log);
    put64(&mut a, 0x28, clusters * CLUSTER);
    put64(&mut a, 0x30, size);
    put64(&mut a, 0x38, size);
    put64(&mut a, 0x40, stored);
    a[0x48..0x48 + enc.len()].copy_from_slice(&enc);
    a
}

fn file_name_value(parent: u64, parent_seq: u16, name: &str, size: u64, mtime: u64, dir: bool) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut v = vec![0u8; 0x42 + units.len() * 2];
    put64(&mut v, 0, parent | (parent_seq as u64) << 48);
    for i in 0..4 {
        put64(&mut v, 8 + i * 8, mtime);
    }
    put64(&mut v, 0x28, size);
    put64(&mut v, 0x30, size);
    put32(&mut v, 0x38, if dir { 0x1000_0000 } else { 0 });
    v[0x40] = units.len() as u8;
    v[0x41] = 1; // Win32 name
    for (i, u) in units.iter().enumerate() {
        put16(&mut v, 0x42 + i * 2, *u);
    }
    v
}

/// 2020-01-01 as an NTFS time
pub const MTIME: u64 = (1_577_836_800 + 11_644_473_600) * 10_000_000;

pub enum Content {
    None,
    Resident(Vec<u8>),
    Runs(Vec<(u64, u64)>, u64),
    /// An NTFS compressed attribute: runs (a `None` is sparse), the file's size, the unit as a power of two of clusters, the size stored on disk.
    Compressed { runs: Vec<(u64, Option<u64>)>, size: u64, unit_log: u16, stored: u64 },
}

/// Everything a file record holds in these tests.
pub struct Rec {
    pub number: u64,
    pub seq: u16,
    pub in_use: bool,
    pub dir: bool,
    pub parent: u64,
    pub parent_seq: u16,
    pub name: String,
    pub content: Content,
    pub lsn: u64,
    pub magic: [u8; 4],
}

impl Rec {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut r = vec![0u8; RECORD];
        r[..4].copy_from_slice(&self.magic);
        put16(&mut r, 4, 0x30);
        put16(&mut r, 6, 1 + (RECORD / 512) as u16);
        put64(&mut r, 8, self.lsn);
        put16(&mut r, 0x10, self.seq);
        put16(&mut r, 0x30, 0x0A0B); // the update sequence number
        put16(&mut r, 0x14, 0x38);
        put16(&mut r, 0x16, self.in_use as u16 | (self.dir as u16) << 1);
        put32(&mut r, 0x1C, RECORD as u32);
        put32(&mut r, 0x2C, self.number as u32);
        let size = match &self.content {
            Content::None => 0,
            Content::Resident(d) => d.len() as u64,
            Content::Runs(_, s) => *s,
            Content::Compressed { size, .. } => *size,
        };
        let mut at = 0x38;
        let mut add = |r: &mut Vec<u8>, a: Vec<u8>| {
            r[at..at + a.len()].copy_from_slice(&a);
            at += a.len();
        };
        let mut si = vec![0u8; 0x30];
        for i in 0..4 {
            put64(&mut si, i * 8, MTIME);
        }
        add(&mut r, resident(0x10, 0, &si));
        add(&mut r, resident(0x30, 1, &file_name_value(self.parent, self.parent_seq, &self.name, size, MTIME, self.dir)));
        match &self.content {
            Content::None => {}
            Content::Resident(d) => add(&mut r, resident(0x80, 2, d)),
            Content::Runs(runs, s) => add(&mut r, nonresident(0x80, 2, runs, *s)),
            Content::Compressed { runs, size, unit_log, stored } => add(&mut r, nonresident_compressed(2, runs, *size, *unit_log, *stored)),
        }
        put32(&mut r, at, 0xFFFF_FFFF);
        put32(&mut r, 0x18, (at + 8) as u32);
        fixup(&mut r);
        r
    }
}

/// Puts the update sequence in: the last two bytes of every 512-byte block move into the array, a check value takes their place.
pub fn fixup(r: &mut [u8]) {
    let usa = u16::from_le_bytes([r[4], r[5]]) as usize;
    let count = u16::from_le_bytes([r[6], r[7]]) as usize;
    let usn = [r[usa], r[usa + 1]];
    for i in 1..count {
        let end = i * 512;
        r[usa + i * 2] = r[end - 2];
        r[usa + i * 2 + 1] = r[end - 1];
        r[end - 2..end].copy_from_slice(&usn);
    }
}

/// An index block (INDX) of a folder, listing `(file number, sequence, name, size, is folder)`.
pub fn indx_block(parent: u64, entries: &[(u64, u16, &str, u64, bool)]) -> Vec<u8> {
    indx_block_with_slack(parent, entries, &[])
}

/// [`indx_block`] with entries left in the slack behind the end of the list, as a folder leaves them when it drops a name.
pub fn indx_block_with_slack(parent: u64, entries: &[(u64, u16, &str, u64, bool)], stale: &[(u64, u16, &str, u64, bool)]) -> Vec<u8> {
    let mut b = vec![0u8; 4096];
    b[..4].copy_from_slice(b"INDX");
    put16(&mut b, 4, 0x28);
    put16(&mut b, 6, 1 + (4096 / 512) as u16);
    put64(&mut b, 8, 1);
    put16(&mut b, 0x28, 0x0C0D); // the update sequence number
    let first = 0x40usize;
    let mut at = first;
    for &(n, seq, name, size, dir) in entries {
        let key = file_name_value(parent, 5, name, size, MTIME, dir);
        let len = align8(0x10 + key.len());
        put64(&mut b, at, n | (seq as u64) << 48);
        put16(&mut b, at + 8, len as u16);
        put16(&mut b, at + 10, key.len() as u16);
        b[at + 0x10..at + 0x10 + key.len()].copy_from_slice(&key);
        at += len;
    }
    put16(&mut b, at + 8, 0x10);
    put16(&mut b, at + 12, 2);
    at += 0x10;
    put32(&mut b, 0x18, (first - 0x18) as u32);
    put32(&mut b, 0x1C, (at - 0x18) as u32);
    // the dropped names stay behind the end of the list
    let mut s = at;
    for &(n, seq, name, size, dir) in stale {
        let key = file_name_value(parent, 5, name, size, MTIME, dir);
        let len = align8(0x10 + key.len());
        put64(&mut b, s, n | (seq as u64) << 48);
        put16(&mut b, s + 8, len as u16);
        put16(&mut b, s + 10, key.len() as u16);
        b[s + 0x10..s + 0x10 + key.len()].copy_from_slice(&key);
        s += len;
    }
    put32(&mut b, 0x20, (4096 - 0x18) as u32);
    fixup(&mut b);
    b
}

/// One compression unit of a file for [`NtfsImage::add_compressed_file`].
pub enum CUnit {
    Raw(Vec<u8>),
    Lznt1(Vec<u8>),
    Sparse,
}

pub struct NtfsImage {
    pub bytes: Vec<u8>,
    next_record: u64,
    next_cluster: u64,
    used: Vec<bool>,
}

impl Default for NtfsImage {
    fn default() -> Self {
        Self::new()
    }
}

impl NtfsImage {
    pub fn new() -> NtfsImage {
        let mut im = NtfsImage { bytes: vec![0u8; (TOTAL_CLUSTERS * CLUSTER) as usize], next_record: 16, next_cluster: FIRST_FREE, used: vec![false; TOTAL_CLUSTERS as usize] };
        let b = &mut im.bytes;
        b[3..11].copy_from_slice(b"NTFS    ");
        put16(b, 0x0B, 512);
        b[0x0D] = 8;
        put64(b, 0x28, TOTAL_CLUSTERS * 8 - 1);
        put64(b, 0x30, MFT_CLUSTER);
        b[0x40] = 0xF6; // records of 2^10 bytes
        b[510] = 0x55;
        b[511] = 0xAA;
        for c in 0..FIRST_FREE {
            im.used[c as usize] = true;
        }
        let mft_clusters = MFT_RECORDS * RECORD as u64 / CLUSTER;
        let mft = Rec { number: 0, seq: 1, in_use: true, dir: false, parent: 5, parent_seq: 5, name: "$MFT".into(), content: Content::Runs(vec![(mft_clusters, MFT_CLUSTER)], MFT_RECORDS * RECORD as u64), lsn: 1, magic: *b"FILE" };
        im.put_record(0, &mft);
        let bm = Rec { number: 6, seq: 6, in_use: true, dir: false, parent: 5, parent_seq: 5, name: "$Bitmap".into(), content: Content::Runs(vec![(1, BITMAP_CLUSTER)], TOTAL_CLUSTERS / 8), lsn: 1, magic: *b"FILE" };
        im.put_record(6, &bm);
        let root = Rec { number: 5, seq: 5, in_use: true, dir: true, parent: 5, parent_seq: 5, name: ".".into(), content: Content::None, lsn: 1, magic: *b"FILE" };
        im.put_record(5, &root);
        im
    }

    pub fn record_offset(number: u64) -> usize {
        (MFT_CLUSTER * CLUSTER) as usize + number as usize * RECORD
    }

    pub fn put_record(&mut self, number: u64, rec: &Rec) {
        let at = Self::record_offset(number);
        self.bytes[at..at + RECORD].copy_from_slice(&rec.to_bytes());
    }

    /// A free stretch of clusters, marked used until `delete` gives it back.
    pub fn allocate(&mut self, clusters: u64) -> u64 {
        let first = self.next_cluster;
        for c in first..first + clusters {
            self.used[c as usize] = true;
        }
        self.next_cluster += clusters;
        first
    }

    /// Adds a file; a body of more than 600 bytes goes into clusters. Returns the record number.
    pub fn add_file(&mut self, parent: u64, name: &str, data: &[u8]) -> u64 {
        let number = self.next_record;
        self.next_record += 1;
        let content = if data.len() <= 600 {
            Content::Resident(data.to_vec())
        } else {
            let n = (data.len() as u64).div_ceil(CLUSTER);
            let first = self.allocate(n);
            let at = (first * CLUSTER) as usize;
            self.bytes[at..at + data.len()].copy_from_slice(data);
            Content::Runs(vec![(n, first)], data.len() as u64)
        };
        let rec = Rec { number, seq: 1, in_use: true, dir: false, parent, parent_seq: if parent == 5 { 5 } else { 1 }, name: name.into(), content, lsn: 10, magic: *b"FILE" };
        self.put_record(number, &rec);
        number
    }

    /// A compressed file made of `units`, each 16 clusters. `Raw` is a whole unit stored as it is (64 KB), `Lznt1` is a compressed stream (as
    /// Windows' compressor makes it) stored in as many clusters as it needs with the rest of the unit sparse, `Sparse` is all zeros. `size` is
    /// the file's real size. Returns the record number.
    pub fn add_compressed_file(&mut self, parent: u64, name: &str, units: &[CUnit], size: u64) -> u64 {
        let number = self.next_record;
        self.next_record += 1;
        let unit_clusters = 16u64;
        let mut runs: Vec<(u64, Option<u64>)> = Vec::new();
        let mut stored = 0u64;
        for u in units {
            match u {
                CUnit::Sparse => runs.push((unit_clusters, None)),
                CUnit::Raw(bytes) => {
                    assert_eq!(bytes.len() as u64, unit_clusters * CLUSTER);
                    let at = self.allocate(unit_clusters);
                    self.bytes[(at * CLUSTER) as usize..][..bytes.len()].copy_from_slice(bytes);
                    runs.push((unit_clusters, Some(at)));
                    stored += unit_clusters * CLUSTER;
                }
                CUnit::Lznt1(stream) => {
                    let k = (stream.len() as u64).div_ceil(CLUSTER);
                    assert!(k < unit_clusters, "a stream that fills the unit is stored raw");
                    let at = self.allocate(k);
                    self.bytes[(at * CLUSTER) as usize..][..stream.len()].copy_from_slice(stream);
                    runs.push((k, Some(at)));
                    runs.push((unit_clusters - k, None));
                    stored += k * CLUSTER;
                }
            }
        }
        let rec = Rec { number, seq: 1, in_use: true, dir: false, parent, parent_seq: if parent == 5 { 5 } else { 1 }, name: name.into(), content: Content::Compressed { runs, size, unit_log: 4, stored }, lsn: 10, magic: *b"FILE" };
        self.put_record(number, &rec);
        number
    }

    /// Adds an alternate data stream (a named `$DATA` attribute) to the file whose record is `number`: resident when small, else in clusters.
    pub fn add_stream(&mut self, number: u64, name: &str, data: &[u8]) {
        let at = Self::record_offset(number);
        let mut rec = self.bytes[at..at + RECORD].to_vec();
        let usa = u16::from_le_bytes([rec[4], rec[5]]) as usize;
        for i in 1..1 + RECORD / 512 {
            let end = i * 512;
            rec[end - 2] = rec[usa + i * 2];
            rec[end - 1] = rec[usa + i * 2 + 1];
        }
        let used = u32::from_le_bytes(rec[0x18..0x1C].try_into().unwrap()) as usize;
        let marker = used - 8;
        let units: Vec<u16> = name.encode_utf16().collect();
        let attr = if data.len() <= 300 {
            let value_at = align8(0x18 + units.len() * 2);
            let mut a = vec![0u8; align8(value_at + data.len())];
            put32(&mut a, 0, 0x80);
            let al = a.len() as u32;
            put32(&mut a, 4, al);
            a[9] = units.len() as u8;
            put16(&mut a, 0x0A, 0x18);
            put16(&mut a, 0x0E, 9);
            put32(&mut a, 0x10, data.len() as u32);
            put16(&mut a, 0x14, value_at as u16);
            for (i, u) in units.iter().enumerate() {
                put16(&mut a, 0x18 + i * 2, *u);
            }
            a[value_at..value_at + data.len()].copy_from_slice(data);
            a
        } else {
            let n = (data.len() as u64).div_ceil(CLUSTER);
            let first = self.allocate(n);
            self.bytes[(first * CLUSTER) as usize..][..data.len()].copy_from_slice(data);
            let runs = encode_runs(&[(n, first)]);
            let runs_at = align8(0x40 + units.len() * 2);
            let mut a = vec![0u8; align8(runs_at + runs.len())];
            put32(&mut a, 0, 0x80);
            let al = a.len() as u32;
            put32(&mut a, 4, al);
            a[8] = 1;
            a[9] = units.len() as u8;
            put16(&mut a, 0x0A, 0x40);
            put16(&mut a, 0x0E, 9);
            put64(&mut a, 0x18, n - 1);
            put16(&mut a, 0x20, runs_at as u16);
            put64(&mut a, 0x28, n * CLUSTER);
            put64(&mut a, 0x30, data.len() as u64);
            put64(&mut a, 0x38, data.len() as u64);
            for (i, u) in units.iter().enumerate() {
                put16(&mut a, 0x40 + i * 2, *u);
            }
            a[runs_at..runs_at + runs.len()].copy_from_slice(&runs);
            a
        };
        assert!(marker + attr.len() + 8 <= RECORD - 8, "the record has no room for the stream");
        rec[marker..marker + attr.len()].copy_from_slice(&attr);
        let end = marker + attr.len();
        put32(&mut rec, end, 0xFFFF_FFFF);
        put32(&mut rec, 0x18, (end + 8) as u32);
        fixup(&mut rec);
        self.bytes[at..at + RECORD].copy_from_slice(&rec);
    }

    /// Gives record 2 (`$LogFile`) the data `bytes`, in clusters of its own.
    pub fn set_logfile(&mut self, bytes: &[u8]) {
        let n = (bytes.len() as u64).div_ceil(CLUSTER).max(1);
        let at = self.allocate(n);
        self.bytes[(at * CLUSTER) as usize..][..bytes.len()].copy_from_slice(bytes);
        let rec = Rec { number: 2, seq: 2, in_use: true, dir: false, parent: 5, parent_seq: 5, name: "$LogFile".into(), content: Content::Runs(vec![(n, at)], bytes.len() as u64), lsn: 1, magic: *b"FILE" };
        self.put_record(2, &rec);
    }

    pub fn add_dir(&mut self, parent: u64, name: &str) -> u64 {
        let number = self.next_record;
        self.next_record += 1;
        let rec = Rec { number, seq: 1, in_use: true, dir: true, parent, parent_seq: if parent == 5 { 5 } else { 1 }, name: name.into(), content: Content::None, lsn: 10, magic: *b"FILE" };
        self.put_record(number, &rec);
        number
    }

    /// Deletes: the record's in-use flag goes, its clusters are free again, and its sequence number goes up by one.
    pub fn delete(&mut self, number: u64) {
        let at = Self::record_offset(number);
        let mut rec = self.bytes[at..at + RECORD].to_vec();
        // undo the update sequence, change, redo it
        let usa = u16::from_le_bytes([rec[4], rec[5]]) as usize;
        for i in 1..1 + RECORD / 512 {
            let end = i * 512;
            rec[end - 2] = rec[usa + i * 2];
            rec[end - 1] = rec[usa + i * 2 + 1];
        }
        let flags = u16::from_le_bytes([rec[0x16], rec[0x17]]) & !1;
        put16(&mut rec, 0x16, flags);
        let seq = u16::from_le_bytes([rec[0x10], rec[0x11]]);
        put16(&mut rec, 0x10, seq + 1);
        fixup(&mut rec);
        self.bytes[at..at + RECORD].copy_from_slice(&rec);
        // free its clusters
        let mut p = 0x38;
        loop {
            let ty = u32::from_le_bytes(rec_at(&self.bytes, at, p));
            if ty == 0xFFFF_FFFF {
                break;
            }
            let len = u32::from_le_bytes(rec_at(&self.bytes, at, p + 4)) as usize;
            let raw = &self.bytes[at + p..at + p + len];
            if ty == 0x80 && raw[8] != 0 {
                let mut i = u16::from_le_bytes([raw[0x20], raw[0x21]]) as usize;
                let mut lcn = 0i64;
                while raw[i] != 0 {
                    let (ls, os) = ((raw[i] & 0xF) as usize, (raw[i] >> 4) as usize);
                    let mut l = 0u64;
                    for k in 0..ls {
                        l |= (raw[i + 1 + k] as u64) << (8 * k);
                    }
                    if os > 0 {
                        let mut o = 0i64;
                        for k in 0..os {
                            o |= (raw[i + 1 + ls + k] as i64) << (8 * k);
                        }
                        if raw[i + ls + os] & 0x80 != 0 && os < 8 {
                            o |= -1i64 << (8 * os);
                        }
                        lcn += o;
                        for c in lcn as u64..lcn as u64 + l {
                            self.used[c as usize] = false;
                        }
                    }
                    i += 1 + ls + os;
                }
            }
            p += len;
        }
    }

    /// Writes the cluster bitmap and returns the finished image.
    pub fn finish(mut self) -> Vec<u8> {
        // the copy of the boot sector in the last sector of the volume
        let end = self.bytes.len();
        let boot = self.bytes[..512].to_vec();
        self.bytes[end - 512..].copy_from_slice(&boot);
        let at = (BITMAP_CLUSTER * CLUSTER) as usize;
        for (c, &u) in self.used.iter().enumerate() {
            if u {
                self.bytes[at + c / 8] |= 1 << (c % 8);
            }
        }
        self.bytes
    }

    pub fn source(self) -> MemSource {
        MemSource(self.finish())
    }
}

fn rec_at(bytes: &[u8], at: usize, p: usize) -> [u8; 4] {
    bytes[at + p..at + p + 4].try_into().unwrap()
}

/// Wraps a source and makes chosen byte ranges unreadable, as a failing disk does.
pub struct Failing<S: Source> {
    pub inner: S,
    pub bad: Vec<(u64, u64)>,
}

impl<S: Source> Source for Failing<S> {
    fn len(&self) -> u64 {
        self.inner.len()
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let end = off + buf.len() as u64;
        if self.bad.iter().any(|&(s, l)| s < end && s + l > off) {
            return Err(io::Error::other("injected read error"));
        }
        self.inner.read_at(off, buf)
    }
}

/// A small FAT12 volume: 512-byte clusters, a 32-entry root folder, 395 data clusters.
pub struct Fat12Image {
    pub bytes: Vec<u8>,
    /// 1 or 2 copies of the allocation table
    fats: usize,
    next: usize,
    /// number of entries used in each folder cluster, root is key 0
    used: std::collections::HashMap<usize, usize>,
}

const F_DATA: usize = 5 * 512;

impl Default for Fat12Image {
    fn default() -> Self {
        Self::new()
    }
}

impl Fat12Image {
    pub fn new() -> Fat12Image {
        Self::with_fats(1)
    }

    /// The same volume with two copies of the allocation table, as real FAT volumes have: the root folder and the data move two sectors on.
    pub fn new_two_fats() -> Fat12Image {
        Self::with_fats(2)
    }

    fn with_fats(fats: usize) -> Fat12Image {
        let mut d = vec![0u8; 400 * 512];
        d[3..11].copy_from_slice(b"MSDOS5.0");
        put16(&mut d, 0x0B, 512);
        d[0x0D] = 1;
        put16(&mut d, 0x0E, 1);
        d[0x10] = fats as u8;
        put16(&mut d, 0x11, 32);
        put16(&mut d, 0x13, 400);
        put16(&mut d, 0x16, 2);
        d[510] = 0x55;
        d[511] = 0xAA;
        let mut im = Fat12Image { bytes: d, fats, next: 2, used: Default::default() };
        im.set_fat(0, 0xFF8);
        im.set_fat(1, 0xFFF);
        im
    }

    fn root_off(&self) -> usize {
        (1 + 2 * self.fats) * 512
    }

    fn data_off(&self) -> usize {
        self.root_off() + 2 * 512
    }

    /// Where a table copy starts (copy 0 is the first).
    pub fn fat_off(copy: usize) -> usize {
        512 + copy * 1024
    }

    pub fn set_fat(&mut self, c: usize, v: u16) {
        for copy in 0..self.fats {
            let at = Self::fat_off(copy) + c + c / 2;
            let cur = u16::from_le_bytes([self.bytes[at], self.bytes[at + 1]]);
            let new = if c.is_multiple_of(2) { (cur & 0xF000) | v } else { (cur & 0x000F) | (v << 4) };
            self.bytes[at..at + 2].copy_from_slice(&new.to_le_bytes());
        }
    }

    /// Zeroes `len` bytes of one copy of the allocation table from `from` (a byte of the table).
    pub fn corrupt_fat(&mut self, copy: usize, from: usize, len: usize) {
        let at = Self::fat_off(copy) + from;
        self.bytes[at..at + len].fill(0);
    }

    /// Where cluster `c` is on this image.
    pub fn cluster_off(&self, c: usize) -> usize {
        self.data_off() + (c - 2) * 512
    }

    /// Where cluster `c` is on a one-FAT image (see [`Fat12Image::cluster_off`] for the general case).
    pub fn cluster_at(c: usize) -> usize {
        F_DATA + (c - 2) * 512
    }

    fn dir_slot(&mut self, parent: usize) -> usize {
        let n = self.used.entry(parent).or_insert(0);
        let i = *n;
        *n += 1;
        assert!(i < if parent == 0 { 32 } else { 16 }, "folder is full");
        if parent == 0 {
            self.root_off() + i * 32
        } else {
            self.cluster_off(parent) + i * 32
        }
    }

    fn name83(name: &str) -> [u8; 11] {
        let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
        let mut out = [b' '; 11];
        for (i, b) in stem.to_uppercase().bytes().take(8).enumerate() {
            out[i] = b;
        }
        for (i, b) in ext.to_uppercase().bytes().take(3).enumerate() {
            out[8 + i] = b;
        }
        out
    }

    fn write_entry(&mut self, at: usize, name: [u8; 11], attr: u8, first: usize, size: u32) {
        self.bytes[at..at + 11].copy_from_slice(&name);
        self.bytes[at + 11] = attr;
        put16(&mut self.bytes, at + 0x1A, first as u16);
        put32(&mut self.bytes, at + 0x1C, size);
        put16(&mut self.bytes, at + 0x18, (45 << 9) | (6 << 5) | 15); // 2025-06-15
    }

    /// A folder inside `parent` (0 for the root folder). Returns its cluster.
    pub fn add_dir(&mut self, parent: usize, name: &str) -> usize {
        let c = self.next;
        self.next += 1;
        self.set_fat(c, 0xFFF);
        let slot = self.dir_slot(parent);
        self.write_entry(slot, Self::name83(name), 0x10, c, 0);
        let base = self.cluster_off(c);
        self.write_entry(base, *b".          ", 0x10, c, 0);
        self.write_entry(base + 32, *b"..         ", 0x10, parent, 0);
        self.used.insert(c, 2);
        c
    }

    /// A file of `data` in `parent`, in clusters one after another. Returns its first cluster.
    pub fn add_file(&mut self, parent: usize, name: &str, data: &[u8]) -> usize {
        let n = data.len().div_ceil(512).max(1);
        let first = self.next;
        self.next += n;
        for i in 0..n {
            self.set_fat(first + i, if i + 1 == n { 0xFFF } else { (first + i + 1) as u16 });
        }
        let at = self.cluster_off(first);
        self.bytes[at..at + data.len()].copy_from_slice(data);
        let slot = self.dir_slot(parent);
        self.write_entry(slot, Self::name83(name), 0x20, first, data.len() as u32);
        first
    }

    /// Deletes the entry that names `first` in `parent`: its first byte becomes 0xE5 and its chain is emptied.
    pub fn delete(&mut self, parent: usize, first: usize) {
        let (base, count) = if parent == 0 { (self.root_off(), 32) } else { (self.cluster_off(parent), 16) };
        for i in 0..count {
            let at = base + i * 32;
            if self.bytes[at] != 0 && self.bytes[at] != 0xE5 && u16::from_le_bytes([self.bytes[at + 0x1A], self.bytes[at + 0x1B]]) as usize == first {
                self.bytes[at] = 0xE5;
            }
        }
        let mut c = first;
        loop {
            let at = Self::fat_off(0) + c + c / 2;
            let raw = u16::from_le_bytes([self.bytes[at], self.bytes[at + 1]]);
            let v = if c.is_multiple_of(2) { raw & 0xFFF } else { raw >> 4 } as usize;
            self.set_fat(c, 0);
            if !(2..0xFF8).contains(&v) {
                break;
            }
            c = v;
        }
    }

    /// What a quick format does to the root folder.
    pub fn wipe_root(&mut self) {
        let r = self.root_off();
        self.bytes[r..r + 2 * 512].fill(0);
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

/// A small ext volume: one group, 4 KB blocks, 64 inodes of 256 bytes, a journal in blocks 16 to 47, data from block 48.
/// `extents` chooses ext4 style extent lists, otherwise ext2 style block pointers (twelve direct ones).
pub struct ExtImage {
    pub bytes: Vec<u8>,
    extents: bool,
    next_inode: u64,
    next_block: u64,
    dirs: std::collections::HashMap<u64, (u64, Vec<usize>)>,
    journal_next: u64,
    journal_seq: u32,
}

const E_BS: usize = 4096;
const E_INODE_TABLE: u64 = 4;
const E_JOURNAL: u64 = 16;
const E_JOURNAL_LEN: u64 = 32;
const E_FIRST_DATA: u64 = 48;
pub const EXT_BLOCKS: u64 = 256;

fn be32w(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_be_bytes());
}

impl ExtImage {
    pub fn new(extents: bool) -> ExtImage {
        let mut d = vec![0u8; EXT_BLOCKS as usize * E_BS];
        let sb = 1024;
        put32(&mut d, sb, 64);
        put32(&mut d, sb + 4, EXT_BLOCKS as u32);
        put32(&mut d, sb + 0x18, 2);
        put32(&mut d, sb + 0x20, 32768);
        put32(&mut d, sb + 0x28, 64);
        put16(&mut d, sb + 0x38, 0xEF53);
        put32(&mut d, sb + 0x4C, 1);
        put16(&mut d, sb + 0x58, 256);
        put32(&mut d, sb + 0x5C, 4);
        put32(&mut d, sb + 0x60, 2 | if extents { 0x40 } else { 0 });
        put32(&mut d, sb + 0xE0, 8);
        let gdt = E_BS;
        put32(&mut d, gdt, 2);
        put32(&mut d, gdt + 4, 3);
        put32(&mut d, gdt + 8, E_INODE_TABLE as u32);
        let mut im = ExtImage { bytes: d, extents, next_inode: 11, next_block: E_FIRST_DATA, dirs: Default::default(), journal_next: 1, journal_seq: 1 };
        for b in 0..E_FIRST_DATA {
            im.set_block(b, true);
        }
        for i in 1..11 {
            im.set_inode_bit(i, true);
        }
        // the root folder
        let blk = im.alloc(1);
        im.write_inode(2, 0x41ED, 0, 2, &[(0, blk, 1)], 4096);
        im.init_dir(2, 2, blk);
        // the journal: inode 8, blocks 16..47
        im.write_inode_as(8, 0x8180, 0, 1, &[(0, E_JOURNAL, E_JOURNAL_LEN)], E_JOURNAL_LEN * 4096, true);
        let j = E_JOURNAL as usize * E_BS;
        be32w(&mut im.bytes, j, 0xC03B_3998);
        be32w(&mut im.bytes, j + 4, 4);
        be32w(&mut im.bytes, j + 0x0C, 4096);
        be32w(&mut im.bytes, j + 0x10, E_JOURNAL_LEN as u32);
        be32w(&mut im.bytes, j + 0x14, 1);
        be32w(&mut im.bytes, j + 0x18, 1);
        be32w(&mut im.bytes, j + 0x1C, 1);
        im
    }

    fn set_block(&mut self, b: u64, used: bool) {
        let at = 2 * E_BS + (b / 8) as usize;
        if used {
            self.bytes[at] |= 1 << (b % 8);
        } else {
            self.bytes[at] &= !(1 << (b % 8));
        }
    }

    fn set_inode_bit(&mut self, n: u64, used: bool) {
        let i = n - 1;
        let at = 3 * E_BS + (i / 8) as usize;
        if used {
            self.bytes[at] |= 1 << (i % 8);
        } else {
            self.bytes[at] &= !(1 << (i % 8));
        }
    }

    pub fn alloc(&mut self, n: u64) -> u64 {
        let b = self.next_block;
        self.next_block += n;
        for x in b..b + n {
            self.set_block(x, true);
        }
        b
    }

    pub fn inode_offset(n: u64) -> usize {
        E_INODE_TABLE as usize * E_BS + (n as usize - 1) * 256
    }

    /// `(file block, disk block, length)` pieces.
    fn write_inode(&mut self, n: u64, mode: u16, size: u64, links: u16, pieces: &[(u64, u64, u64)], blocks_bytes: u64) {
        self.write_inode_as(n, mode, size, links, pieces, blocks_bytes, self.extents)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_inode_as(&mut self, n: u64, mode: u16, size: u64, links: u16, pieces: &[(u64, u64, u64)], blocks_bytes: u64, extents: bool) {
        let at = Self::inode_offset(n);
        let _ = blocks_bytes;
        let i = &mut self.bytes[at..at + 256];
        i.fill(0);
        put16(i, 0, mode);
        put32(i, 4, size as u32);
        put32(i, 0x6C, (size >> 32) as u32);
        put32(i, 0x10, 1_577_836_800);
        put16(i, 0x1A, links);
        if extents {
            put32(i, 0x20, 0x80000);
            put16(i, 0x28, 0xF30A);
            put16(i, 0x2A, pieces.len() as u16);
            put16(i, 0x2C, 4);
            for (k, &(v, d, l)) in pieces.iter().enumerate() {
                let e = 0x28 + 12 + k * 12;
                put32(i, e, v as u32);
                put16(i, e + 4, l as u16);
                put16(i, e + 6, (d >> 32) as u16);
                put32(i, e + 8, d as u32);
            }
        } else {
            let mut slot = 0;
            for &(v, d, l) in pieces {
                for k in 0..l {
                    assert_eq!(v + k, slot as u64, "block pointer tests use one run from block 0");
                    assert!(slot < 12, "twelve direct blocks only");
                    put32(i, 0x28 + slot * 4, (d + k) as u32);
                    slot += 1;
                }
            }
        }
    }

    fn init_dir(&mut self, ino: u64, parent: u64, block: u64) {
        let at = block as usize * E_BS;
        self.put_dirent(at, ino, ".", 12, 2);
        self.put_dirent(at + 12, parent, "..", E_BS - 12, 2);
        self.dirs.insert(ino, (block, vec![at, at + 12]));
    }

    fn put_dirent(&mut self, at: usize, ino: u64, name: &str, rec: usize, ftype: u8) {
        put32(&mut self.bytes, at, ino as u32);
        put16(&mut self.bytes, at + 4, rec as u16);
        self.bytes[at + 6] = name.len() as u8;
        self.bytes[at + 7] = ftype;
        self.bytes[at + 8..at + 8 + name.len()].copy_from_slice(name.as_bytes());
    }

    fn link(&mut self, dir: u64, ino: u64, name: &str, ftype: u8) {
        let (block, offsets) = self.dirs.get(&dir).cloned().expect("folder");
        let last = *offsets.last().unwrap();
        let last_rec = u16::from_le_bytes([self.bytes[last + 4], self.bytes[last + 5]]) as usize;
        let last_real = (8 + self.bytes[last + 6] as usize).div_ceil(4) * 4;
        let new_at = last + last_real;
        let new_rec = last_rec - last_real;
        assert!(new_rec >= (8 + name.len()).div_ceil(4) * 4, "folder block is full");
        put16(&mut self.bytes, last + 4, last_real as u16);
        // the bytes between the shrunk entry and the end may hold stale entries: the new one overwrites only what it needs
        self.put_dirent(new_at, ino, name, new_rec, ftype);
        let _ = block;
        self.dirs.get_mut(&dir).unwrap().1.push(new_at);
    }

    pub fn add_dir(&mut self, parent: u64, name: &str) -> u64 {
        let n = self.next_inode;
        self.next_inode += 1;
        let blk = self.alloc(1);
        self.set_inode_bit(n, true);
        self.write_inode(n, 0x41ED, 4096, 2, &[(0, blk, 1)], 4096);
        self.init_dir(n, parent, blk);
        self.link(parent, n, name, 2);
        n
    }

    pub fn add_file(&mut self, parent: u64, name: &str, data: &[u8]) -> u64 {
        let n = self.next_inode;
        self.next_inode += 1;
        let blocks = (data.len() as u64).div_ceil(E_BS as u64).max(1);
        let first = self.alloc(blocks);
        let at = first as usize * E_BS;
        self.bytes[at..at + data.len()].copy_from_slice(data);
        self.set_inode_bit(n, true);
        self.write_inode(n, 0x81A4, data.len() as u64, 1, &[(0, first, blocks)], blocks * 4096);
        self.link(parent, n, name, 1);
        n
    }

    /// What deleting does: the name is merged into the entry before it, the inode gets a deletion time and no links, its
    /// blocks and its bit are freed. With extents the size and the extent count are set to zero (the entries stay); with
    /// block pointers only the deletion time and links change, as ext2 does.
    pub fn delete(&mut self, parent: u64, ino: u64) {
        let (_, offsets) = self.dirs.get(&parent).cloned().unwrap();
        let k = offsets.iter().position(|&o| u32::from_le_bytes(self.bytes[o..o + 4].try_into().unwrap()) as u64 == ino).expect("entry");
        let (prev, this) = (offsets[k - 1], offsets[k]);
        let rec = u16::from_le_bytes([self.bytes[this + 4], self.bytes[this + 5]]);
        let prev_rec = u16::from_le_bytes([self.bytes[prev + 4], self.bytes[prev + 5]]);
        put16(&mut self.bytes, prev + 4, prev_rec + rec);
        self.dirs.get_mut(&parent).unwrap().1.remove(k);
        let at = Self::inode_offset(ino);
        let mode = u16::from_le_bytes([self.bytes[at], self.bytes[at + 1]]);
        let _ = mode;
        put32(&mut self.bytes, at + 0x14, 1_700_000_000);
        put16(&mut self.bytes, at + 0x1A, 0);
        // free the blocks
        let runs: Vec<(u64, u64)> = if self.extents {
            let n = u16::from_le_bytes([self.bytes[at + 0x2A], self.bytes[at + 0x2B]]) as usize;
            (0..n).map(|i| {
                let e = at + 0x28 + 12 + i * 12;
                let len = u16::from_le_bytes([self.bytes[e + 4], self.bytes[e + 5]]) as u64;
                let start = u32::from_le_bytes(self.bytes[e + 8..e + 12].try_into().unwrap()) as u64;
                (start, len)
            }).collect()
        } else {
            let size = u32::from_le_bytes(self.bytes[at + 4..at + 8].try_into().unwrap()) as u64;
            (0..size.div_ceil(4096).min(12)).map(|i| (u32::from_le_bytes(self.bytes[at + 0x28 + i as usize * 4..][..4].try_into().unwrap()) as u64, 1)).collect()
        };
        for (s, l) in runs {
            for b in s..s + l {
                self.set_block(b, false);
            }
        }
        self.set_inode_bit(ino, false);
        if self.extents {
            put32(&mut self.bytes, at + 4, 0);
            put32(&mut self.bytes, at + 0x6C, 0);
            put16(&mut self.bytes, at + 0x2A, 0); // the extent count; the entries stay where they were
        }
    }

    /// Writes the current inode table into the journal as one transaction, as the file system does before it changes it.
    pub fn log_inode_table(&mut self) {
        let table_blocks = 4u64;
        let j = |b: u64| (E_JOURNAL + b) as usize * E_BS;
        let desc = self.journal_next;
        let seq = self.journal_seq;
        be32w(&mut self.bytes, j(desc), 0xC03B_3998);
        be32w(&mut self.bytes, j(desc) + 4, 1);
        be32w(&mut self.bytes, j(desc) + 8, seq);
        let mut at = j(desc) + 12;
        for t in 0..table_blocks {
            be32w(&mut self.bytes, at, (E_INODE_TABLE + t) as u32);
            let flags: u16 = if t == 0 { 0 } else { 2 } | if t + 1 == table_blocks { 8 } else { 0 };
            self.bytes[at + 6..at + 8].copy_from_slice(&flags.to_be_bytes());
            at += 8;
            if t == 0 {
                at += 16; // the file system UUID
            }
        }
        for t in 0..table_blocks {
            let from = (E_INODE_TABLE + t) as usize * E_BS;
            let to = j(desc + 1 + t);
            let copy = self.bytes[from..from + E_BS].to_vec();
            self.bytes[to..to + E_BS].copy_from_slice(&copy);
        }
        let commit = desc + 1 + table_blocks;
        be32w(&mut self.bytes, j(commit), 0xC03B_3998);
        be32w(&mut self.bytes, j(commit) + 4, 2);
        be32w(&mut self.bytes, j(commit) + 8, seq);
        self.journal_next = commit + 1;
        self.journal_seq += 1;
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

/// A small HFS+ volume: 4 KB blocks, a catalog B-tree with 512-byte nodes (so a few records already fill a leaf), an allocation
/// bitmap, an extents overflow file, files from block 16. The tree is one level of leaves: no index nodes.
/// An extents overflow record: the file, the block of the file it starts at, and its extents.
type OverflowRecord = (u32, u32, Vec<(u32, u32)>);

pub struct HfsImage {
    pub bytes: Vec<u8>,
    recs: Vec<(u32, Vec<u8>)>,
    removed: Vec<u32>,
    abandoned: Vec<usize>,
    freed: Vec<u32>,
    overflow: Vec<OverflowRecord>,
    next_id: u32,
    next_block: u32,
    /// where each record ended up: (leaf node, index in it)
    placed: std::collections::HashMap<u32, (usize, usize)>,
    extents_of: std::collections::HashMap<u32, Vec<(u32, u32)>>,
}

const H_BS: usize = 4096;
const H_NODE: usize = 512;
const H_CATALOG_BLOCK: usize = 2;
const H_NODES: usize = 64;
const H_OVERFLOW_BLOCK: usize = 10;
pub const HFS_BLOCKS: u32 = 512;

fn put16be(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_be_bytes());
}
fn put32be(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_be_bytes());
}
fn put64be(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_be_bytes());
}

impl Default for HfsImage {
    fn default() -> Self {
        Self::new()
    }
}

impl HfsImage {
    pub fn new() -> HfsImage {
        let mut im = HfsImage { bytes: vec![0u8; HFS_BLOCKS as usize * H_BS], recs: Vec::new(), removed: Vec::new(), abandoned: Vec::new(), freed: Vec::new(), overflow: Vec::new(), next_id: 16, next_block: 16, placed: Default::default(), extents_of: Default::default() };
        im.push_folder(1, "vol", 2);
        im
    }

    fn key(parent: u32, name: &str) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut k = vec![0u8; 8 + units.len() * 2];
        put16be(&mut k, 0, (6 + units.len() * 2) as u16);
        put32be(&mut k, 2, parent);
        put16be(&mut k, 6, units.len() as u16);
        for (i, u) in units.iter().enumerate() {
            put16be(&mut k, 8 + i * 2, *u);
        }
        if k.len() % 2 == 1 {
            k.push(0);
        }
        k
    }

    fn push_folder(&mut self, parent: u32, name: &str, id: u32) {
        let mut r = Self::key(parent, name);
        let mut d = vec![0u8; 88];
        put16be(&mut d, 0, 1);
        put32be(&mut d, 8, id);
        put32be(&mut d, 12, 3_700_000_000);
        put32be(&mut d, 16, 3_700_000_000);
        r.extend(d);
        self.recs.push((id, r));
    }

    fn fork_bytes(size: u64, blocks: u32, extents: &[(u32, u32)]) -> Vec<u8> {
        let mut f = vec![0u8; 80];
        put64be(&mut f, 0, size);
        put32be(&mut f, 12, blocks);
        for (i, e) in extents.iter().take(8).enumerate() {
            put32be(&mut f, 16 + i * 8, e.0);
            put32be(&mut f, 20 + i * 8, e.1);
        }
        f
    }

    fn push_file(&mut self, parent: u32, name: &str, id: u32, size: u64, blocks: u32, extents: &[(u32, u32)]) {
        let mut r = Self::key(parent, name);
        let mut d = vec![0u8; 248];
        put16be(&mut d, 0, 2);
        put32be(&mut d, 8, id);
        put32be(&mut d, 12, 3_700_000_000);
        put32be(&mut d, 16, 3_700_000_000);
        d[88..168].copy_from_slice(&Self::fork_bytes(size, blocks, extents));
        r.extend(d);
        self.extents_of.insert(id, extents.to_vec());
        self.recs.push((id, r));
    }

    pub fn add_folder(&mut self, parent: u32, name: &str) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.push_folder(parent, name, id);
        id
    }

    /// A file in one piece.
    pub fn add_file(&mut self, parent: u32, name: &str, data: &[u8]) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        let blocks = data.len().div_ceil(H_BS).max(1) as u32;
        let start = self.next_block;
        self.next_block += blocks;
        self.bytes[start as usize * H_BS..start as usize * H_BS + data.len()].copy_from_slice(data);
        self.push_file(parent, name, id, data.len() as u64, blocks, &[(start, blocks)]);
        id
    }

    /// A file in `pieces` pieces of one block each, with a free block between them; extents past the eighth go to the overflow file.
    pub fn add_fragmented(&mut self, parent: u32, name: &str, data: &[u8]) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        let blocks = data.len().div_ceil(H_BS) as u32;
        let mut extents = Vec::new();
        for (i, chunk) in data.chunks(H_BS).enumerate() {
            let b = self.next_block;
            self.next_block += 2;
            self.bytes[b as usize * H_BS..b as usize * H_BS + chunk.len()].copy_from_slice(chunk);
            let _ = i;
            extents.push((b, 1u32));
        }
        self.push_file(parent, name, id, data.len() as u64, blocks, &extents);
        for (k, group) in extents.chunks(8).enumerate().skip(1) {
            self.overflow.push((id, (k * 8) as u32, group.to_vec()));
        }
        id
    }

    /// Deletes a record: it is taken out of its leaf the way the file system does, and the bytes behind the last record stay.
    pub fn delete(&mut self, id: u32) {
        self.removed.push(id);
        self.freed.push(id);
    }

    /// Leaves a leaf node out of the chain (the tree has given the node up) without clearing it.
    pub fn abandon_leaf(&mut self, leaf: usize) {
        self.abandoned.push(leaf);
    }

    pub fn leaf_of(&self, id: u32) -> usize {
        self.placed[&id].0
    }

    fn mark_used(&mut self) {
        let used_to = self.next_block as usize;
        for b in (0..used_to).chain(std::iter::once(0)) {
            self.bytes[H_BS + b / 8] |= 0x80 >> (b % 8);
        }
    }

    pub fn finish(mut self) -> Vec<u8> {
        // volume header
        let vh = 1024;
        put16be(&mut self.bytes, vh, 0x482B);
        put16be(&mut self.bytes, vh + 2, 4);
        put32be(&mut self.bytes, vh + 0x28, H_BS as u32);
        put32be(&mut self.bytes, vh + 0x2C, HFS_BLOCKS);
        let fork = |size: u64, blocks: u32, start: u32| HfsImage::fork_bytes(size, blocks, &[(start, blocks)]);
        let cat_blocks = (H_NODES * H_NODE / H_BS) as u32;
        self.bytes[vh + 0x70..vh + 0xC0].copy_from_slice(&fork(H_BS as u64, 1, 1));
        self.bytes[vh + 0xC0..vh + 0x110].copy_from_slice(&fork(H_BS as u64, 1, H_OVERFLOW_BLOCK as u32));
        self.bytes[vh + 0x110..vh + 0x160].copy_from_slice(&fork((cat_blocks as u64) * H_BS as u64, cat_blocks, H_CATALOG_BLOCK as u32));
        // leaves: nodes 1.. in order
        let base = H_CATALOG_BLOCK * H_BS;
        let mut leaves: Vec<Vec<usize>> = vec![Vec::new()]; // record indexes per leaf
        let mut used = 14 + 2;
        for (i, (_, r)) in self.recs.iter().enumerate() {
            let need = r.len() + 2;
            if used + need > H_NODE {
                leaves.push(Vec::new());
                used = 14 + 2;
            }
            leaves.last_mut().unwrap().push(i);
            used += need;
        }
        assert!(leaves.len() < H_NODES, "too many records for the test catalog");
        let n_leaves = leaves.len();
        for (l, list) in leaves.iter().enumerate() {
            let node = base + (l + 1) * H_NODE;
            let n = &mut self.bytes[node..node + H_NODE];
            put32be(n, 0, if l + 1 < n_leaves { (l + 2) as u32 } else { 0 });
            put32be(n, 4, l as u32);
            n[8] = 0xFF;
            n[9] = 1;
            put16be(n, 10, list.len() as u16);
            let mut at = 14;
            for (k, &i) in list.iter().enumerate() {
                let r = &self.recs[i].1;
                n[at..at + r.len()].copy_from_slice(r);
                put16be(n, H_NODE - 2 * (k + 1), at as u16);
                self.placed.insert(self.recs[i].0, (l + 1, k));
                at += r.len();
            }
            put16be(n, H_NODE - 2 * (list.len() + 1), at as u16);
        }
        // the header node
        let n = &mut self.bytes[base..base + H_NODE];
        n[8] = 1;
        put16be(n, 10, 3);
        put16be(n, 14, 1);
        put32be(n, 16, 1);
        put32be(n, 20, self.recs.len() as u32);
        put32be(n, 24, 1);
        put32be(n, 28, n_leaves as u32);
        put16be(n, 32, H_NODE as u16);
        put16be(n, 34, 516);
        put32be(n, 36, H_NODES as u32);
        // removals, in the order given
        for id in std::mem::take(&mut self.removed) {
            let (leaf, idx) = self.placed[&id];
            let node = base + leaf * H_NODE;
            let n = &mut self.bytes[node..node + H_NODE];
            let count = u16::from_be_bytes([n[10], n[11]]) as usize;
            let off = |n: &[u8], i: usize| u16::from_be_bytes([n[H_NODE - 2 * (i + 1)], n[H_NODE - 2 * (i + 1) + 1]]) as usize;
            let (a, b, end) = (off(n, idx), off(n, idx + 1), off(n, count));
            let len = b - a;
            n.copy_within(b..end, a);
            // later records move down: the table entries follow; the old free-space bytes are not touched
            for j in idx + 1..=count {
                let v = off(n, j) - len;
                put16be(n, H_NODE - 2 * j, v as u16);
            }
            put16be(n, 10, (count - 1) as u16);
            for other in self.placed.values_mut().filter(|p| p.0 == leaf && p.1 > idx) {
                other.1 -= 1;
            }
        }
        // abandoned leaves leave the chain
        for l in std::mem::take(&mut self.abandoned) {
            let (prev, next) = (base + (l - 1) * H_NODE, base + l * H_NODE);
            let nl = u32::from_be_bytes(self.bytes[next..next + 4].try_into().unwrap());
            put32be(&mut self.bytes, prev, nl);
        }
        // the overflow file: header node, then one leaf
        let ob = H_OVERFLOW_BLOCK * H_BS;
        let n = &mut self.bytes[ob..ob + H_NODE];
        n[8] = 1;
        put16be(n, 10, 3);
        put16be(n, 14, 1);
        put32be(n, 16, 1);
        put32be(n, 24, 1);
        put32be(n, 28, 1);
        put16be(n, 32, H_NODE as u16);
        put16be(n, 34, 10);
        put32be(n, 36, 2);
        if !self.overflow.is_empty() {
            let leaf = ob + H_NODE;
            let n = &mut self.bytes[leaf..leaf + H_NODE];
            n[8] = 0xFF;
            n[9] = 1;
            put16be(n, 10, self.overflow.len() as u16);
            let mut at = 14;
            for (k, (id, start, ext)) in self.overflow.iter().enumerate() {
                put16be(n, at, 10);
                n[at + 2] = 0;
                put32be(n, at + 4, *id);
                put32be(n, at + 8, *start);
                for (e, &(s, c)) in ext.iter().enumerate() {
                    put32be(n, at + 12 + e * 8, s);
                    put32be(n, at + 16 + e * 8, c);
                }
                put16be(n, H_NODE - 2 * (k + 1), at as u16);
                at += 76;
            }
            put16be(n, H_NODE - 2 * (self.overflow.len() + 1), at as u16);
            put32be(&mut self.bytes, ob + 16, 1); // first leaf is node 1 of this tree
        }
        self.mark_used();
        for id in std::mem::take(&mut self.freed) {
            for &(s, c) in self.extents_of.get(&id).into_iter().flatten() {
                for b in s as usize..(s + c) as usize {
                    self.bytes[H_BS + b / 8] &= !(0x80 >> (b % 8));
                }
            }
        }
        self.bytes
    }
}

/// A small btrfs volume on one device: 4 KB sectors, 16 KB nodes, one chunk that maps logical addresses 1 MB to 7 MB straight
/// onto the same device offsets. Every tree is a single leaf. `commit` writes new copies of the trees at new addresses and
/// leaves the old ones where they were, as copy-on-write does.
pub struct BtrfsImage {
    pub bytes: Vec<u8>,
    files: Vec<BFile>,
    next_ino: u64,
    next_node: u64,
    next_data: u64,
    generation: u64,
    dir_next: std::collections::HashMap<u64, u64>,
}

struct BFile {
    ino: u64,
    parent: u64,
    name: String,
    dir: bool,
    data: Vec<u8>,
    /// where the data was written (logical = physical); 0 for inline
    at: u64,
    deleted: bool,
    compressed: bool,
    /// the folder index this name was given when it was created; indexes only grow
    index: u64,
}

const B_NODE: usize = 16384;
const B_CHUNK_AT: u64 = 0x10_0000;
const B_CHUNK_LEN: u64 = 0x60_0000;
const B_FSID: [u8; 16] = *b"totality-test-fs";
pub const BTRFS_SIZE: usize = 8 << 20;

fn put64le(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

fn bkey(o: u64, t: u8, off: u64) -> [u8; 17] {
    let mut k = [0u8; 17];
    k[..8].copy_from_slice(&o.to_le_bytes());
    k[8] = t;
    k[9..].copy_from_slice(&off.to_le_bytes());
    k
}

impl Default for BtrfsImage {
    fn default() -> Self {
        Self::new()
    }
}

impl BtrfsImage {
    pub fn new() -> BtrfsImage {
        let mut im = BtrfsImage { bytes: vec![0u8; BTRFS_SIZE], files: Vec::new(), next_ino: 257, next_node: B_CHUNK_AT + 2 * B_NODE as u64, next_data: B_CHUNK_AT + 0x10_0000, generation: 5, dir_next: Default::default() };
        // the chunk, in the superblock and in the chunk tree (a leaf at the start of the chunk)
        let mut chunk = vec![0u8; 80];
        put64le(&mut chunk, 0, B_CHUNK_LEN);
        put64le(&mut chunk, 16, 65536);
        put64le(&mut chunk, 24, 1 | 2 | 4);
        chunk[32..36].copy_from_slice(&4096u32.to_le_bytes());
        chunk[36..40].copy_from_slice(&4096u32.to_le_bytes());
        chunk[40..44].copy_from_slice(&4096u32.to_le_bytes());
        chunk[44..46].copy_from_slice(&1u16.to_le_bytes());
        put64le(&mut chunk, 48, 1); // device id
        put64le(&mut chunk, 56, B_CHUNK_AT);
        let key = bkey(256, 228, B_CHUNK_AT);
        let leaf = Self::leaf(B_CHUNK_AT, 1, 3, &[(key, chunk.clone())]);
        im.bytes[B_CHUNK_AT as usize..B_CHUNK_AT as usize + B_NODE].copy_from_slice(&leaf);
        let sb = 0x10000;
        im.bytes[sb + 0x20..sb + 0x30].copy_from_slice(&B_FSID);
        put64le(&mut im.bytes, sb + 0x30, 0x10000);
        im.bytes[sb + 0x40..sb + 0x48].copy_from_slice(b"_BHRfS_M");
        put64le(&mut im.bytes, sb + 0x58, B_CHUNK_AT);
        put64le(&mut im.bytes, sb + 0x70, BTRFS_SIZE as u64);
        put64le(&mut im.bytes, sb + 0x88, 1);
        im.bytes[sb + 0x90..sb + 0x94].copy_from_slice(&4096u32.to_le_bytes());
        im.bytes[sb + 0x94..sb + 0x98].copy_from_slice(&(B_NODE as u32).to_le_bytes());
        im.bytes[sb + 0x98..sb + 0x9C].copy_from_slice(&(B_NODE as u32).to_le_bytes());
        im.bytes[sb + 0xA0..sb + 0xA4].copy_from_slice(&97u32.to_le_bytes());
        put64le(&mut im.bytes, sb + 0xC9, 1); // device id
        im.bytes[sb + 0x32B..sb + 0x32B + 17].copy_from_slice(&key);
        im.bytes[sb + 0x32B + 17..sb + 0x32B + 97].copy_from_slice(&chunk);
        im
    }

    fn leaf(logical: u64, generation: u64, owner: u64, items: &[([u8; 17], Vec<u8>)]) -> Vec<u8> {
        let mut n = vec![0u8; B_NODE];
        n[0x20..0x30].copy_from_slice(&B_FSID);
        put64le(&mut n, 0x30, logical);
        put64le(&mut n, 0x50, generation);
        put64le(&mut n, 0x58, owner);
        n[0x60..0x64].copy_from_slice(&(items.len() as u32).to_le_bytes());
        let mut items: Vec<&([u8; 17], Vec<u8>)> = items.iter().collect();
        items.sort_by_key(|i| (u64::from_le_bytes(i.0[..8].try_into().unwrap()), i.0[8], u64::from_le_bytes(i.0[9..].try_into().unwrap())));
        let mut end = B_NODE - HEADER_B;
        for (i, (k, d)) in items.iter().enumerate() {
            end -= d.len();
            let a = HEADER_B + i * 25;
            n[a..a + 17].copy_from_slice(k);
            n[a + 17..a + 21].copy_from_slice(&(end as u32).to_le_bytes());
            n[a + 21..a + 25].copy_from_slice(&(d.len() as u32).to_le_bytes());
            n[HEADER_B + end..HEADER_B + end + d.len()].copy_from_slice(d);
        }
        assert!(HEADER_B + items.len() * 25 <= HEADER_B + end, "leaf is full");
        n
    }

    pub fn add_dir(&mut self, parent: u64, name: &str) -> u64 {
        self.add(parent, name, true, &[], false)
    }

    pub fn add_file(&mut self, parent: u64, name: &str, data: &[u8]) -> u64 {
        self.add(parent, name, false, data, false)
    }

    /// A file whose extent says it is compressed.
    pub fn add_compressed_file(&mut self, parent: u64, name: &str, data: &[u8]) -> u64 {
        self.add(parent, name, false, data, true)
    }

    fn add(&mut self, parent: u64, name: &str, dir: bool, data: &[u8], compressed: bool) -> u64 {
        let ino = self.next_ino;
        self.next_ino += 1;
        let mut at = 0;
        if !dir && data.len() > 2048 {
            at = self.next_data;
            self.bytes[at as usize..at as usize + data.len()].copy_from_slice(data);
            self.next_data += (data.len() as u64).div_ceil(4096) * 4096;
        }
        let index = *self.dir_next.entry(parent).and_modify(|i| *i += 1).or_insert(2);
        self.files.push(BFile { ino, parent, name: name.into(), dir, data: data.to_vec(), at, deleted: false, compressed, index });
        ino
    }

    pub fn delete(&mut self, ino: u64) {
        for f in self.files.iter_mut().filter(|f| f.ino == ino) {
            f.deleted = true;
        }
    }

    /// A new file written over the space a deleted file's data was in.
    pub fn add_file_over(&mut self, deleted: u64, parent: u64, name: &str, data: &[u8]) -> u64 {
        let at = self.files.iter().find(|f| f.ino == deleted).expect("a file").at;
        let ino = self.add(parent, name, false, &[], false);
        self.bytes[at as usize..at as usize + data.len()].copy_from_slice(data);
        let f = self.files.iter_mut().find(|f| f.ino == ino).unwrap();
        f.data = data.to_vec();
        f.at = at;
        ino
    }

    /// Writes the trees as they are now, in new places, and points the superblock at them.
    pub fn commit(&mut self) {
        self.generation += 1;
        let g = self.generation;
        let new_node = |im: &mut BtrfsImage| {
            let a = im.next_node;
            im.next_node += B_NODE as u64;
            a
        };
        // the file tree
        let mut items: Vec<([u8; 17], Vec<u8>)> = Vec::new();
        let inode = |size: u64, mode: u32| {
            let mut d = vec![0u8; 160];
            put64le(&mut d, 16, size);
            d[40..44].copy_from_slice(&1u32.to_le_bytes());
            d[52..56].copy_from_slice(&mode.to_le_bytes());
            put64le(&mut d, 136, 1_577_836_800);
            d
        };
        items.push((bkey(256, 1, 0), inode(0, 0x41ED)));
        let mut extent_items: Vec<([u8; 17], Vec<u8>)> = Vec::new();
        for f in self.files.iter().filter(|f| !f.deleted) {
            let ino = f.ino;
            items.push((bkey(ino, 1, 0), inode(f.data.len() as u64, if f.dir { 0x41ED } else { 0x81A4 })));
            let mut d = vec![0u8; 30 + f.name.len()];
            d[..17].copy_from_slice(&bkey(ino, 1, 0));
            d[27..29].copy_from_slice(&(f.name.len() as u16).to_le_bytes());
            d[29] = if f.dir { 2 } else { 1 };
            d[30..].copy_from_slice(f.name.as_bytes());
            items.push((bkey(f.parent, 96, f.index), d));
            if f.dir || f.data.is_empty() {
                continue;
            }
            let comp = f.compressed as u8;
            if f.at == 0 {
                let mut d = vec![0u8; 21 + f.data.len()];
                put64le(&mut d, 8, f.data.len() as u64);
                d[16] = comp;
                d.get_mut(21..).unwrap().copy_from_slice(&f.data);
                items.push((bkey(ino, 108, 0), d));
            } else {
                let len = (f.data.len() as u64).div_ceil(4096) * 4096;
                let mut d = vec![0u8; 53];
                put64le(&mut d, 8, f.data.len() as u64);
                d[16] = comp;
                d[20] = 1;
                put64le(&mut d, 21, f.at);
                put64le(&mut d, 29, len);
                put64le(&mut d, 45, len);
                items.push((bkey(ino, 108, 0), d));
                let mut e = vec![0u8; 24];
                put64le(&mut e, 0, 1);
                put64le(&mut e, 8, g);
                extent_items.push((bkey(f.at, 168, len), e));
            }
        }
        let fs_at = new_node(self);
        let fs = Self::leaf(fs_at, g, 5, &items);
        self.bytes[fs_at as usize..fs_at as usize + B_NODE].copy_from_slice(&fs);
        let ex_at = new_node(self);
        let ex = Self::leaf(ex_at, g, 2, &extent_items);
        self.bytes[ex_at as usize..ex_at as usize + B_NODE].copy_from_slice(&ex);
        // the root tree names both
        let root_item = |bytenr: u64| {
            let mut d = vec![0u8; 439];
            put64le(&mut d, 160, g);
            put64le(&mut d, 168, 256);
            put64le(&mut d, 176, bytenr);
            d
        };
        let rt_at = new_node(self);
        let rt = Self::leaf(rt_at, g, 1, &[(bkey(5, 132, 0), root_item(fs_at)), (bkey(2, 132, 0), root_item(ex_at))]);
        self.bytes[rt_at as usize..rt_at as usize + B_NODE].copy_from_slice(&rt);
        put64le(&mut self.bytes, 0x10000 + 0x50, rt_at);
        put64le(&mut self.bytes, 0x10000 + 0x48, g);
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

const HEADER_B: usize = 101;

/// A PNG of exactly `size` bytes whose structure and checksums are right (one IDAT chunk of filler), so a scan can tell it is whole.
pub fn png(size: usize, seed: u8) -> Vec<u8> {
    use crate::verify::crc32;
    let chunk = |ty: &[u8; 4], data: &[u8]| {
        let mut body = ty.to_vec();
        body.extend_from_slice(data);
        let mut c = (data.len() as u32).to_be_bytes().to_vec();
        c.extend_from_slice(&body);
        c.extend_from_slice(&crc32(&body).to_be_bytes());
        c
    };
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    out.extend(chunk(b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]));
    assert!(size >= out.len() + 24, "a PNG needs at least {} bytes", out.len() + 24);
    let pad = size - out.len() - 24;
    out.extend(chunk(b"IDAT", &(0..pad).map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed) | 1).collect::<Vec<u8>>()));
    out.extend(chunk(b"IEND", &[]));
    out
}

/// A small UDF volume: 2048-byte blocks, a physical partition from sector 288, a space bitmap, folders of one block each. `delete` can leave the
/// file's entry alone (as some programs do) or zero the folder entry's pointer (as others do).
pub struct UdfImage {
    pub bytes: Vec<u8>,
    next_block: u64,
    /// per folder (by the block of its file entry): the folder entries as bytes
    dirs: std::collections::BTreeMap<u64, Vec<Vec<u8>>>,
    /// blocks in use, as bits (1 = in use)
    used: Vec<bool>,
}

const U_BS: usize = 2048;
const U_PART: u64 = 288;
const U_BLOCKS: u64 = 160;
const U_BITMAP: u64 = 3;

fn utag(b: &mut [u8], id: u16, loc: u32) {
    b[0..2].copy_from_slice(&id.to_le_bytes());
    b[2..4].copy_from_slice(&2u16.to_le_bytes());
    b[6..8].copy_from_slice(&1u16.to_le_bytes());
    b[12..16].copy_from_slice(&loc.to_le_bytes());
    b[4] = b[..16].iter().enumerate().filter(|&(i, _)| i != 4).fold(0u8, |s, (_, &x)| s.wrapping_add(x));
}

impl Default for UdfImage {
    fn default() -> Self {
        Self::new()
    }
}

impl UdfImage {
    pub fn new() -> UdfImage {
        let mut im = UdfImage { bytes: vec![0u8; ((U_PART + U_BLOCKS + 300) as usize) * U_BS], next_block: 4, dirs: Default::default(), used: vec![true; U_BLOCKS as usize] };
        // the anchor at sector 256 points at the descriptors at sector 32
        let a = 256 * U_BS;
        utag(&mut im.bytes[a..a + 512], 2, 256);
        im.bytes[a + 16..a + 20].copy_from_slice(&(3 * U_BS as u32).to_le_bytes());
        im.bytes[a + 20..a + 24].copy_from_slice(&32u32.to_le_bytes());
        // the partition descriptor
        let p = 32 * U_BS;
        utag(&mut im.bytes[p..p + 512], 5, 32);
        im.bytes[p + 22..p + 24].copy_from_slice(&0u16.to_le_bytes());
        im.bytes[p + 188..p + 192].copy_from_slice(&(U_PART as u32).to_le_bytes());
        im.bytes[p + 192..p + 196].copy_from_slice(&(U_BLOCKS as u32).to_le_bytes());
        // its header: the unallocated space bitmap is at partition block 3
        im.bytes[p + 184 + 8..p + 184 + 12].copy_from_slice(&(24u32 + (U_BLOCKS as u32).div_ceil(8)).to_le_bytes());
        im.bytes[p + 184 + 12..p + 184 + 16].copy_from_slice(&(U_BITMAP as u32).to_le_bytes());
        // the logical volume descriptor: block size, the file set descriptor at partition block 0, one physical partition map
        let l = 33 * U_BS;
        utag(&mut im.bytes[l..l + 512], 6, 33);
        im.bytes[l + 212..l + 216].copy_from_slice(&(U_BS as u32).to_le_bytes());
        im.bytes[l + 248..l + 252].copy_from_slice(&(U_BS as u32).to_le_bytes());
        im.bytes[l + 252..l + 256].copy_from_slice(&0u32.to_le_bytes());
        im.bytes[l + 264..l + 268].copy_from_slice(&6u32.to_le_bytes());
        im.bytes[l + 268..l + 272].copy_from_slice(&1u32.to_le_bytes());
        im.bytes[l + 440] = 1;
        im.bytes[l + 441] = 6;
        let t = 34 * U_BS;
        utag(&mut im.bytes[t..t + 512], 8, 34);
        // the file set descriptor names the root folder's entry at block 1
        let f = Self::at(0);
        utag(&mut im.bytes[f..f + 512], 256, 0);
        im.bytes[f + 404..f + 408].copy_from_slice(&1u32.to_le_bytes());
        // blocks 0 to 3 are taken (file set, root entry, root folder, bitmap)
        im.next_block = 4;
        let root_data = im.alloc(1); // block 4 holds the root folder's entries
        im.write_fe(1, 4, 0, &[(root_data, U_BS as u64)], &[], 0);
        im.dirs.insert(1, Vec::new());
        im
    }

    fn at(block: u64) -> usize {
        (U_PART + block) as usize * U_BS
    }

    pub fn alloc(&mut self, n: u64) -> u64 {
        let b = self.next_block;
        self.next_block += n;
        assert!(self.next_block <= U_BLOCKS, "the test volume is full");
        b
    }

    /// A file entry at `block`: `extents` are (first block, bytes), or `inline` data when there are none.
    fn write_fe(&mut self, block: u64, file_type: u8, size: u64, extents: &[(u64, u64)], inline: &[u8], _x: u8) {
        let o = Self::at(block);
        self.bytes[o..o + U_BS].fill(0);
        utag(&mut self.bytes[o..o + 512], 261, block as u32);
        self.bytes[o + 27] = file_type;
        let alloc: u16 = if extents.is_empty() { 3 } else { 0 };
        self.bytes[o + 34..o + 36].copy_from_slice(&alloc.to_le_bytes());
        self.bytes[o + 56..o + 64].copy_from_slice(&size.to_le_bytes());
        // 2025-06-15 12:00:00
        self.bytes[o + 84..o + 86].copy_from_slice(&0x1000u16.to_le_bytes());
        self.bytes[o + 86..o + 88].copy_from_slice(&2025i16.to_le_bytes());
        self.bytes[o + 88..o + 92].copy_from_slice(&[6, 15, 12, 0]);
        let ads: Vec<u8> = if extents.is_empty() { inline.to_vec() } else { extents.iter().flat_map(|&(b, len)| [(len as u32).to_le_bytes(), (b as u32).to_le_bytes()].concat()).collect() };
        self.bytes[o + 172..o + 176].copy_from_slice(&(ads.len() as u32).to_le_bytes());
        self.bytes[o + 176..o + 176 + ads.len()].copy_from_slice(&ads);
    }

    fn fid(name: &str, dir: bool, deleted: bool, icb: u64, icb_len: u32) -> Vec<u8> {
        let mut n = vec![8u8];
        n.extend_from_slice(name.as_bytes());
        let total = (38 + n.len() + 3) & !3;
        let mut f = vec![0u8; total];
        utag(&mut f, 257, 0);
        f[16..18].copy_from_slice(&1u16.to_le_bytes());
        f[18] = if dir { 2 } else { 0 } | if deleted { 4 } else { 0 };
        f[19] = n.len() as u8;
        f[20..24].copy_from_slice(&icb_len.to_le_bytes());
        f[24..28].copy_from_slice(&(icb as u32).to_le_bytes());
        f[38..38 + n.len()].copy_from_slice(&n);
        // the tag's checksum was made before the body was filled in: it covers only the first 16 bytes, which did not change
        f
    }

    fn link(&mut self, parent: u64, name: &str, dir: bool, block: u64) {
        let f = Self::fid(name, dir, false, block, U_BS as u32);
        self.dirs.get_mut(&parent).expect("a folder").push(f);
    }

    pub fn add_dir(&mut self, parent: u64, name: &str) -> u64 {
        let fe = self.alloc(1);
        let data = self.alloc(1);
        self.write_fe(fe, 4, U_BS as u64, &[(data, U_BS as u64)], &[], 0);
        self.dirs.insert(fe, Vec::new());
        self.link(parent, name, true, fe);
        fe
    }

    /// A file: inline in its entry when small, else in blocks one after another. Returns the block of its entry.
    pub fn add_file(&mut self, parent: u64, name: &str, data: &[u8]) -> u64 {
        let fe = self.alloc(1);
        if data.len() <= 1200 {
            self.write_fe(fe, 5, data.len() as u64, &[], data, 0);
        } else {
            let n = (data.len() as u64).div_ceil(U_BS as u64);
            let first = self.alloc(n);
            self.bytes[Self::at(first)..][..data.len()].copy_from_slice(data);
            self.write_fe(fe, 5, data.len() as u64, &[(first, data.len() as u64)], &[], 0);
        }
        self.link(parent, name, false, fe);
        fe
    }

    /// A file entry that no folder lists.
    pub fn add_orphan(&mut self, data: &[u8]) -> u64 {
        let fe = self.alloc(1);
        let n = (data.len() as u64).div_ceil(U_BS as u64);
        let first = self.alloc(n);
        self.bytes[Self::at(first)..][..data.len()].copy_from_slice(data);
        self.write_fe(fe, 5, data.len() as u64, &[(first, data.len() as u64)], &[], 0);
        fe
    }

    /// Deletes: the folder entry gets the deleted flag, the file's blocks are freed, and with `zero_pointer` the entry's pointer to the file is cleared.
    pub fn delete(&mut self, parent: u64, name: &str, zero_pointer: bool) {
        let entries = self.dirs.get_mut(&parent).expect("a folder");
        let i = entries.iter().position(|f| f[38 + 1..38 + f[19] as usize] == *name.as_bytes()).expect("an entry of that name");
        let icb = u32::from_le_bytes(entries[i][24..28].try_into().unwrap()) as u64;
        entries[i][18] |= 4;
        if zero_pointer {
            entries[i][20..28].fill(0);
        }
        // free the file's blocks (the entry's and its data's)
        let fe = Self::at(icb);
        let (flags, l_ad) = (u16::from_le_bytes([self.bytes[fe + 34], self.bytes[fe + 35]]), u32::from_le_bytes(self.bytes[fe + 172..fe + 176].try_into().unwrap()) as usize);
        self.used[icb as usize] = false;
        if flags & 7 == 0 {
            for ad in self.bytes[fe + 176..fe + 176 + l_ad].chunks(8).map(|c| (u32::from_le_bytes(c[..4].try_into().unwrap()) as u64, u32::from_le_bytes(c[4..8].try_into().unwrap()) as u64)) {
                for b in ad.1..ad.1 + ad.0.div_ceil(U_BS as u64) {
                    self.used[b as usize] = false;
                }
            }
        }
    }

    /// Marks blocks as in use again, as a new file would.
    pub fn reuse(&mut self, first: u64, n: u64) {
        for b in first..first + n {
            self.used[b as usize] = true;
        }
    }

    /// The first block of a file's data, from its entry.
    pub fn data_block(&self, fe: u64) -> u64 {
        let o = Self::at(fe);
        u32::from_le_bytes(self.bytes[o + 180..o + 184].try_into().unwrap()) as u64
    }

    pub fn finish(mut self) -> Vec<u8> {
        // the folders' entries
        for (fe, entries) in std::mem::take(&mut self.dirs) {
            let o = Self::at(fe);
            let data_block = u32::from_le_bytes(self.bytes[o + 180..o + 184].try_into().unwrap()) as u64;
            let mut body: Vec<u8> = entries.concat();
            // the first entry of a folder is the parent
            let mut parent = Self::fid("", true, false, 1, U_BS as u32);
            parent[18] = 0x0A;
            parent[19] = 0;
            let mut all = parent[..40.min(parent.len())].to_vec();
            all.truncate(40);
            body.splice(0..0, all);
            assert!(body.len() <= U_BS, "a folder of the test volume is one block");
            let d = Self::at(data_block);
            self.bytes[d..d + U_BS].fill(0);
            self.bytes[d..d + body.len()].copy_from_slice(&body);
            self.bytes[o + 56..o + 64].copy_from_slice(&(body.len() as u64).to_le_bytes());
            self.bytes[o + 176..o + 180].copy_from_slice(&(body.len() as u32).to_le_bytes());
        }
        // blocks never handed out are free; the space bitmap
        for b in self.next_block..U_BLOCKS {
            self.used[b as usize] = false;
        }
        let o = Self::at(U_BITMAP);
        utag(&mut self.bytes[o..o + 512], 264, U_BITMAP as u32);
        self.bytes[o + 16..o + 20].copy_from_slice(&(U_BLOCKS as u32).to_le_bytes());
        self.bytes[o + 20..o + 24].copy_from_slice(&(U_BLOCKS.div_ceil(8) as u32).to_le_bytes());
        for (b, &u) in self.used.iter().enumerate() {
            if !u {
                self.bytes[o + 24 + b / 8] |= 1 << (b % 8);
            }
        }
        self.bytes
    }
}
