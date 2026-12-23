//! NTFS: lists the files of the master file table, deleted ones included, rates them against the cluster bitmap and
//! copies them out. Read-only.
mod deep;
use crate::carve::CarveMap;
use crate::source::Source;
use crate::{create_new, Data, Found, Rating, Report, Run, Scan};
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::Path;

const ROOT: u64 = 5;
const BITMAP_RECORD: u64 = 6;
const FILE_NAME: u32 = 0x30;
const STANDARD_INFO: u32 = 0x10;
const ATTR_LIST: u32 = 0x20;
const DATA: u32 = 0x80;
const END: u32 = 0xFFFF_FFFF;
const CHUNK: u64 = 1 << 20;

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

fn u16_at(b: &[u8], o: usize) -> io::Result<u16> {
    b.get(o..o + 2).map(|x| u16::from_le_bytes(x.try_into().unwrap())).ok_or_else(|| bad("field past the end of a record"))
}
fn u32_at(b: &[u8], o: usize) -> io::Result<u32> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap())).ok_or_else(|| bad("field past the end of a record"))
}
fn u64_at(b: &[u8], o: usize) -> io::Result<u64> {
    b.get(o..o + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap())).ok_or_else(|| bad("field past the end of a record"))
}

/// Undoes the update sequence: the last two bytes of every 512-byte block were replaced by a check value.
fn unfix(rec: &mut [u8]) -> io::Result<()> {
    let off = u16_at(rec, 4)? as usize;
    let count = u16_at(rec, 6)? as usize;
    if count < 2 || off + count * 2 > rec.len() || (count - 1) * 512 > rec.len() {
        return Err(bad("bad update sequence"));
    }
    let usn = [rec[off], rec[off + 1]];
    for i in 1..count {
        let end = i * 512;
        if rec[end - 2..end] != usn {
            return Err(bad("update sequence mismatch (torn or overwritten record)"));
        }
        rec[end - 2] = rec[off + i * 2];
        rec[end - 1] = rec[off + i * 2 + 1];
    }
    Ok(())
}

/// Like [`unfix`], but a record whose check values do not match is still put back together from its update sequence
/// array, as long as the array itself is sane. Returns whether the check values matched. A record read this way may
/// be torn, so what comes of it is never rated better than `Likely`.
fn unfix_lenient(rec: &mut [u8]) -> io::Result<bool> {
    let off = u16_at(rec, 4)? as usize;
    let count = u16_at(rec, 6)? as usize;
    if count < 2 || off + count * 2 > rec.len() || (count - 1) * 512 > rec.len() {
        return Err(bad("bad update sequence"));
    }
    let usn = [rec[off], rec[off + 1]];
    let mut clean = true;
    for i in 1..count {
        let end = i * 512;
        clean &= rec[end - 2..end] == usn;
        rec[end - 2] = rec[off + i * 2];
        rec[end - 1] = rec[off + i * 2 + 1];
    }
    Ok(clean)
}

fn parse_runs(b: &[u8], start_vcn: u64, total_clusters: u64) -> io::Result<Vec<Run>> {
    let mut runs = Vec::new();
    let (mut pos, mut vcn, mut lcn) = (0usize, start_vcn, 0i64);
    while pos < b.len() && b[pos] != 0 {
        let (ls, os) = ((b[pos] & 0xF) as usize, (b[pos] >> 4) as usize);
        pos += 1;
        if ls == 0 || ls > 8 || os > 8 || pos + ls + os > b.len() {
            return Err(bad("bad data run"));
        }
        let mut len = 0u64;
        for i in 0..ls {
            len |= (b[pos + i] as u64) << (8 * i);
        }
        pos += ls;
        if len == 0 || len > total_clusters {
            return Err(bad("data run longer than the volume"));
        }
        if os == 0 {
            runs.push(Run { vcn, lcn: None, len });
        } else {
            let mut off = 0i64;
            for i in 0..os {
                off |= (b[pos + i] as i64) << (8 * i);
            }
            if b[pos + os - 1] & 0x80 != 0 && os < 8 {
                off |= -1i64 << (8 * os);
            }
            lcn = lcn.checked_add(off).ok_or_else(|| bad("data run offset overflow"))?;
            if lcn < 0 || (lcn as u64).checked_add(len).is_none_or(|e| e > total_clusters) {
                return Err(bad("data run outside the volume"));
            }
            runs.push(Run { vcn, lcn: Some(lcn as u64), len });
        }
        pos += os;
        vcn += len;
    }
    Ok(runs)
}

struct Attr<'a> {
    ty: u32,
    nonres: bool,
    name_len: u8,
    flags: u16,
    raw: &'a [u8],
}

fn attrs(rec: &[u8]) -> Vec<Attr<'_>> {
    let mut out = Vec::new();
    let first = u16_at(rec, 0x14).unwrap_or(0) as usize;
    let used = (u32_at(rec, 0x18).unwrap_or(0) as usize).min(rec.len());
    let mut off = first;
    while off + 16 <= used {
        let ty = u32_at(rec, off).unwrap_or(END);
        if ty == END {
            break;
        }
        let len = u32_at(rec, off + 4).unwrap_or(0) as usize;
        if len < 16 || off + len > rec.len() {
            break;
        }
        let raw = &rec[off..off + len];
        out.push(Attr { ty, nonres: raw[8] != 0, name_len: raw[9], flags: u16_at(raw, 0xC).unwrap_or(0), raw });
        off += len;
    }
    out
}

fn filetime_to_unix(t: u64) -> i64 {
    if t == 0 {
        0
    } else {
        (t / 10_000_000) as i64 - 11_644_473_600
    }
}

/// One file record, cleaned up.
struct Parsed {
    number: u64,
    seq: u16,
    /// log sequence number: of two copies of one record, the one with the larger value is the newer
    lsn: u64,
    /// found by the whole-volume search, not in the table the volume uses now
    stray: bool,
    /// the record failed its check values and was read anyway
    repaired: bool,
    /// an image of the record found inside the file system's log, not in the file table or in free space
    from_log: bool,
    in_use: bool,
    is_dir: bool,
    /// non-zero in a record that continues another one; such records carry no name of their own
    base: u64,
    name: Option<(u64, u16, String)>,
    /// some of the file's attributes live in other records (see `complete`)
    has_list: bool,
    size: u64,
    mtime: i64,
    data: Data,
    note: String,
    /// named data streams (alternate data streams): name, data, size; read only when the scan was asked for them
    streams: Vec<(String, Data, u64)>,
}

pub struct Ntfs<S: Source> {
    src: S,
    cluster: u64,
    record_size: usize,
    total_clusters: u64,
    mft_runs: Vec<Run>,
    mft_len: u64,
    /// which records the file table says are in use (empty when it could not be read)
    mft_bitmap: Vec<u8>,
    /// where the whole-volume search saves its progress, and how often (see `set_checkpoint`)
    checkpoint: Option<(std::path::PathBuf, std::time::Duration)>,
    /// also list the alternate data streams of files (`file.txt:stream`)
    streams: bool,
}

impl<S: Source> Ntfs<S> {
    pub fn open(mut src: S) -> io::Result<Ntfs<S>> {
        let mut boot = [0u8; 512];
        src.read_at(0, &mut boot)?;
        let is_boot = |b: &[u8; 512]| &b[3..11] == b"NTFS    " && b[510] == 0x55 && b[511] == 0xAA;
        if !is_boot(&boot) {
            // the volume keeps a copy of its boot sector in its last sector
            let mut copy = [0u8; 512];
            if src.len() >= 1024 && src.read_at(src.len() - 512, &mut copy).is_ok() && is_boot(&copy) {
                boot = copy;
            } else {
                return Err(bad("not an NTFS volume (no NTFS boot sector)"));
            }
        }
        let bps = u16_at(&boot, 0x0B)? as u64;
        let spc = match boot[0x0D] {
            0 => return Err(bad("bad sectors per cluster")),
            n if n > 0x80 => 1u64 << (256 - n as u32),
            n => n as u64,
        };
        if !bps.is_power_of_two() || !(512..=4096).contains(&bps) {
            return Err(bad("bad bytes per sector"));
        }
        let cluster = bps * spc;
        let total_clusters = u64_at(&boot, 0x28)? / spc;
        let mft_lcn = u64_at(&boot, 0x30)?;
        let record_size = match boot[0x40] as i8 {
            n if n < 0 => 1usize << (-(n as i32)) as u32,
            n => n as usize * cluster as usize,
        };
        if !(1024..=65536).contains(&record_size) || total_clusters == 0 || mft_lcn >= total_clusters {
            return Err(bad("bad NTFS boot sector values"));
        }
        let mut vol = Ntfs { src, cluster, record_size, total_clusters, mft_runs: Vec::new(), mft_len: 0, mft_bitmap: Vec::new(), checkpoint: None, streams: false };
        // record 0 describes the file table itself
        let mut rec = vec![0u8; record_size];
        vol.src.read_at(mft_lcn * cluster, &mut rec)?;
        if &rec[..4] != b"FILE" {
            return Err(bad("the first file record is not a FILE record (the table start is damaged)"));
        }
        unfix(&mut rec)?;
        let a = attrs(&rec);
        let data = a.iter().find(|a| a.ty == DATA && a.name_len == 0 && a.nonres).ok_or_else(|| bad("the file table has no data attribute"))?;
        let runs_off = u16_at(data.raw, 0x20)? as usize;
        vol.mft_len = u64_at(data.raw, 0x30)?;
        vol.mft_runs = parse_runs(data.raw.get(runs_off..).ok_or_else(|| bad("bad run offset"))?, u64_at(data.raw, 0x10)?, total_clusters)?;
        // The table's own bitmap says which records are in use. After a quick format the old records stay in the table
        // area with their "in use" flag set, but the new bitmap does not list them.
        if let Some(bm) = a.iter().find(|a| a.ty == 0xB0 && a.name_len == 0) {
            if !bm.nonres {
                let (len, off) = (u32_at(bm.raw, 0x10)? as usize, u16_at(bm.raw, 0x14)? as usize);
                vol.mft_bitmap = bm.raw.get(off..off + len).unwrap_or(&[]).to_vec();
            } else if let Ok(runs) = parse_runs(bm.raw.get(u16_at(bm.raw, 0x20)? as usize..).unwrap_or(&[]), u64_at(bm.raw, 0x10)?, total_clusters) {
                let size = u64_at(bm.raw, 0x30)?.min(1 << 28) as usize;
                let mut v = vec![0u8; size];
                if vol.read_runs(&runs, 0, &mut v).is_ok() {
                    vol.mft_bitmap = v;
                }
            }
        }
        Ok(vol)
    }

    /// Which clusters are in use, for the signature search.
    pub fn carve_map(&mut self) -> io::Result<CarveMap> {
        let used = self.bitmap()?;
        Ok(CarveMap { start: 0, cluster: self.cluster, count: self.total_clusters, used })
    }

    /// List the alternate data streams of files too, as `file.txt:stream`. Off by default: nearly every downloaded file has a tiny `Zone.Identifier` one.
    pub fn set_streams(&mut self, on: bool) {
        self.streams = on;
    }

    pub fn source(&mut self) -> &mut S {
        &mut self.src
    }

    /// Cluster `c` lies at byte `base + c * unit` of the volume.
    pub(crate) fn geometry(&self) -> (u64, i64) {
        (self.cluster, 0)
    }

    pub fn cluster_size(&self) -> u64 {
        self.cluster
    }

    fn read_runs(&mut self, runs: &[Run], off: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0usize;
        while done < buf.len() {
            let pos = off + done as u64;
            let vcn = pos / self.cluster;
            let run = runs.iter().find(|r| vcn >= r.vcn && vcn < r.vcn + r.len).ok_or_else(|| bad("read past the data runs"))?;
            let inside = pos - run.vcn * self.cluster;
            let left = (run.len * self.cluster - inside) as usize;
            let n = left.min(buf.len() - done);
            match run.lcn {
                Some(lcn) => self.src.read_at(lcn * self.cluster + inside, &mut buf[done..done + n])?,
                None => buf[done..done + n].fill(0),
            }
            done += n;
        }
        Ok(())
    }

    fn read_record(&mut self, number: u64) -> io::Result<Vec<u8>> {
        let mut rec = vec![0u8; self.record_size];
        let runs = self.mft_runs.clone();
        self.read_runs(&runs, number * self.record_size as u64, &mut rec)?;
        Ok(rec)
    }

    fn parse(&self, number: u64, rec: &[u8]) -> io::Result<Parsed> {
        let flags = u16_at(rec, 0x16)?;
        let seq = u16_at(rec, 0x10)?;
        let base = u64_at(rec, 0x20)? & 0x0000_FFFF_FFFF_FFFF;
        let mut name: Option<(u8, u64, u16, String)> = None;
        let (mut mtime, mut size) = (0i64, 0u64);
        let mut data = Data::None;
        let mut note = String::new();
        let mut streams: Vec<(String, Data, u64)> = Vec::new();
        let list = attrs(rec);
        let has_list = list.iter().any(|a| a.ty == ATTR_LIST);
        for a in &list {
            match a.ty {
                STANDARD_INFO if !a.nonres => {
                    let v = u32_at(a.raw, 0x14)? as usize;
                    mtime = filetime_to_unix(u64_at(a.raw, v + 8).unwrap_or(0));
                }
                FILE_NAME if !a.nonres => {
                    let v = u16_at(a.raw, 0x14)? as usize;
                    let parent = u64_at(a.raw, v)?;
                    let ns = *a.raw.get(v + 0x41).ok_or_else(|| bad("short name"))?;
                    let len = *a.raw.get(v + 0x40).ok_or_else(|| bad("short name"))? as usize;
                    let units: Vec<u16> = (0..len).map(|i| u16_at(a.raw, v + 0x42 + i * 2)).collect::<io::Result<_>>()?;
                    let text = String::from_utf16_lossy(&units);
                    let rank = |ns: u8| match ns {
                        1 | 3 => 0,
                        0 => 1,
                        _ => 2,
                    };
                    if name.as_ref().is_none_or(|n| rank(ns) < rank(n.0)) {
                        name = Some((ns, parent & 0x0000_FFFF_FFFF_FFFF, (parent >> 48) as u16, text));
                    }
                }
                DATA if a.name_len != 0 => {
                    let off = u16_at(a.raw, 0x0A)? as usize;
                    let units: Vec<u16> = (0..a.name_len as usize).map(|i| u16_at(a.raw, off + i * 2)).collect::<io::Result<_>>()?;
                    let name = String::from_utf16_lossy(&units);
                    if a.nonres {
                        if a.flags & 0x4001 != 0 {
                            streams.push((name, Data::Unsupported("a compressed or encrypted stream"), u64_at(a.raw, 0x30)?));
                        } else {
                            let first = u16_at(a.raw, 0x20)? as usize;
                            let d = match parse_runs(a.raw.get(first..).unwrap_or(&[]), u64_at(a.raw, 0x10)?, self.total_clusters) {
                                Ok(runs) => Data::Runs(runs),
                                Err(_) => Data::Unsupported("damaged list of data runs"),
                            };
                            streams.push((name, d, u64_at(a.raw, 0x30)?));
                        }
                    } else {
                        let (len, voff) = (u32_at(a.raw, 0x10)? as usize, u16_at(a.raw, 0x14)? as usize);
                        if let Some(b) = a.raw.get(voff..voff + len) {
                            streams.push((name, Data::Resident(b.to_vec()), len as u64));
                        }
                    }
                }
                DATA if a.name_len == 0 && !matches!(data, Data::Unsupported(_)) => {
                    if a.nonres {
                        if a.flags & 0x4000 != 0 {
                            data = Data::Unsupported("encrypted");
                        } else if a.flags & 0x0001 != 0 {
                            // compressed: the compression unit is 2^n clusters, n at 0x22; the size stored on disk is at 0x40
                            let unit_log = u16_at(a.raw, 0x22)?;
                            size = u64_at(a.raw, 0x30)?;
                            let off = u16_at(a.raw, 0x20)? as usize;
                            match parse_runs(a.raw.get(off..).unwrap_or(&[]), u64_at(a.raw, 0x10)?, self.total_clusters) {
                                Ok(runs) if (1..=12).contains(&unit_log) => {
                                    data = Data::Compressed { runs, unit: 1 << unit_log };
                                    note = format!("compressed by NTFS: {} bytes of data stored in {} bytes", size, u64_at(a.raw, 0x40).unwrap_or(0));
                                }
                                Ok(_) => data = Data::Unsupported("a compressed file with a damaged compression unit size"),
                                Err(e) => {
                                    data = Data::Unsupported("damaged list of data runs");
                                    note = e.to_string();
                                }
                            }
                        } else {
                            size = u64_at(a.raw, 0x30)?;
                            let off = u16_at(a.raw, 0x20)? as usize;
                            match parse_runs(a.raw.get(off..).unwrap_or(&[]), u64_at(a.raw, 0x10)?, self.total_clusters) {
                                Ok(runs) => data = Data::Runs(runs),
                                Err(e) => {
                                    data = Data::Unsupported("damaged list of data runs");
                                    note = e.to_string();
                                }
                            }
                        }
                    } else {
                        let len = u32_at(a.raw, 0x10)? as usize;
                        let off = u16_at(a.raw, 0x14)? as usize;
                        let bytes = a.raw.get(off..off + len).ok_or_else(|| bad("resident data past the attribute"))?;
                        size = len as u64;
                        data = Data::Resident(bytes.to_vec());
                    }
                }
                _ => {}
            }
        }
        Ok(Parsed { number, seq, lsn: u64_at(rec, 8)?, stray: false, repaired: false, from_log: false, in_use: flags & 1 != 0, is_dir: flags & 2 != 0, base, name: name.map(|n| (n.1, n.2, n.3)), has_list, size, mtime, data, note, streams })
    }

    /// The cluster bitmap: bit set means in use.
    fn bitmap(&mut self) -> io::Result<Vec<u8>> {
        let mut rec = self.read_record(BITMAP_RECORD)?;
        if &rec[..4] != b"FILE" {
            return Err(bad("the bitmap record is damaged"));
        }
        unfix(&mut rec)?;
        let a = attrs(&rec);
        let data = a.iter().find(|a| a.ty == DATA && a.name_len == 0 && a.nonres).ok_or_else(|| bad("the bitmap has no data attribute"))?;
        let size = u64_at(data.raw, 0x30)?;
        let off = u16_at(data.raw, 0x20)? as usize;
        let runs = parse_runs(data.raw.get(off..).unwrap_or(&[]), u64_at(data.raw, 0x10)?, self.total_clusters)?;
        let mut bm = vec![0u8; size as usize];
        self.read_runs(&runs, 0, &mut bm)?;
        Ok(bm)
    }

    /// Reads the file table the volume uses now.
    pub fn scan(&mut self) -> io::Result<Scan> {
        let (parsed, records, damaged) = self.collect()?;
        self.finish(parsed, records, damaged, Vec::new())
    }

    /// A file with very many pieces keeps part of its run list in other records, named by its attribute list. Reads those and
    /// joins the runs; when they do not add up to the file's size the file is marked unsupported rather than guessed.
    fn complete(&mut self, p: &mut Parsed, rec: &[u8]) {
        let list = attrs(rec);
        let Some(al) = list.iter().find(|a| a.ty == ATTR_LIST) else { return };
        if matches!(p.data, Data::Compressed { .. }) {
            p.data = Data::Unsupported("a compressed file whose run list is split over several records");
            return;
        }
        let bytes: io::Result<Vec<u8>> = if !al.nonres {
            (|| {
                let (len, off) = (u32_at(al.raw, 0x10)? as usize, u16_at(al.raw, 0x14)? as usize);
                Ok(al.raw.get(off..off + len).ok_or_else(|| bad("attribute list outside its attribute"))?.to_vec())
            })()
        } else {
            (|| {
                let runs = parse_runs(al.raw.get(u16_at(al.raw, 0x20)? as usize..).unwrap_or(&[]), u64_at(al.raw, 0x10)?, self.total_clusters)?;
                let mut v = vec![0u8; u64_at(al.raw, 0x30)?.min(1 << 24) as usize];
                self.read_runs(&runs, 0, &mut v)?;
                Ok(v)
            })()
        };
        let Ok(bytes) = bytes else {
            p.data = Data::Unsupported("the attribute list cannot be read");
            return;
        };
        let mut runs: Vec<Run> = match &p.data {
            Data::Runs(r) => r.clone(),
            _ => Vec::new(),
        };
        let mut others: Vec<u64> = Vec::new();
        let mut at = 0usize;
        while at + 0x1A <= bytes.len() {
            let len = u16::from_le_bytes([bytes[at + 4], bytes[at + 5]]) as usize;
            if len < 0x1A || at + len > bytes.len() {
                break;
            }
            let ty = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            let name_len = bytes[at + 6];
            let rec_no = u64::from_le_bytes(bytes[at + 0x10..at + 0x18].try_into().unwrap()) & 0x0000_FFFF_FFFF_FFFF;
            if ty == DATA && name_len == 0 && rec_no != p.number && !others.contains(&rec_no) {
                others.push(rec_no);
            }
            at += len;
        }
        if others.is_empty() {
            return;
        }
        for no in others {
            let Ok(mut r) = self.read_record(no) else {
                p.data = Data::Unsupported("a record named by the attribute list cannot be read");
                return;
            };
            if &r[..4] != b"FILE" || unfix(&mut r).is_err() {
                p.data = Data::Unsupported("a record named by the attribute list is damaged");
                return;
            }
            for a in attrs(&r) {
                if a.ty == DATA && a.name_len == 0 && a.nonres {
                    let off = u16_at(a.raw, 0x20).unwrap_or(0) as usize;
                    match parse_runs(a.raw.get(off..).unwrap_or(&[]), u64_at(a.raw, 0x10).unwrap_or(0), self.total_clusters) {
                        Ok(more) => runs.extend(more),
                        Err(_) => {
                            p.data = Data::Unsupported("damaged list of data runs");
                            return;
                        }
                    }
                }
            }
        }
        runs.sort_by_key(|r| r.vcn);
        let mut next = 0u64;
        for r in &runs {
            if r.vcn != next {
                p.data = Data::Unsupported("the pieces named by the attribute list do not join up");
                return;
            }
            next += r.len;
        }
        if next * self.cluster < p.size {
            p.data = Data::Unsupported("the pieces named by the attribute list are shorter than the file");
            return;
        }
        p.data = Data::Runs(runs);
    }

    fn collect(&mut self) -> io::Result<(Vec<Parsed>, u64, u64)> {
        let count = self.mft_len / self.record_size as u64;
        let per_chunk = (CHUNK / self.record_size as u64).max(1);
        let mut parsed: Vec<Parsed> = Vec::new();
        let (mut records, mut damaged) = (0u64, 0u64);
        let mut buf = vec![0u8; (per_chunk as usize) * self.record_size];
        let mut n = 0u64;
        while n < count {
            let take = per_chunk.min(count - n) as usize;
            let runs = self.mft_runs.clone();
            if self.read_runs(&runs, n * self.record_size as u64, &mut buf[..take * self.record_size]).is_err() {
                // a part of the table cannot be read: take it record by record and give up only on the unreadable ones
                for i in 0..take {
                    let at = (n + i as u64) * self.record_size as u64;
                    let rec = &mut buf[i * self.record_size..(i + 1) * self.record_size];
                    if self.read_runs(&runs, at, rec).is_err() {
                        rec.fill(0);
                        damaged += 1;
                    }
                }
            }
            for i in 0..take {
                let rec = &mut buf[i * self.record_size..(i + 1) * self.record_size];
                let number = n + i as u64;
                let baad = &rec[..4] == b"BAAD"; // chkdsk's mark on a record it found damaged: DMDE uses such records, so does this
                if baad {
                    rec[..4].copy_from_slice(b"FILE");
                }
                if &rec[..4] == b"FILE" {
                    records += 1;
                    let clean = match unfix_lenient(rec) {
                        Ok(c) => c,
                        Err(_) => {
                            damaged += 1;
                            continue;
                        }
                    };
                    // a record knows its own number (NTFS 3.1 and later: the update sequence array starts at 0x30). One that lies where another
                    // number belongs is a stretch of the table that was moved or copied, or a disk read through a wrong RAID layout: it is not listed.
                    if u16_at(rec, 4).unwrap_or(0) == 0x30 && u32_at(rec, 0x2C).is_ok_and(|own| own as u64 != number) {
                        damaged += 1;
                        continue;
                    }
                    match self.parse(number, rec) {
                        Ok(mut p) => {
                            p.repaired = !clean || baad;
                            if p.has_list && p.base == 0 {
                                self.complete(&mut p, rec);
                            }
                            if !self.mft_bitmap.is_empty() && !self.mft_bitmap.get((number / 8) as usize).is_some_and(|b| b >> (number % 8) & 1 != 0) {
                                p.in_use = false;
                            }
                            parsed.push(p)
                        }
                        Err(_) => damaged += 1,
                    }
                }
            }
            n += take as u64;
        }
        Ok((parsed, records, damaged))
    }

    fn finish(&mut self, parsed: Vec<Parsed>, records: u64, damaged: u64, indx: Vec<deep::IndxEntry>) -> io::Result<Scan> {
        let bitmap = self.bitmap()?;
        let used = |lcn: u64| bitmap.get((lcn / 8) as usize).is_some_and(|b| b >> (lcn % 8) & 1 != 0);

        let by_number: HashMap<u64, usize> = parsed.iter().enumerate().map(|(i, p)| (p.number, i)).collect();
        let mut items = Vec::new();
        for p in &parsed {
            if p.base != 0 {
                continue;
            }
            let Some((_, _, name)) = &p.name else { continue };
            let path = self.path_of(p, &parsed, &by_number);
            let rate = |data: &Data| -> (Rating, String) {
                match data {
                Data::None | Data::Resident(_) | Data::Span { .. } => (Rating::Intact, String::new()),
                Data::Unsupported(why) => (Rating::Unknown, why.to_string()),
                // a file the table still lists keeps its clusters: that they are all in use says nothing about it
                Data::Runs(_) | Data::Compressed { .. } if p.in_use && !p.stray => (Rating::Intact, String::new()),
                Data::Runs(runs) | Data::Compressed { runs, .. } => {
                    let (mut total, mut taken) = (0u64, 0u64);
                    for r in runs {
                        if let Some(l) = r.lcn {
                            total += r.len;
                            taken += (l..l + r.len).filter(|&c| used(c)).count() as u64;
                        }
                    }
                    let r = if taken == 0 {
                        Rating::Intact
                    } else if taken == total {
                        Rating::Overwritten
                    } else {
                        Rating::Partly
                    };
                    let note = if taken > 0 { format!("{taken} of {total} clusters are in use now") } else { String::new() };
                    (r, note)
                }
            }
            };
            let (rating, mut note) = rate(&p.data);
            if note.is_empty() {
                note = p.note.clone();
            }
            let rating = if (p.repaired || p.from_log) && rating == Rating::Intact { Rating::Likely } else { rating };
            if p.from_log {
                note = format!("an old copy of the file's record found in the file system's log{}{}", if note.is_empty() { "" } else { "; " }, note);
            }
            if p.repaired {
                note = format!("the file's record failed its check values or is marked damaged, and was read anyway{}{}", if note.is_empty() { "" } else { "; " }, note);
            }
            if self.streams {
                for (sname, sdata, ssize) in &p.streams {
                    let (srating, mut snote) = rate(sdata);
                    snote = format!("an alternate data stream of {name}{}{}", if snote.is_empty() { "" } else { "; " }, snote);
                    items.push(Found { id: p.number, path: format!("{path}:{sname}"), name: format!("{name}:{sname}"), size: *ssize, mtime: p.mtime, is_dir: false, deleted: !p.in_use || p.stray, rating: if p.repaired && srating == Rating::Intact { Rating::Likely } else { srating }, note: snote, data: sdata.clone() });
                }
            }
            items.push(Found { id: p.number, path, name: name.clone(), size: p.size, mtime: p.mtime, is_dir: p.is_dir, deleted: !p.in_use || p.stray, rating, note, data: p.data.clone() });
        }
        deep::add_named_only(&mut items, &parsed, &by_number, indx);
        Ok(Scan { items, records, damaged_records: damaged, unreadable_bytes: 0 })
    }

    /// Folder names from the top down. A parent counts only if its record still has the sequence number the child
    /// remembers; a record that was reused since is some other folder now. Deleting a record adds one to its sequence
    /// number, so a deleted parent matches with one more.
    fn path_of(&self, p: &Parsed, all: &[Parsed], by_number: &HashMap<u64, usize>) -> String {
        let mut parts = Vec::new();
        if let Some((_, _, n)) = &p.name {
            parts.push(n.clone());
        }
        let (mut parent, mut pseq) = p.name.as_ref().map(|n| (n.0, n.1)).unwrap_or((ROOT, 0));
        for _ in 0..64 {
            if parent == ROOT {
                parts.reverse();
                return parts.join("/");
            }
            match by_number.get(&parent).map(|&i| &all[i]) {
                Some(q) if q.is_dir && (q.seq == pseq || (!q.in_use && q.seq == pseq.wrapping_add(1))) => {
                    let Some((pp, ps, n)) = &q.name else { break };
                    parts.push(n.clone());
                    parent = *pp;
                    pseq = *ps;
                }
                _ => break,
            }
        }
        // the folder that went missing is named by its number, so files of the same lost folder stay together
        parts.push(format!("dir-{parent}"));
        parts.push("$Orphan".into());
        parts.reverse();
        parts.join("/")
    }

    /// Writes a compressed file unit by unit. A unit is `unit` clusters. Counting its allocated clusters tells how it is stored: none, it is
    /// zeros; all, it is stored as it is; some (the rest is a sparse tail), it is LZNT1 data. A unit that cannot be read or decompressed is
    /// written as zeros and counted as missing, so the verdict flags the file.
    fn copy_compressed(&mut self, runs: &[Run], unit: u32, size: u64, out: &mut std::fs::File) -> io::Result<Report> {
        let unit = unit as u64;
        let unit_bytes = unit * self.cluster;
        let units = size.div_ceil(unit_bytes);
        if units > 1 << 26 {
            return Err(bad("a compressed file with an absurd number of units"));
        }
        // how many clusters of each unit are allocated, from the run list in one pass
        let mut allocated = vec![0u16; units as usize];
        for r in runs.iter().filter(|r| r.lcn.is_some()) {
            let (mut v, end) = (r.vcn, r.vcn + r.len);
            while v < end {
                let u = v / unit;
                if u >= units {
                    break;
                }
                let upto = end.min((u + 1) * unit);
                allocated[u as usize] = allocated[u as usize].saturating_add((upto - v) as u16);
                v = upto;
            }
        }
        let mut report = Report::default();
        let mut buf = vec![0u8; unit_bytes as usize];
        for u in 0..units {
            let n = (size - u * unit_bytes).min(unit_bytes) as usize;
            let a = allocated[u as usize] as u64;
            let ok = if a == 0 {
                buf[..n].fill(0);
                true
            } else if a >= unit {
                self.read_runs(runs, u * unit_bytes, &mut buf[..n]).is_ok()
            } else {
                let mut raw = vec![0u8; (a * self.cluster) as usize];
                match self.read_runs(runs, u * unit_bytes, &mut raw).ok().and_then(|_| crate::lznt1::decompress(&raw, unit_bytes as usize).ok()) {
                    Some(d) => {
                        buf[..n].fill(0);
                        let k = d.len().min(n);
                        buf[..k].copy_from_slice(&d[..k]);
                        true
                    }
                    None => false,
                }
            };
            if ok {
                report.written += n as u64;
            } else {
                buf[..n].fill(0);
                report.missing += n as u64;
            }
            out.write_all(&buf[..n])?;
        }
        Ok(report)
    }

    /// Copies one file to `dest` (which must not exist). Parts that cannot be read are written as zeros and counted.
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
            Data::Compressed { runs, unit } => {
                let r = self.copy_compressed(runs, *unit, f.size, &mut out)?;
                report.written = r.written;
                report.missing = r.missing;
            }
            Data::Runs(runs) => {
                let mut buf = vec![0u8; CHUNK as usize];
                let mut pos = 0u64;
                while pos < f.size {
                    let n = (f.size - pos).min(CHUNK) as usize;
                    match self.read_runs(runs, pos, &mut buf[..n]) {
                        Ok(()) => report.written += n as u64,
                        Err(_) => {
                            buf[..n].fill(0);
                            report.missing += n as u64;
                        }
                    }
                    out.write_all(&buf[..n])?;
                    pos += n as u64;
                }
            }
        }
        out.flush()?;
        Ok(report)
    }
}
