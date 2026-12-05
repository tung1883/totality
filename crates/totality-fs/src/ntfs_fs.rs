//! NTFS, read and write, written from the published on-disk format (MFT records, attributes, run lists, directory
//! indexes). What it writes: create / replace / delete / rename of files and folders, long names, folders that grow
//! past one record (it rebuilds the index tree), data that is resident or in clusters, and growth of the MFT.
//!
//! What it does not touch, and refuses: files with an $ATTRIBUTE_LIST (very fragmented), compressed, encrypted or
//! reparse-point files, hard-linked files. $LogFile is not written: the volume is marked dirty while a change is in
//! flight and clean again after, so a crash in the middle makes Windows run chkdsk instead of trusting a half change.
use crate::{split, Fs, FsEntry, Result, Stream};
use std::cmp::Ordering;
use std::io::{Read, Seek, SeekFrom, Write};
use std::time::{SystemTime, UNIX_EPOCH};

const SI: u32 = 0x10;
const ATTR_LIST: u32 = 0x20;
const FNAME: u32 = 0x30;
const VOLNAME: u32 = 0x60;
const VOLINFO: u32 = 0x70;
const DATA: u32 = 0x80;
const ROOT: u32 = 0x90;
const ALLOC: u32 = 0xA0;
const BITMAP: u32 = 0xB0;
const REPARSE: u32 = 0xC0;
const END: u32 = 0xFFFF_FFFF;
const MASK48: u64 = 0x0000_FFFF_FFFF_FFFF;
const SPARSE: u64 = u64::MAX;
const FIRST_USER: u64 = 24;
const ROOT_DIR: u64 = 5;

fn err(m: impl Into<String>) -> std::io::Error {
    std::io::Error::other(m.into())
}
fn bad(m: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string())
}
fn not_found(m: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::NotFound, m.to_string())
}
fn already(m: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::AlreadyExists, m.to_string())
}
fn ro() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::PermissionDenied, "this NTFS volume is open read-only")
}
fn unsupported(m: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Unsupported, m.to_string())
}

fn r16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn r32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn r64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}
fn w16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn w32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn w64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}
fn al8(n: usize) -> usize {
    (n + 7) & !7
}

fn nt_now() -> u64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    d.as_secs() * 10_000_000 + (d.subsec_nanos() / 100) as u64 + 116_444_736_000_000_000
}
fn nt_from_unix(u: i64) -> u64 {
    ((u + 11_644_473_600).max(0) as u64) * 10_000_000
}
fn unix_from_nt(n: u64) -> i64 {
    (n / 10_000_000) as i64 - 11_644_473_600
}

// ---- update sequence (the 2-byte tail of every 512-byte sector is swapped out on disk) -------------------------------

fn unfix(b: &mut [u8]) -> Result<()> {
    if b.len() < 48 {
        return Err(bad("short record"));
    }
    let uo = r16(b, 4) as usize;
    let n = r16(b, 6) as usize;
    if n < 2 || uo + n * 2 > b.len() || n > b.len() / 512 + 1 {
        return Err(bad("bad update sequence array"));
    }
    let usn = [b[uo], b[uo + 1]];
    for i in 1..n {
        let end = i * 512;
        if end > b.len() {
            break;
        }
        if b[end - 2..end] != usn {
            return Err(bad("torn record (update sequence mismatch)"));
        }
        b[end - 2] = b[uo + i * 2];
        b[end - 1] = b[uo + i * 2 + 1];
    }
    Ok(())
}

fn fix(b: &mut [u8]) {
    let uo = r16(b, 4) as usize;
    let n = r16(b, 6) as usize;
    let mut usn = r16(b, uo).wrapping_add(1);
    if usn == 0 || usn == 0xFFFF {
        usn = 1;
    }
    w16(b, uo, usn);
    for i in 1..n {
        let end = i * 512;
        if end > b.len() {
            break;
        }
        let keep = [b[end - 2], b[end - 1]];
        b[uo + i * 2] = keep[0];
        b[uo + i * 2 + 1] = keep[1];
        w16(b, end - 2, usn);
    }
}

// ---- run lists -------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    vcn: u64,
    lcn: u64,
    len: u64,
}

fn parse_runs(b: &[u8], start_vcn: u64) -> Result<Vec<Run>> {
    let mut runs = Vec::new();
    let (mut p, mut vcn, mut lcn) = (0usize, start_vcn, 0i64);
    while p < b.len() && b[p] != 0 {
        let h = b[p];
        p += 1;
        let (ln, on) = ((h & 0xF) as usize, (h >> 4) as usize);
        if ln == 0 || ln > 8 || on > 8 || p + ln + on > b.len() {
            return Err(bad("bad run list"));
        }
        let mut len = 0u64;
        for i in 0..ln {
            len |= (b[p + i] as u64) << (8 * i);
        }
        p += ln;
        if on == 0 {
            runs.push(Run { vcn, lcn: SPARSE, len });
        } else {
            let mut d = 0i64;
            for i in 0..on {
                d |= (b[p + i] as i64) << (8 * i);
            }
            if b[p + on - 1] & 0x80 != 0 && on < 8 {
                d |= -1i64 << (8 * on);
            }
            p += on;
            lcn = lcn.checked_add(d).filter(|&l| l >= 0).ok_or_else(|| bad("bad run list: a run starts before the volume"))?;
            runs.push(Run { vcn, lcn: lcn as u64, len });
        }
        vcn = vcn.checked_add(len).ok_or_else(|| bad("bad run list: too long"))?;
    }
    Ok(runs)
}

fn sbytes(v: i64) -> usize {
    for n in 1..8 {
        let lim = 1i64 << (8 * n - 1);
        if v >= -lim && v < lim {
            return n;
        }
    }
    8
}

fn encode_runs(runs: &[Run]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut prev = 0i64;
    for r in runs {
        let ln = sbytes(r.len as i64);
        if r.lcn == SPARSE {
            out.push(ln as u8);
            out.extend_from_slice(&r.len.to_le_bytes()[..ln]);
        } else {
            let d = r.lcn as i64 - prev;
            let on = sbytes(d);
            out.push((ln | on << 4) as u8);
            out.extend_from_slice(&r.len.to_le_bytes()[..ln]);
            out.extend_from_slice(&d.to_le_bytes()[..on]);
            prev = r.lcn as i64;
        }
    }
    out.push(0);
    out
}

/// Appends `add` (len clusters at lcn) to a run list, merging with a neighbouring run.
fn push_run(runs: &mut Vec<Run>, lcn: u64, len: u64) {
    if let Some(l) = runs.last_mut() {
        if l.lcn != SPARSE && l.lcn + l.len == lcn {
            l.len += len;
            return;
        }
    }
    let vcn = runs.last().map_or(0, |l| l.vcn + l.len);
    runs.push(Run { vcn, lcn, len });
}

// ---- attributes ------------------------------------------------------------------------------------------------------

fn a_ty(a: &[u8]) -> u32 {
    r32(a, 0)
}
fn a_nonres(a: &[u8]) -> bool {
    a[8] != 0
}
fn a_id(a: &[u8]) -> u16 {
    r16(a, 14)
}
fn a_flags(a: &[u8]) -> u16 {
    r16(a, 12)
}
fn a_name(a: &[u8]) -> Vec<u16> {
    let n = a[9] as usize;
    let o = r16(a, 10) as usize;
    (0..n).map(|i| r16(a, o + i * 2)).collect()
}
fn a_val(a: &[u8]) -> &[u8] {
    let (vl, vo) = (r32(a, 16) as usize, r16(a, 20) as usize);
    &a[vo..vo + vl]
}

fn build_res(ty: u32, name: &[u16], id: u16, flags: u16, value: &[u8]) -> Vec<u8> {
    let no = 0x18;
    let vo = al8(no + name.len() * 2);
    let len = al8(vo + value.len());
    let mut a = vec![0u8; len];
    w32(&mut a, 0, ty);
    w32(&mut a, 4, len as u32);
    a[9] = name.len() as u8;
    w16(&mut a, 10, no as u16);
    w16(&mut a, 12, flags);
    w16(&mut a, 14, id);
    w32(&mut a, 16, value.len() as u32);
    w16(&mut a, 20, vo as u16);
    for (i, c) in name.iter().enumerate() {
        w16(&mut a, no + i * 2, *c);
    }
    a[vo..vo + value.len()].copy_from_slice(value);
    if ty == FNAME {
        a[22] = 1; // indexed: the name is also in the folder's index
    }
    a
}

fn build_nr(ty: u32, name: &[u16], id: u16, flags: u16, runs: &[Run], alloc: u64, size: u64, init: u64) -> Vec<u8> {
    let no = 0x40;
    let ro_ = al8(no + name.len() * 2);
    let mp = encode_runs(runs);
    let len = al8(ro_ + mp.len());
    let mut a = vec![0u8; len];
    w32(&mut a, 0, ty);
    w32(&mut a, 4, len as u32);
    a[8] = 1;
    a[9] = name.len() as u8;
    w16(&mut a, 10, no as u16);
    w16(&mut a, 12, flags);
    w16(&mut a, 14, id);
    let clusters: u64 = runs.iter().map(|r| r.len).sum();
    w64(&mut a, 16, 0);
    w64(&mut a, 24, clusters.wrapping_sub(1));
    w16(&mut a, 32, ro_ as u16);
    w64(&mut a, 40, alloc);
    w64(&mut a, 48, size);
    w64(&mut a, 56, init);
    for (i, c) in name.iter().enumerate() {
        w16(&mut a, no + i * 2, *c);
    }
    a[ro_..ro_ + mp.len()].copy_from_slice(&mp);
    a
}

/// (runs, allocated, size, initialized) of a non-resident attribute piece.
fn nr_info(a: &[u8]) -> Result<(Vec<Run>, u64, u64, u64)> {
    let ro_ = r16(a, 32) as usize;
    if ro_ > a.len() {
        return Err(bad("bad attribute"));
    }
    Ok((parse_runs(&a[ro_..], r64(a, 16))?, r64(a, 40), r64(a, 48), r64(a, 56)))
}

// ---- file records ----------------------------------------------------------------------------------------------------

/// Refuses an attribute whose name, value or run list would lie outside it, or whose value is too short
/// for its type: the accessors above rely on this.
fn check_attr(a: &[u8]) -> Result<()> {
    let short = || bad("bad attribute in a file record");
    if a.len() < 24 {
        return Err(short());
    }
    let name_end = r16(a, 10) as usize + a[9] as usize * 2;
    if a[9] != 0 && name_end > a.len() {
        return Err(short());
    }
    if a_nonres(a) {
        if a.len() < 64 || r16(a, 32) as usize > a.len() {
            return Err(short());
        }
        return Ok(());
    }
    let (length, offset) = (r32(a, 16) as usize, r16(a, 20) as usize);
    if offset.checked_add(length).is_none_or(|end| end > a.len()) {
        return Err(short());
    }
    let value = &a[offset..offset + length];
    let whole = match a_ty(a) {
        SI => length >= 48,
        FNAME => file_name_ok(value),
        ROOT => length >= 32,
        VOLINFO => length >= 12,
        _ => true,
    };
    if !whole {
        return Err(short());
    }
    Ok(())
}

/// A $FILE_NAME value, which is also the key of a folder's index: the fixed part and the whole name.
fn file_name_ok(value: &[u8]) -> bool {
    value.len() >= 66 && value.len() >= 66 + value[64] as usize * 2
}

#[derive(Clone)]
struct Rec {
    head: Vec<u8>,
    attrs: Vec<Vec<u8>>,
}

impl Rec {
    fn parse(mut b: Vec<u8>) -> Result<Rec> {
        if b.len() < 48 || &b[0..4] != b"FILE" {
            return Err(bad("not a file record"));
        }
        unfix(&mut b)?;
        let ao = r16(&b, 0x14) as usize;
        let used = (r32(&b, 0x18) as usize).min(b.len());
        if ao < 0x30 || ao > used {
            return Err(bad("bad file record"));
        }
        let mut attrs = Vec::new();
        let mut o = ao;
        while o + 8 <= used {
            if r32(&b, o) == END {
                break;
            }
            let len = r32(&b, o + 4) as usize;
            if len < 16 || len % 8 != 0 || o + len > used {
                return Err(bad("bad attribute in a file record"));
            }
            check_attr(&b[o..o + len])?;
            attrs.push(b[o..o + len].to_vec());
            o += len;
        }
        Ok(Rec { head: b[..ao].to_vec(), attrs })
    }

    fn to_bytes(&self, size: usize) -> Result<Vec<u8>> {
        let mut b = vec![0u8; size];
        b[..self.head.len()].copy_from_slice(&self.head);
        let mut o = self.head.len();
        for a in &self.attrs {
            if o + a.len() + 8 > size {
                return Err(err("the file record is full (too many attributes or too fragmented)"));
            }
            b[o..o + a.len()].copy_from_slice(a);
            o += a.len();
        }
        w32(&mut b, o, END);
        w32(&mut b, 0x18, (o + 8) as u32);
        w32(&mut b, 0x1C, size as u32);
        fix(&mut b);
        Ok(b)
    }

    fn flags(&self) -> u16 {
        r16(&self.head, 0x16)
    }
    fn is_dir(&self) -> bool {
        self.flags() & 2 != 0
    }
    fn in_use(&self) -> bool {
        self.flags() & 1 != 0
    }
    fn seq(&self) -> u16 {
        r16(&self.head, 0x10)
    }
    fn find(&self, ty: u32, name: &[u16]) -> Option<usize> {
        self.attrs.iter().position(|a| a_ty(a) == ty && a_name(a) == name)
    }
    fn has(&self, ty: u32) -> bool {
        self.attrs.iter().any(|a| a_ty(a) == ty)
    }
    fn new_id(&mut self) -> u16 {
        let id = r16(&self.head, 0x28);
        w16(&mut self.head, 0x28, id.wrapping_add(1));
        id
    }
    /// Replaces the attribute of the same type and name, or inserts it in type order.
    fn put(&mut self, a: Vec<u8>) {
        let (ty, name) = (a_ty(&a), a_name(&a));
        if let Some(i) = self.find(ty, &name) {
            self.attrs[i] = a;
        } else {
            let at = self.attrs.iter().position(|x| a_ty(x) > ty).unwrap_or(self.attrs.len());
            self.attrs.insert(at, a);
        }
    }
    fn size_without(&self, skip: Option<usize>) -> usize {
        self.head.len() + self.attrs.iter().enumerate().filter(|(i, _)| Some(*i) != skip).map(|(_, a)| a.len()).sum::<usize>() + 8
    }
}

/// What a data attribute holds.
enum Data {
    Res(Vec<u8>),
    Nr { runs: Vec<Run>, alloc: u64, size: u64, init: u64, flags: u16 },
}

// ---- directory index entries -----------------------------------------------------------------------------------------

#[derive(Clone)]
struct E {
    fref: u64,
    key: Vec<u8>,
    child: Option<u64>,
}

struct Raw {
    fref: u64,
    key: Vec<u8>,
    child: Option<u64>,
    last: bool,
}

fn parse_entries(b: &[u8], start: usize, end: usize) -> Result<Vec<Raw>> {
    let end = end.min(b.len());
    let mut out = Vec::new();
    let mut o = start;
    while o + 16 <= end {
        let elen = r16(b, o + 8) as usize;
        let klen = r16(b, o + 10) as usize;
        let fl = r16(b, o + 12);
        if elen < 16 || o + elen > end || (fl & 2 == 0 && 16 + klen > elen) {
            return Err(bad("bad directory entry"));
        }
        let last = fl & 2 != 0;
        let child = if fl & 1 != 0 && elen >= 24 { Some(r64(b, o + elen - 8)) } else { None };
        let key = if last { Vec::new() } else { b[o + 16..o + 16 + klen].to_vec() };
        if !last && !file_name_ok(&key) {
            return Err(bad("bad name in a folder index"));
        }
        out.push(Raw { fref: r64(b, o), key, child, last });
        if last {
            break;
        }
        o += elen;
    }
    Ok(out)
}

fn entry_len(e: &E) -> usize {
    al8(16 + e.key.len()) + if e.child.is_some() { 8 } else { 0 }
}

fn put_entry(b: &mut [u8], o: usize, fref: u64, key: &[u8], child: Option<u64>, last: bool) -> usize {
    let len = if last { 16 } else { al8(16 + key.len()) } + if child.is_some() { 8 } else { 0 };
    w64(b, o, fref);
    w16(b, o + 8, len as u16);
    w16(b, o + 10, if last { 0 } else { key.len() as u16 });
    w16(b, o + 12, child.is_some() as u16 | (last as u16) << 1);
    if !last {
        b[o + 16..o + 16 + key.len()].copy_from_slice(key);
    }
    if let Some(c) = child {
        w64(b, o + len - 8, c);
    }
    o + len
}

struct Node {
    entries: Vec<E>,
    end_child: Option<u64>,
}

fn key_name(key: &[u8]) -> Vec<u16> {
    let n = key[64] as usize;
    (0..n).map(|i| r16(key, 66 + i * 2)).collect()
}

fn fn_value(parent_ref: u64, name: &[u16], ns: u8, flags: u32, t: [u64; 4], alloc: u64, size: u64) -> Vec<u8> {
    let mut v = vec![0u8; 66 + name.len() * 2];
    w64(&mut v, 0, parent_ref);
    for (i, x) in t.iter().enumerate() {
        w64(&mut v, 8 + i * 8, *x);
    }
    w64(&mut v, 40, alloc);
    w64(&mut v, 48, size);
    w32(&mut v, 56, flags);
    v[64] = name.len() as u8;
    v[65] = ns;
    for (i, c) in name.iter().enumerate() {
        w16(&mut v, 66 + i * 2, *c);
    }
    v
}

fn si_value(t: [u64; 4], flags: u32, secid: u32) -> Vec<u8> {
    let mut v = vec![0u8; 72];
    for (i, x) in t.iter().enumerate() {
        w64(&mut v, i * 8, *x);
    }
    w32(&mut v, 32, flags);
    w32(&mut v, 52, secid);
    v
}

// ---- nonresident data on the stream ----------------------------------------------------------------------------------

/// The byte `into` clusters starting at cluster `lcn`.
fn cluster_at(lcn: u64, cs: u64, into: u64) -> Result<u64> {
    lcn.checked_mul(cs).and_then(|at| at.checked_add(into)).ok_or_else(|| bad("a cluster number outside the volume"))
}

fn nr_read(s: &mut Box<dyn Stream>, cs: u64, runs: &[Run], off: u64, buf: &mut [u8]) -> Result<()> {
    let mut pos = off;
    let mut done = 0usize;
    while done < buf.len() {
        let vc = pos / cs;
        let Some(r) = runs.iter().find(|r| vc >= r.vcn && vc - r.vcn < r.len) else { return Err(bad("read outside the allocated clusters")) };
        let into = pos - r.vcn.saturating_mul(cs);
        let n = (r.len.saturating_mul(cs).saturating_sub(into) as usize).min(buf.len() - done);
        if n == 0 {
            return Err(bad("read outside the allocated clusters"));
        }
        if r.lcn == SPARSE {
            buf[done..done + n].fill(0);
        } else {
            s.seek(SeekFrom::Start(cluster_at(r.lcn, cs, into)?))?;
            s.read_exact(&mut buf[done..done + n])?;
        }
        done += n;
        pos += n as u64;
    }
    Ok(())
}

fn nr_write(s: &mut Box<dyn Stream>, cs: u64, runs: &[Run], off: u64, data: &[u8]) -> Result<()> {
    let mut pos = off;
    let mut done = 0usize;
    while done < data.len() {
        let vc = pos / cs;
        let Some(r) = runs.iter().find(|r| vc >= r.vcn && vc - r.vcn < r.len) else { return Err(bad("write outside the allocated clusters")) };
        if r.lcn == SPARSE {
            return Err(unsupported("writing into a sparse region"));
        }
        let into = pos - r.vcn.saturating_mul(cs);
        let n = (r.len.saturating_mul(cs).saturating_sub(into) as usize).min(data.len() - done);
        if n == 0 {
            return Err(bad("write outside the allocated clusters"));
        }
        s.seek(SeekFrom::Start(cluster_at(r.lcn, cs, into)?))?;
        s.write_all(&data[done..done + n])?;
        done += n;
        pos += n as u64;
    }
    Ok(())
}

fn valid_name(name: &str) -> Result<Vec<u16>> {
    let u: Vec<u16> = name.encode_utf16().collect();
    if u.is_empty() || u.len() > 255 {
        return Err(bad("a name must have 1 to 255 characters"));
    }
    if name == "." || name == ".." || name.ends_with('.') || name.ends_with(' ') || name.chars().any(|c| (c as u32) < 32 || "\\/:*?\"<>|".contains(c)) {
        return Err(bad("this name is not allowed on NTFS"));
    }
    Ok(u)
}

// ---- the driver ------------------------------------------------------------------------------------------------------

pub struct NtfsFs {
    s: Box<dyn Stream>,
    writable: bool,
    /// opened read-only because the volume says it was not shut down cleanly
    dirty_volume: bool,
    broken: bool,
    cs: u64,
    rec_size: usize,
    idx_size: usize,
    total_clusters: u64,
    mirr_lcn: u64,
    serial: u64,
    mft_runs: Vec<Run>,
    mft_len: u64,
    upcase: Vec<u16>,
    bmp: Option<Vec<u8>>,
    bmp_runs: Vec<Run>,
    bmp_dirty: Option<(usize, usize)>,
    mbmp: Option<Vec<u8>>,
    mbmp_dirty: Option<(usize, usize)>,
}

impl NtfsFs {
    pub fn open(mut s: Box<dyn Stream>, writable: bool) -> Result<NtfsFs> {
        s.seek(SeekFrom::Start(0))?;
        let mut b = [0u8; 512];
        s.read_exact(&mut b)?;
        if &b[3..11] != b"NTFS    " {
            return Err(bad("not an NTFS volume"));
        }
        let bps = r16(&b, 11) as u64;
        let spc = b[13] as u64;
        if !(512..=4096).contains(&bps) || spc == 0 || !spc.is_power_of_two() {
            return Err(bad("unusual NTFS geometry"));
        }
        let cs = bps * spc;
        let size_of = |v: i8| match v {
            1.. => v as u64 * cs,
            -31..=0 => 1u64 << (-(v as i32)),
            _ => 0,
        };
        let rec_size = size_of(b[64] as i8) as usize;
        let idx_size = size_of(b[68] as i8) as usize;
        if !(512..=65536).contains(&rec_size) || !(512..=65536).contains(&idx_size) {
            return Err(bad("unusual NTFS record sizes"));
        }
        let size = s.seek(SeekFrom::End(0))?;
        let total_clusters = r64(&b, 40) / spc;
        if total_clusters == 0 || total_clusters.checked_mul(cs).is_none_or(|end| end > size) {
            return Err(bad("the NTFS volume describes more than there is"));
        }
        if r64(&b, 48) >= total_clusters || r64(&b, 56) >= total_clusters {
            return Err(bad("the MFT lies outside the volume"));
        }
        let mut fs = NtfsFs {
            s,
            writable,
            dirty_volume: false,
            broken: false,
            cs,
            rec_size,
            idx_size,
            total_clusters,
            mirr_lcn: r64(&b, 56),
            serial: r64(&b, 72),
            mft_runs: Vec::new(),
            mft_len: 0,
            upcase: Vec::new(),
            bmp: None,
            bmp_runs: Vec::new(),
            bmp_dirty: None,
            mbmp: None,
            mbmp_dirty: None,
        };
        // $MFT describes where every record lives, so read its first record straight from the boot sector's pointer
        let mut first = vec![0u8; rec_size];
        fs.s.seek(SeekFrom::Start(r64(&b, 48) * cs))?;
        fs.s.read_exact(&mut first)?;
        let rec0 = Rec::parse(first)?;
        let i = rec0.find(DATA, &[]).ok_or_else(|| bad("$MFT has no data"))?;
        let (runs, _, size, _) = nr_info(&rec0.attrs[i])?;
        fs.mft_runs = fs.inside(runs)?;
        fs.mft_len = fs.sized(size, u64::MAX)? as u64;
        if rec0.has(ATTR_LIST) {
            // a very fragmented MFT: the rest of its runs are in extension records, which the first runs can reach
            if let Some(Data::Nr { runs, size, .. }) = fs.attr_data(&rec0, 0, DATA, &[])? {
                fs.mft_runs = runs;
                fs.mft_len = fs.sized(size, u64::MAX)? as u64;
            }
        }
        let r10 = fs.read_rec(10)?;
        match fs.attr_data(&r10, 10, DATA, &[])? {
            Some(Data::Nr { runs, size, .. }) => {
                // 65536 characters of two bytes each
                let mut raw = vec![0u8; fs.sized(size, 128 << 10)?];
                nr_read(&mut fs.s, cs, &runs, 0, &mut raw)?;
                fs.upcase = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            }
            _ => return Err(bad("$UpCase is missing")),
        }
        let r3 = fs.read_rec(3)?;
        if let Some(i) = r3.find(VOLINFO, &[]) {
            let v = a_val(&r3.attrs[i]);
            if v.len() >= 12 && r16(v, 10) & 0x0003 != 0 {
                fs.dirty_volume = true;
                fs.writable = false;
            }
        }
        Ok(fs)
    }

    // -- raw access --

    /// A length read from the disk, as something safe to allocate: no more than the volume holds, nor
    /// than `limit`.
    fn sized(&self, size: u64, limit: u64) -> Result<usize> {
        if size > limit.min(self.total_clusters * self.cs) {
            return Err(bad("implausible size of a structure"));
        }
        Ok(size as usize)
    }

    /// A run list, if every run lies inside the volume.
    fn inside(&self, runs: Vec<Run>) -> Result<Vec<Run>> {
        let outside = |r: &Run| r.lcn != SPARSE && r.lcn.checked_add(r.len).is_none_or(|end| end > self.total_clusters);
        if runs.iter().any(outside) {
            return Err(bad("a file points outside the volume"));
        }
        Ok(runs)
    }

    fn read_rec(&mut self, no: u64) -> Result<Rec> {
        let off = no * self.rec_size as u64;
        if off + self.rec_size as u64 > self.mft_len {
            return Err(bad("file record number is beyond the MFT"));
        }
        let mut b = vec![0u8; self.rec_size];
        nr_read(&mut self.s, self.cs, &self.mft_runs, off, &mut b)?;
        Rec::parse(b)
    }

    fn write_rec(&mut self, no: u64, rec: &Rec) -> Result<()> {
        let b = rec.to_bytes(self.rec_size)?;
        let off = no * self.rec_size as u64;
        nr_write(&mut self.s, self.cs, &self.mft_runs, off, &b)?;
        if no < 4 && self.mirr_lcn != 0 {
            self.s.seek(SeekFrom::Start(self.mirr_lcn * self.cs + off))?;
            self.s.write_all(&b)?;
        }
        Ok(())
    }

    /// The data of one attribute, following an $ATTRIBUTE_LIST into extension records when there is one.
    fn attr_data(&mut self, rec: &Rec, no: u64, ty: u32, name: &[u16]) -> Result<Option<Data>> {
        let mut pieces: Vec<(u64, Vec<u8>)> = Vec::new();
        if let Some(li) = rec.find(ATTR_LIST, &[]) {
            let la = &rec.attrs[li];
            let list = if a_nonres(la) {
                let (runs, _, size, _) = nr_info(la)?;
                let mut v = vec![0u8; self.sized(size, 1 << 20)?];
                let runs = self.inside(runs)?;
                nr_read(&mut self.s, self.cs, &runs, 0, &mut v)?;
                v
            } else {
                a_val(la).to_vec()
            };
            let mut o = 0;
            while o + 26 <= list.len() {
                let (ety, elen) = (r32(&list, o), r16(&list, o + 4) as usize);
                if elen < 26 || o + elen > list.len() {
                    break;
                }
                let (nl, no_) = (list[o + 6] as usize, list[o + 7] as usize);
                if no_ + nl * 2 > elen {
                    break;
                }
                let ename: Vec<u16> = (0..nl).map(|i| r16(&list, o + no_ + i * 2)).collect();
                if ety == ty && ename == name {
                    let (svcn, holder) = (r64(&list, o + 8), r64(&list, o + 16) & MASK48);
                    let r = if holder == no { rec.clone() } else { self.read_rec(holder)? };
                    if let Some(a) = r.attrs.iter().find(|a| a_ty(a) == ty && a_name(a) == name && (!a_nonres(a) || r64(a, 16) == svcn)) {
                        pieces.push((svcn, a.clone()));
                    }
                }
                o += elen;
            }
        } else if let Some(i) = rec.find(ty, name) {
            pieces.push((0, rec.attrs[i].clone()));
        }
        if pieces.is_empty() {
            return Ok(None);
        }
        pieces.sort_by_key(|p| p.0);
        let first = &pieces[0].1;
        if !a_nonres(first) {
            return Ok(Some(Data::Res(a_val(first).to_vec())));
        }
        let (mut runs, alloc, size, init) = (Vec::new(), r64(first, 40), r64(first, 48), r64(first, 56));
        for (_, a) in &pieces {
            if !a_nonres(a) || runs.len() > 1 << 20 {
                return Err(bad("an attribute whose pieces do not belong together"));
            }
            runs.extend(nr_info(a)?.0);
        }
        let flags = a_flags(first);
        Ok(Some(Data::Nr { runs: self.inside(runs)?, alloc, size, init, flags }))
    }

    fn read_all(&mut self, rec: &Rec, no: u64, ty: u32, name: &[u16]) -> Result<Option<Vec<u8>>> {
        Ok(match self.attr_data(rec, no, ty, name)? {
            None => None,
            Some(Data::Res(v)) => Some(v),
            Some(Data::Nr { runs, size, init, .. }) => {
                let mut v = vec![0u8; self.sized(size, 64 << 20)?];
                let n = init.min(size) as usize;
                nr_read(&mut self.s, self.cs, &runs, 0, &mut v[..n])?;
                Some(v)
            }
        })
    }

    // -- names --

    fn up(&self, c: u16) -> u16 {
        self.upcase.get(c as usize).copied().unwrap_or(c)
    }
    fn cmp_names(&self, a: &[u16], b: &[u16]) -> Ordering {
        for (x, y) in a.iter().zip(b) {
            let (ux, uy) = (self.up(*x), self.up(*y));
            if ux != uy {
                return ux.cmp(&uy);
            }
        }
        a.len().cmp(&b.len())
    }

    // -- directory indexes --

    fn unit(&self) -> u64 {
        if self.cs <= self.idx_size as u64 {
            self.cs
        } else {
            512
        }
    }

    fn read_block(&mut self, runs: &[Run], vcn: u64) -> Result<Vec<u8>> {
        let mut b = vec![0u8; self.idx_size];
        let off = vcn.checked_mul(self.unit()).ok_or_else(|| bad("bad directory block number"))?;
        nr_read(&mut self.s, self.cs, runs, off, &mut b)?;
        if &b[0..4] != b"INDX" {
            return Err(bad("bad directory block"));
        }
        unfix(&mut b)?;
        Ok(b)
    }

    fn dir_parts(&mut self, rec: &Rec, no: u64) -> Result<(Vec<Raw>, Vec<Run>)> {
        let i30 = i30();
        let ri = rec.find(ROOT, &i30).ok_or_else(|| bad("not a folder"))?;
        let v = a_val(&rec.attrs[ri]).to_vec();
        if v.len() < 32 {
            return Err(bad("bad folder index"));
        }
        let entries = parse_entries(&v, 16 + r32(&v, 16) as usize, 16 + r32(&v, 20) as usize)?;
        let runs = match self.attr_data(rec, no, ALLOC, &i30)? {
            Some(Data::Nr { runs, .. }) => runs,
            _ => Vec::new(),
        };
        Ok((entries, runs))
    }

    fn walk(&mut self, runs: &[Run], nodes: Vec<Raw>, out: &mut Vec<E>, seen: &mut std::collections::HashSet<u64>, depth: usize) -> Result<()> {
        if depth > 40 {
            return Err(bad("folder index is too deep"));
        }
        for r in nodes {
            if let Some(c) = r.child {
                // a block has one parent: meeting it again means the index is damaged, and could go on for ever
                if !seen.insert(c) {
                    return Err(bad("a folder block is used twice"));
                }
                let b = self.read_block(runs, c)?;
                let sub = parse_entries(&b, 24 + r32(&b, 24) as usize, 24 + r32(&b, 28) as usize)?;
                self.walk(runs, sub, out, seen, depth + 1)?;
            }
            if !r.last {
                out.push(E { fref: r.fref, key: r.key, child: None });
            }
        }
        Ok(())
    }

    /// Every entry of a folder, in name order.
    fn load_dir(&mut self, rec: &Rec, no: u64) -> Result<Vec<E>> {
        let (root, runs) = self.dir_parts(rec, no)?;
        let mut out = Vec::new();
        self.walk(&runs, root, &mut out, &mut Default::default(), 0)?;
        Ok(out)
    }

    /// Finds one name in a folder by walking down the index tree.
    fn lookup(&mut self, rec: &Rec, no: u64, name: &[u16]) -> Result<Option<E>> {
        let (mut nodes, runs) = self.dir_parts(rec, no)?;
        for _ in 0..40 {
            let mut next = None;
            let mut descended = false;
            for r in &nodes {
                let go_down = if r.last {
                    true
                } else {
                    match self.cmp_names(name, &key_name(&r.key)) {
                        Ordering::Equal => return Ok(Some(E { fref: r.fref, key: r.key.clone(), child: None })),
                        Ordering::Less => true,
                        Ordering::Greater => false,
                    }
                };
                if go_down {
                    next = r.child;
                    descended = true;
                    break;
                }
            }
            match (descended, next) {
                (true, Some(c)) => {
                    let b = self.read_block(&runs, c)?;
                    nodes = parse_entries(&b, 24 + r32(&b, 24) as usize, 24 + r32(&b, 28) as usize)?;
                }
                _ => return Ok(None),
            }
        }
        Err(bad("folder index is too deep"))
    }

    fn resolve(&mut self, path: &str) -> Result<Option<(u64, Rec)>> {
        let mut no = ROOT_DIR;
        let mut rec = self.read_rec(no)?;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if !rec.is_dir() {
                return Ok(None);
            }
            let name: Vec<u16> = part.encode_utf16().collect();
            let Some(e) = self.lookup(&rec, no, &name)? else { return Ok(None) };
            no = e.fref & MASK48;
            rec = self.read_rec(no)?;
            if !rec.in_use() {
                return Ok(None);
            }
        }
        Ok(Some((no, rec)))
    }

    // -- bitmaps --

    fn load_bmp(&mut self) -> Result<()> {
        if self.bmp.is_some() {
            return Ok(());
        }
        let rec = self.read_rec(6)?;
        let Some(Data::Nr { runs, size, .. }) = self.attr_data(&rec, 6, DATA, &[])? else { return Err(bad("$Bitmap is missing")) };
        if size < self.total_clusters.div_ceil(8) {
            return Err(bad("$Bitmap is shorter than the volume"));
        }
        let mut v = vec![0u8; self.sized(size, self.total_clusters.div_ceil(8) + 64 * 1024)?];
        nr_read(&mut self.s, self.cs, &runs, 0, &mut v)?;
        self.bmp = Some(v);
        self.bmp_runs = runs;
        Ok(())
    }

    fn load_mbmp(&mut self) -> Result<()> {
        if self.mbmp.is_some() {
            return Ok(());
        }
        let rec = self.read_rec(0)?;
        let v = self.read_all(&rec, 0, BITMAP, &[])?.ok_or_else(|| bad("$MFT has no bitmap"))?;
        self.mbmp = Some(v);
        Ok(())
    }

    fn touch(d: &mut Option<(usize, usize)>, a: usize, b: usize) {
        *d = Some(match *d {
            Some((x, y)) => (x.min(a), y.max(b)),
            None => (a, b),
        });
    }

    fn bit(v: &[u8], i: u64) -> bool {
        v[(i / 8) as usize] >> (i % 8) & 1 != 0
    }

    fn set_bits(&mut self, lcn: u64, len: u64, on: bool) {
        let v = self.bmp.as_mut().unwrap();
        for i in lcn..lcn + len {
            let (by, bi) = ((i / 8) as usize, (i % 8) as u8);
            if on {
                v[by] |= 1 << bi;
            } else {
                v[by] &= !(1 << bi);
            }
        }
        Self::touch(&mut self.bmp_dirty, (lcn / 8) as usize, ((lcn + len - 1) / 8) as usize);
    }

    /// Takes `n` free clusters (one run if there is room, otherwise several), searching from `hint`.
    fn alloc_clusters(&mut self, n: u64, hint: u64) -> Result<Vec<(u64, u64)>> {
        self.load_bmp()?;
        let total = self.total_clusters;
        let v = self.bmp.as_ref().unwrap();
        let free = |i: u64| i < total && !Self::bit(v, i);
        // one contiguous run, from the hint on, then from the start
        let mut found = None;
        'outer: for (from, to) in [(hint.min(total), total), (0, hint.min(total))] {
            let mut i = from;
            while i < to {
                if free(i) {
                    let s = i;
                    while i < to && free(i) && i - s < n {
                        i += 1;
                    }
                    if i - s == n {
                        found = Some(s);
                        break 'outer;
                    }
                } else {
                    i += 1;
                }
            }
        }
        if let Some(s) = found {
            self.set_bits(s, n, true);
            return Ok(vec![(s, n)]);
        }
        // pieces
        let mut got: Vec<(u64, u64)> = Vec::new();
        let mut need = n;
        let mut i = 0;
        while i < total && need > 0 {
            if free(i) {
                let s = i;
                while i < total && free(i) && i - s < need {
                    i += 1;
                }
                got.push((s, i - s));
                need -= i - s;
            } else {
                i += 1;
            }
        }
        if need > 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::StorageFull, "the volume is full"));
        }
        for &(s, l) in &got {
            self.set_bits(s, l, true);
        }
        Ok(got)
    }

    /// Takes exactly `[lcn, lcn+n)` if all of it is free.
    fn alloc_at(&mut self, lcn: u64, n: u64) -> Result<bool> {
        self.load_bmp()?;
        if lcn + n > self.total_clusters || (lcn..lcn + n).any(|i| Self::bit(self.bmp.as_ref().unwrap(), i)) {
            return Ok(false);
        }
        self.set_bits(lcn, n, true);
        Ok(true)
    }

    fn free_runs(&mut self, runs: &[Run]) -> Result<()> {
        self.load_bmp()?;
        let runs = self.inside(runs.to_vec())?;
        for r in runs.iter().filter(|r| r.lcn != SPARSE && r.len > 0) {
            self.set_bits(r.lcn, r.len, false);
        }
        Ok(())
    }

    fn sync_bitmaps(&mut self) -> Result<()> {
        if let (Some((a, b)), Some(v)) = (self.bmp_dirty.take(), self.bmp.as_ref()) {
            let b = b.min(v.len() - 1);
            let (cs, runs) = (self.cs, self.bmp_runs.clone());
            nr_write(&mut self.s, cs, &runs, a as u64, &v[a..=b])?;
        }
        if let Some((a, b)) = self.mbmp_dirty.take() {
            let chunk = self.mbmp.as_ref().map(|v| v[a..=b.min(v.len() - 1)].to_vec()).unwrap_or_default();
            let rec = self.read_rec(0)?;
            if let Some(Data::Nr { runs, .. }) = self.attr_data(&rec, 0, BITMAP, &[])? {
                let cs = self.cs;
                nr_write(&mut self.s, cs, &runs, a as u64, &chunk)?;
            }
        }
        Ok(())
    }

    // -- the volume's dirty flag --

    fn set_dirty(&mut self, on: bool) -> Result<()> {
        let mut rec = self.read_rec(3)?;
        let i = rec.find(VOLINFO, &[]).ok_or_else(|| bad("$Volume has no information"))?;
        let a = &mut rec.attrs[i];
        let vo = r16(a, 20) as usize;
        let f = r16(a, vo + 10);
        w16(a, vo + 10, if on { f | 1 } else { f & !1 });
        self.write_rec(3, &rec)
    }

    fn begin(&mut self) -> Result<()> {
        if !self.writable {
            return Err(ro());
        }
        if self.broken {
            return Err(err("an earlier write to this volume failed half way; close and reopen it (Windows will repair it with chkdsk)"));
        }
        self.set_dirty(true)
    }

    fn finish<T>(&mut self, r: Result<T>) -> Result<T> {
        match r {
            Ok(v) => {
                if let Err(e) = self.sync_bitmaps().and_then(|_| self.set_dirty(false)).and_then(|_| Ok(self.s.flush()?)) {
                    self.broken = true;
                    return Err(e);
                }
                Ok(v)
            }
            Err(e) => {
                self.broken = true;
                let _ = self.sync_bitmaps();
                Err(e)
            }
        }
    }

    // -- the MFT --

    fn alloc_record(&mut self) -> Result<u64> {
        self.load_mbmp()?;
        for _ in 0..2 {
            let n = self.mft_len / self.rec_size as u64;
            let v = self.mbmp.as_mut().unwrap();
            for i in FIRST_USER..n.min(v.len() as u64 * 8) {
                if !Self::bit(v, i) {
                    v[(i / 8) as usize] |= 1 << (i % 8);
                    Self::touch(&mut self.mbmp_dirty, (i / 8) as usize, (i / 8) as usize);
                    return Ok(i);
                }
            }
            self.grow_mft()?;
        }
        Err(err("the MFT is full and could not grow"))
    }

    fn free_record(&mut self, no: u64) -> Result<()> {
        self.load_mbmp()?;
        let v = self.mbmp.as_mut().unwrap();
        *v.get_mut((no / 8) as usize).ok_or_else(|| bad("a record outside the MFT bitmap"))? &= !(1 << (no % 8));
        Self::touch(&mut self.mbmp_dirty, (no / 8) as usize, (no / 8) as usize);
        Ok(())
    }

    /// Adds room for more file records at the end of $MFT.
    fn grow_mft(&mut self) -> Result<()> {
        self.load_mbmp()?;
        let mut rec0 = self.read_rec(0)?;
        if rec0.has(ATTR_LIST) {
            return Err(unsupported("the MFT is fragmented too much to grow"));
        }
        let di = rec0.find(DATA, &[]).ok_or_else(|| bad("$MFT has no data"))?;
        let (mut runs, alloc, size, _) = nr_info(&rec0.attrs[di])?;
        let add_clusters = (64 * self.rec_size as u64).div_ceil(self.cs).max(16);
        let end_lcn = runs.last().map_or(0, |r| r.lcn + r.len);
        let mut taken = Vec::new();
        if self.alloc_at(end_lcn, add_clusters)? {
            taken.push((end_lcn, add_clusters));
        } else {
            taken = self.alloc_clusters(add_clusters, end_lcn)?;
        }
        for &(l, n) in &taken {
            push_run(&mut runs, l, n);
            let zero = vec![0u8; (n * self.cs) as usize];
            self.s.seek(SeekFrom::Start(l * self.cs))?;
            self.s.write_all(&zero)?;
        }
        let grown = |v: u64| v.checked_add(add_clusters * self.cs).ok_or_else(|| bad("$MFT has an implausible size"));
        let (new_alloc, new_size) = (grown(alloc)?, grown(size)?);
        let id = a_id(&rec0.attrs[di]);
        let fl = a_flags(&rec0.attrs[di]);
        rec0.attrs[di] = build_nr(DATA, &[], id, fl, &runs, new_alloc, new_size, new_size);
        // the record bitmap grows to cover the new records
        let bi = rec0.find(BITMAP, &[]).ok_or_else(|| bad("$MFT has no bitmap"))?;
        if a_nonres(&rec0.attrs[bi]) {
            let (bruns, balloc, bsize, binit) = nr_info(&rec0.attrs[bi])?;
            let bits = new_size / self.rec_size as u64;
            // never smaller than it is: Windows keeps the bitmap larger than the records need
            let need = (al8(bits.div_ceil(8) as usize) as u64).max(bsize);
            if need > balloc {
                return Err(unsupported("the MFT bitmap cannot grow any further"));
            }
            self.sized(need, 64 << 20)?;
            let (bid, bfl) = (a_id(&rec0.attrs[bi]), a_flags(&rec0.attrs[bi]));
            rec0.attrs[bi] = build_nr(BITMAP, &[], bid, bfl, &bruns, balloc, need, need.max(binit));
            let v = self.mbmp.as_mut().unwrap();
            if need as usize > v.len() {
                let old = v.len();
                v.resize(need as usize, 0);
                Self::touch(&mut self.mbmp_dirty, old.saturating_sub(1), need as usize - 1);
            }
        }
        self.mft_runs = runs;
        self.mft_len = new_size;
        self.write_rec(0, &rec0)?;
        self.sync_bitmaps()
    }

    // -- writing a folder's index --

    fn root_room(&self, rec: &Rec) -> usize {
        let skip = rec.find(ROOT, &i30());
        let others = rec.size_without(skip);
        self.rec_size.saturating_sub(others + 32 + 32)
    }

    fn write_dir(&mut self, rec: &mut Rec, no: u64, entries: Vec<E>) -> Result<()> {
        let i30 = i30();
        let ri = rec.find(ROOT, &i30).ok_or_else(|| bad("not a folder"))?;
        let rv = a_val(&rec.attrs[ri]).to_vec();
        let rid = a_id(&rec.attrs[ri]);
        let (bsz, cpb) = (r32(&rv, 8), rv[12]);
        let room = self.root_room(rec);
        let old = match self.attr_data(rec, no, ALLOC, &i30)? {
            Some(Data::Nr { runs, alloc, .. }) => Some((runs, alloc)),
            _ => None,
        };
        if let Some((_, alloc)) = &old {
            // folders are never sparse: their blocks are all on the volume
            self.sized(*alloc, u64::MAX)?;
        }

        let flat: usize = entries.iter().map(|e| al8(16 + e.key.len())).sum::<usize>() + 16;
        // a block's number in a pointer is counted in clusters, or in 512-byte sectors when a cluster is bigger than a block
        let cpb_units = if cpb == 0 { (bsz as u64 / self.unit()).max(1) } else { cpb as u64 };
        let (mut root_items, mut root_end, mut blocks): (Vec<E>, Option<u64>, Vec<Node>) = if flat <= room {
            (entries, None, Vec::new())
        } else {
            let eabs = al8(0x28 + 2 * (self.idx_size / 512 + 1));
            let cap = self.idx_size - eabs;
            let mut items = entries;
            let mut final_child: Option<u64> = None;
            let mut blocks: Vec<Node> = Vec::new();
            loop {
                let sz = items.iter().map(entry_len).sum::<usize>() + 16 + if final_child.is_some() { 8 } else { 0 };
                if !blocks.is_empty() && sz <= room {
                    break;
                }
                let internal = final_child.is_some() || items.iter().any(|e| e.child.is_some());
                let base = 16 + if internal { 8 } else { 0 };
                let extra = if internal { 8 } else { 0 };
                let (mut next, mut acc, mut acc_sz) = (Vec::new(), Vec::new(), base);
                let n = items.len();
                for (k, e) in items.into_iter().enumerate() {
                    let esz = al8(16 + e.key.len()) + extra;
                    if acc_sz + esz > cap {
                        // close this node; the entry that did not fit moves up (the last entry never moves up alone, so no empty node)
                        let (sep, put_back) = if k + 1 == n { (acc.pop().unwrap(), Some(e)) } else { (e, None) };
                        let id = blocks.len() as u64;
                        blocks.push(Node { entries: std::mem::take(&mut acc), end_child: sep.child });
                        next.push(E { fref: sep.fref, key: sep.key, child: Some(id) });
                        acc_sz = base;
                        if let Some(p) = put_back {
                            acc_sz += al8(16 + p.key.len()) + extra;
                            acc.push(p);
                        }
                    } else {
                        acc_sz += esz;
                        acc.push(e);
                    }
                }
                let id = blocks.len() as u64;
                blocks.push(Node { entries: acc, end_child: final_child });
                final_child = Some(id);
                items = next;
            }
            (items, final_child, blocks)
        };

        if cpb_units != 1 {
            for e in root_items.iter_mut() {
                e.child = e.child.map(|c| c * cpb_units);
            }
            root_end = root_end.map(|c| c * cpb_units);
            for n in blocks.iter_mut() {
                for e in n.entries.iter_mut() {
                    e.child = e.child.map(|c| c * cpb_units);
                }
                n.end_child = n.end_child.map(|c| c * cpb_units);
            }
        }

        // root
        let mut v = vec![0u8; 32 + root_items.iter().map(entry_len).sum::<usize>() + 16 + if root_end.is_some() { 8 } else { 0 }];
        v[0..16].copy_from_slice(&rv[0..16]);
        let mut o = 32;
        for e in &root_items {
            o = put_entry(&mut v, o, e.fref, &e.key, e.child, false);
        }
        o = put_entry(&mut v, o, 0, &[], root_end, true);
        w32(&mut v, 16, 16);
        w32(&mut v, 20, (o - 16) as u32);
        w32(&mut v, 24, (o - 16) as u32);
        v[28] = (!blocks.is_empty()) as u8;
        rec.put(build_res(ROOT, &i30, rid, a_flags(&rec.attrs[ri]), &v));

        if blocks.is_empty() {
            // back to a small folder: the block area is not needed any more
            if let Some((runs, _)) = old {
                self.free_runs(&runs)?;
            }
            rec.attrs.retain(|a| !((a_ty(a) == ALLOC || a_ty(a) == BITMAP) && a_name(a) == i30));
            return Ok(());
        }

        // blocks: make room, write them, mark them used
        let need = blocks.len() as u64 * self.idx_size as u64;
        let (mut runs, mut alloc) = old.unwrap_or((Vec::new(), 0));
        if need > alloc {
            let add = (need - alloc).div_ceil(self.cs);
            let hint = runs.last().map_or(0, |r| r.lcn + r.len);
            for (l, n) in self.alloc_clusters(add, hint)? {
                push_run(&mut runs, l, n);
            }
            alloc += add * self.cs;
        }
        let nid = if rec.find(ALLOC, &i30).is_some() { a_id(&rec.attrs[rec.find(ALLOC, &i30).unwrap()]) } else { rec.new_id() };
        rec.put(build_nr(ALLOC, &i30, nid, 0, &runs, alloc, alloc, alloc));
        let total_blocks = (alloc / self.idx_size as u64) as usize;
        let mut bm = vec![0u8; al8(total_blocks.div_ceil(8)).max(8)];
        for i in 0..blocks.len() {
            bm[i / 8] |= 1 << (i % 8);
        }
        let bid = match rec.find(BITMAP, &i30) {
            Some(i) => a_id(&rec.attrs[i]),
            None => rec.new_id(),
        };
        rec.put(build_res(BITMAP, &i30, bid, 0, &bm));
        for (i, node) in blocks.iter().enumerate() {
            let b = self.block_bytes(node, i as u64 * cpb_units);
            nr_write(&mut self.s, self.cs, &runs, i as u64 * self.idx_size as u64, &b)?;
        }
        Ok(())
    }

    fn block_bytes(&self, node: &Node, vcn: u64) -> Vec<u8> {
        let count = self.idx_size / 512 + 1;
        let eabs = al8(0x28 + 2 * count);
        let mut b = vec![0u8; self.idx_size];
        b[0..4].copy_from_slice(b"INDX");
        w16(&mut b, 4, 0x28);
        w16(&mut b, 6, count as u16);
        w64(&mut b, 16, vcn);
        let mut o = eabs;
        for e in &node.entries {
            o = put_entry(&mut b, o, e.fref, &e.key, e.child, false);
        }
        o = put_entry(&mut b, o, 0, &[], node.end_child, true);
        w32(&mut b, 24, (eabs - 24) as u32);
        w32(&mut b, 28, (o - 24) as u32);
        w32(&mut b, 32, (self.idx_size - 24) as u32);
        b[36] = node.entries.iter().any(|e| e.child.is_some()) as u8 | node.end_child.is_some() as u8;
        fix(&mut b);
        b
    }

    /// Reads a folder, lets `f` change its entries, and writes the index back (and the folder's record).
    fn edit_dir(&mut self, no: u64, now: u64, f: impl FnOnce(&Self, &mut Vec<E>) -> Result<()>) -> Result<()> {
        let mut rec = self.read_rec(no)?;
        if rec.has(ATTR_LIST) {
            return Err(unsupported("this folder is too fragmented to change"));
        }
        let mut entries = self.load_dir(&rec, no)?;
        f(self, &mut entries)?;
        self.write_dir(&mut rec, no, entries)?;
        set_times(&mut rec, None, Some(now));
        self.write_rec(no, &rec)
    }

    // -- creating, replacing, deleting --

    fn parent_ref(&mut self, no: u64) -> Result<u64> {
        Ok(no | (self.read_rec(no)?.seq() as u64) << 48)
    }

    fn insert_entry(entries: &mut Vec<E>, this: &Self, e: E) {
        let name = key_name(&e.key);
        let at = entries.iter().position(|x| this.cmp_names(&key_name(&x.key), &name) == Ordering::Greater).unwrap_or(entries.len());
        entries.insert(at, e);
    }

    /// A new, empty file or folder named `name` in folder `parent`; returns its record number.
    fn create_node(&mut self, parent: u64, prec: &Rec, name: &[u16], dir: bool, mtime: u64) -> Result<u64> {
        let now = nt_now();
        let no = self.alloc_record()?;
        // a reused record keeps its (already advanced) sequence number
        let seq = match self.read_rec(no) {
            Ok(r) => r.seq().max(1),
            Err(_) => 1,
        };
        let secid = prec.find(SI, &[]).map(|i| a_val(&prec.attrs[i])).filter(|v| v.len() >= 56).map_or(0x100, |v| r32(v, 52));
        let count = self.rec_size / 512 + 1;
        let ao = al8(0x30 + 2 * count);
        let mut head = vec![0u8; ao];
        head[0..4].copy_from_slice(b"FILE");
        w16(&mut head, 4, 0x30);
        w16(&mut head, 6, count as u16);
        w16(&mut head, 0x10, seq);
        w16(&mut head, 0x12, 1);
        w16(&mut head, 0x14, ao as u16);
        w16(&mut head, 0x16, 1 | if dir { 2 } else { 0 });
        w32(&mut head, 0x1C, self.rec_size as u32);
        w32(&mut head, 0x2C, no as u32);
        let mut rec = Rec { head, attrs: Vec::new() };
        let t = [now, mtime, now, now];
        let pref = self.parent_ref(parent)?;
        let id = rec.new_id();
        rec.put(build_res(SI, &[], id, 0, &si_value(t, if dir { 0 } else { 0x20 }, secid)));
        let id = rec.new_id();
        rec.put(build_res(FNAME, &[], id, 0x0001 * 0, &fn_value(pref, name, 0, if dir { 0x1000_0000 } else { 0x20 }, t, 0, 0)));
        let id = rec.new_id();
        if dir {
            let mut v = vec![0u8; 48];
            w32(&mut v, 0, FNAME);
            w32(&mut v, 4, 1);
            w32(&mut v, 8, self.idx_size as u32);
            v[12] = if self.idx_size as u64 >= self.cs { (self.idx_size as u64 / self.cs) as u8 } else { (self.idx_size / 512) as u8 };
            w32(&mut v, 16, 16);
            w32(&mut v, 20, 32);
            w32(&mut v, 24, 32);
            put_entry(&mut v, 32, 0, &[], None, true);
            rec.put(build_res(ROOT, &i30(), id, 0, &v));
        } else {
            rec.put(build_res(DATA, &[], id, 0, &[]));
        }
        self.write_rec(no, &rec)?;
        let key = a_val(&rec.attrs[rec.find(FNAME, &[]).unwrap()]).to_vec();
        let fref = no | (seq as u64) << 48;
        self.edit_dir(parent, now, |t, entries| {
            Self::insert_entry(entries, t, E { fref, key, child: None });
            Ok(())
        })?;
        Ok(no)
    }

    fn check_plain(&mut self, rec: &Rec) -> Result<()> {
        if rec.has(ATTR_LIST) {
            return Err(unsupported("this item is stored in several records (very fragmented); Totality will not change it"));
        }
        if rec.has(REPARSE) {
            return Err(unsupported("this item is a link or a cloud placeholder; Totality will not change it"));
        }
        // a DOS short name (namespace 2) is not a second link: it is the same file under an 8.3 name
        let names = rec.attrs.iter().filter(|a| a_ty(a) == FNAME && a_val(a).len() > 65 && a_val(a)[65] != 2).count();
        if names > 1 {
            return Err(unsupported("this item has several hard links; Totality will not change it"));
        }
        if let Some(i) = rec.find(SI, &[]) {
            let v = a_val(&rec.attrs[i]);
            if v.len() >= 36 && r32(v, 32) & (0x0800 | 0x4000 | 0x0400) != 0 {
                return Err(unsupported("this item is compressed or encrypted; Totality will not change it"));
            }
        }
        for a in &rec.attrs {
            if a_ty(a) == DATA && a_flags(a) & 0x4003 != 0 {
                return Err(unsupported("this item is compressed or encrypted; Totality will not change it"));
            }
        }
        Ok(())
    }

    /// Makes the record's own $FILE_NAME copies, and the copies in the folder index, agree with the data.
    fn set_content(&mut self, no: u64, src: &mut dyn Read, mtime: u64) -> Result<u64> {
        let now = nt_now();
        let mut rec = self.read_rec(no)?;
        let old = match self.attr_data(&rec, no, DATA, &[])? {
            Some(Data::Nr { runs, .. }) => runs,
            _ => Vec::new(),
        };
        // resident if it is small enough to share the record
        let room = self.rec_size.saturating_sub(rec.size_without(rec.find(DATA, &[])) + 24);
        let limit = room.min(self.rec_size / 2);
        let mut head = vec![0u8; limit + 1];
        let mut n = 0;
        while n < head.len() {
            let k = src.read(&mut head[n..])?;
            if k == 0 {
                break;
            }
            n += k;
        }
        let id = match rec.find(DATA, &[]) {
            Some(i) => a_id(&rec.attrs[i]),
            None => rec.new_id(),
        };
        let (total, alloc);
        if n <= limit {
            rec.put(build_res(DATA, &[], id, 0, &head[..n]));
            total = n as u64;
            // Windows records a resident file's allocation as its size rounded up to 8
            alloc = if n == 0 { 0 } else { al8(n) as u64 };
        } else {
            // clusters, filled as the data arrives
            let (runs, written) = self.stream_to_clusters(src, &head[..n])?;
            total = written;
            alloc = runs.iter().map(|r| r.len).sum::<u64>() * self.cs;
            let mp = encode_runs(&runs).len();
            if rec.size_without(rec.find(DATA, &[])) + al8(0x40 + mp) > self.rec_size {
                self.free_runs(&runs)?;
                return Err(err("the file would be too fragmented for this volume's records; free some space and try again"));
            }
            rec.put(build_nr(DATA, &[], id, 0, &runs, alloc, total, total));
        }
        // times and names
        set_times(&mut rec, Some(mtime), Some(now));
        let mut keys = Vec::new();
        for a in rec.attrs.iter_mut().filter(|a| a_ty(a) == FNAME) {
            let vo = r16(a, 20) as usize;
            w64(a, vo + 16, mtime);
            w64(a, vo + 24, now);
            w64(a, vo + 32, now);
            w64(a, vo + 40, alloc);
            w64(a, vo + 48, total);
            keys.push(a_val(a).to_vec());
        }
        let parent = keys.first().map_or(ROOT_DIR, |k| r64(k, 0) & MASK48);
        self.write_rec(no, &rec)?;
        self.edit_dir(parent, now, |t, entries| {
            for k in &keys {
                let kn = key_name(k);
                if let Some(e) = entries.iter_mut().find(|e| e.fref & MASK48 == no && t.cmp_names(&key_name(&e.key), &kn) == Ordering::Equal) {
                    e.key = k.clone();
                }
            }
            Ok(())
        })?;
        self.free_runs(&old)?;
        Ok(total)
    }

    /// Writes `first` and then everything `src` yields into freshly taken clusters; frees them again on any error.
    fn stream_to_clusters(&mut self, src: &mut dyn Read, first: &[u8]) -> Result<(Vec<Run>, u64)> {
        let mut runs: Vec<Run> = Vec::new();
        let mut written = 0u64;
        let r: Result<()> = (|| {
            let mut chunk = vec![0u8; ((1usize << 20) / self.cs as usize).max(1) * self.cs as usize];
            chunk[..first.len()].copy_from_slice(first);
            let mut have = first.len();
            let mut eof = false;
            loop {
                while !eof && have < chunk.len() {
                    match src.read(&mut chunk[have..])? {
                        0 => eof = true,
                        k => have += k,
                    }
                }
                if have == 0 {
                    return Ok(());
                }
                let clusters = (have as u64).div_ceil(self.cs);
                let hint = runs.last().map_or(0, |r| r.lcn + r.len);
                chunk[have..(clusters * self.cs) as usize].fill(0);
                let mut at = 0usize;
                for (l, c) in self.alloc_clusters(clusters, hint)? {
                    self.s.seek(SeekFrom::Start(l * self.cs))?;
                    self.s.write_all(&chunk[at..at + (c * self.cs) as usize])?;
                    at += (c * self.cs) as usize;
                    push_run(&mut runs, l, c);
                }
                written += have as u64;
                if eof {
                    return Ok(());
                }
                have = 0;
            }
        })();
        match r {
            Ok(()) => Ok((runs, written)),
            Err(e) => {
                let _ = self.free_runs(&runs);
                Err(e)
            }
        }
    }

    fn drop_node(&mut self, no: u64, rec: &mut Rec) -> Result<()> {
        // clusters of every non-resident attribute, then the record itself
        let mut all = Vec::new();
        for a in rec.attrs.iter().filter(|a| a_nonres(a)) {
            all.extend(nr_info(a)?.0);
        }
        self.free_runs(&all)?;
        let seq = rec.seq().wrapping_add(1).max(1);
        w16(&mut rec.head, 0x10, seq);
        let f = rec.flags() & !1;
        w16(&mut rec.head, 0x16, f);
        w16(&mut rec.head, 0x12, 0);
        self.write_rec(no, rec)?;
        self.free_record(no)
    }
}

fn i30() -> Vec<u16> {
    "$I30".encode_utf16().collect()
}

/// Sets the modification time (when given) and the "record changed" and access times in $STANDARD_INFORMATION.
fn set_times(rec: &mut Rec, mtime: Option<u64>, now: Option<u64>) {
    if let Some(i) = rec.find(SI, &[]) {
        let a = &mut rec.attrs[i];
        let vo = r16(a, 20) as usize;
        if let Some(m) = mtime.or(now) {
            w64(a, vo + 8, m);
        }
        if let Some(n) = now {
            w64(a, vo + 16, n);
            w64(a, vo + 24, n);
        }
    }
}

impl Fs for NtfsFs {
    fn kind(&self) -> &'static str {
        "NTFS"
    }
    fn writable(&self) -> bool {
        self.writable
    }
    fn label(&mut self) -> String {
        let Ok(rec) = self.read_rec(3) else { return String::new() };
        match rec.find(VOLNAME, &[]) {
            Some(i) => {
                let v = a_val(&rec.attrs[i]);
                String::from_utf16_lossy(&v.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
            }
            None => String::new(),
        }
    }
    fn serial(&self) -> String {
        format!("{:016x}", self.serial)
    }

    fn list(&mut self, path: &str) -> Result<Vec<FsEntry>> {
        let Some((no, rec)) = self.resolve(path)? else { return Err(not_found("folder not found")) };
        if !rec.is_dir() {
            return Err(not_found("not a folder"));
        }
        let mut out = Vec::new();
        for e in self.load_dir(&rec, no)? {
            let ns = e.key[65];
            let rno = e.fref & MASK48;
            if ns == 2 || (no == ROOT_DIR && rno < FIRST_USER) {
                continue; // the 8.3 twin of a long name; NTFS' own files
            }
            let is_dir = r32(&e.key, 56) & 0x1000_0000 != 0;
            out.push(FsEntry {
                name: String::from_utf16_lossy(&key_name(&e.key)),
                is_dir,
                size: if is_dir { 0 } else { r64(&e.key, 48) },
                mtime: unix_from_nt(r64(&e.key, 16)),
            });
        }
        Ok(out)
    }

    fn stat(&mut self, path: &str) -> Result<Option<FsEntry>> {
        if path.is_empty() {
            return Ok(Some(FsEntry { name: String::new(), is_dir: true, size: 0, mtime: 0 }));
        }
        let (dir, name) = split(path);
        let Some((no, rec)) = self.resolve(dir)? else { return Ok(None) };
        if !rec.is_dir() {
            return Ok(None);
        }
        let n: Vec<u16> = name.encode_utf16().collect();
        Ok(self.lookup(&rec, no, &n)?.map(|e| {
            let is_dir = r32(&e.key, 56) & 0x1000_0000 != 0;
            FsEntry { name: String::from_utf16_lossy(&key_name(&e.key)), is_dir, size: if is_dir { 0 } else { r64(&e.key, 48) }, mtime: unix_from_nt(r64(&e.key, 16)) }
        }))
    }

    fn read(&mut self, path: &str, off: u64, buf: &mut [u8]) -> Result<usize> {
        let Some((no, rec)) = self.resolve(path)? else { return Err(not_found("file not found")) };
        match self.attr_data(&rec, no, DATA, &[])? {
            None => Ok(0),
            Some(Data::Res(v)) => {
                let o = (off as usize).min(v.len());
                let n = buf.len().min(v.len() - o);
                buf[..n].copy_from_slice(&v[o..o + n]);
                Ok(n)
            }
            Some(Data::Nr { runs, size, init, flags, .. }) => {
                if flags & 0x0001 != 0 || flags & 0x4000 != 0 {
                    return Err(unsupported("compressed or encrypted files cannot be read"));
                }
                if off >= size {
                    return Ok(0);
                }
                let n = (buf.len() as u64).min(size - off) as usize;
                let real = (init.min(size).saturating_sub(off) as usize).min(n);
                nr_read(&mut self.s, self.cs, &runs, off, &mut buf[..real])?;
                buf[real..n].fill(0);
                Ok(n)
            }
        }
    }

    fn write_file(&mut self, path: &str, src: &mut dyn Read, mtime: i64) -> Result<u64> {
        let (dir, name) = split(path);
        let uname = valid_name(name)?;
        let Some((pno, prec)) = self.resolve(dir)? else { return Err(not_found("the target folder does not exist")) };
        if !prec.is_dir() {
            return Err(bad("the target is not a folder"));
        }
        let existing = self.lookup(&prec, pno, &uname)?;
        if let Some(e) = &existing {
            if r32(&e.key, 56) & 0x1000_0000 != 0 {
                return Err(already("a folder with this name exists"));
            }
            let rec = self.read_rec(e.fref & MASK48)?;
            self.check_plain(&rec)?;
        }
        self.check_plain(&prec)?;
        self.begin()?;
        let m = if mtime > 0 { nt_from_unix(mtime) } else { nt_now() };
        let r = (|| {
            let no = match existing {
                Some(e) => e.fref & MASK48,
                None => self.create_node(pno, &prec, &uname, false, m)?,
            };
            self.set_content(no, src, m)
        })();
        self.finish(r)
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        let (dir, name) = split(path);
        let uname = valid_name(name)?;
        let Some((pno, prec)) = self.resolve(dir)? else { return Err(not_found("the target folder does not exist")) };
        if !prec.is_dir() {
            return Err(bad("the target is not a folder"));
        }
        if self.lookup(&prec, pno, &uname)?.is_some() {
            return Err(already("this name exists"));
        }
        self.check_plain(&prec)?;
        self.begin()?;
        let r = self.create_node(pno, &prec, &uname, true, nt_now()).map(|_| ());
        self.finish(r)
    }

    fn remove(&mut self, path: &str) -> Result<()> {
        let Some((no, mut rec)) = self.resolve(path)? else { return Err(not_found("not found")) };
        if no < FIRST_USER {
            return Err(err("this is part of NTFS itself"));
        }
        self.check_plain(&rec)?;
        if rec.is_dir() && !self.load_dir(&rec, no)?.is_empty() {
            return Err(err("the folder is not empty"));
        }
        let parent = rec.find(FNAME, &[]).map(|i| r64(a_val(&rec.attrs[i]), 0) & MASK48).unwrap_or(ROOT_DIR);
        self.begin()?;
        let r = (|| {
            self.edit_dir(parent, nt_now(), |_, entries| {
                entries.retain(|e| e.fref & MASK48 != no);
                Ok(())
            })?;
            self.drop_node(no, &mut rec)
        })();
        self.finish(r)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let Some((no, mut rec)) = self.resolve(from)? else { return Err(not_found("not found")) };
        if no < FIRST_USER {
            return Err(err("this is part of NTFS itself"));
        }
        self.check_plain(&rec)?;
        let (dir, name) = split(to);
        let uname = valid_name(name)?;
        let Some((npno, nprec)) = self.resolve(dir)? else { return Err(not_found("the target folder does not exist")) };
        if let Some(e) = self.lookup(&nprec, npno, &uname)? {
            if e.fref & MASK48 != no {
                return Err(already("the target name exists"));
            }
        }
        // a folder cannot move into itself
        let mut up = npno;
        for _ in 0..4096 {
            if up == no {
                return Err(err("a folder cannot be moved into itself"));
            }
            if up == ROOT_DIR {
                break;
            }
            let r = self.read_rec(up)?;
            up = r.find(FNAME, &[]).map_or(ROOT_DIR, |i| r64(a_val(&r.attrs[i]), 0) & MASK48);
        }
        let old_parent = rec.find(FNAME, &[]).map_or(ROOT_DIR, |i| r64(a_val(&rec.attrs[i]), 0) & MASK48);
        self.begin()?;
        let r = (|| {
            let now = nt_now();
            let pref = self.parent_ref(npno)?;
            let i = rec.find(FNAME, &[]).ok_or_else(|| bad("the item has no name"))?;
            let mut v = a_val(&rec.attrs[i]).to_vec();
            let (flags, t) = (r32(&v, 56), [r64(&v, 8), r64(&v, 16), r64(&v, 24), r64(&v, 32)]);
            // sizes and times as Windows keeps them in the index: from the data and from $STANDARD_INFORMATION
            let (alloc, size) = if rec.is_dir() {
                (0, 0)
            } else {
                match self.attr_data(&rec, no, DATA, &[])? {
                    Some(Data::Res(d)) => (if d.is_empty() { 0 } else { al8(d.len()) as u64 }, d.len() as u64),
                    Some(Data::Nr { alloc, size, .. }) => (alloc, size),
                    None => (0, 0),
                }
            };
            let t = match rec.find(SI, &[]).map(|i| a_val(&rec.attrs[i])) {
                Some(si) if si.len() >= 32 => [t[0], r64(si, 8), r64(si, 16), r64(si, 24)],
                _ => t,
            };
            v = fn_value(pref, &uname, 0, flags, t, alloc, size);
            let id = a_id(&rec.attrs[i]);
            rec.attrs.retain(|a| a_ty(a) != FNAME);
            rec.put(build_res(FNAME, &[], id, 0, &v));
            w16(&mut rec.head, 0x12, 1); // one name left (a DOS twin, if there was one, is gone)
            set_times(&mut rec, None, Some(now));
            self.edit_dir(old_parent, now, |_, entries| {
                entries.retain(|e| e.fref & MASK48 != no);
                Ok(())
            })?;
            self.write_rec(no, &rec)?;
            let fref = no | (rec.seq() as u64) << 48;
            self.edit_dir(npno, now, |t, entries| {
                Self::insert_entry(entries, t, E { fref, key: v, child: None });
                Ok(())
            })
        })();
        self.finish(r)
    }

    fn free_total(&mut self) -> Result<(u64, u64)> {
        self.load_bmp()?;
        let v = self.bmp.as_ref().unwrap();
        let used = (0..self.total_clusters).filter(|&i| Self::bit(v, i)).count() as u64;
        Ok(((self.total_clusters - used) * self.cs, self.total_clusters * self.cs))
    }

    fn flush(&mut self) -> Result<()> {
        self.s.flush()
    }
}

#[cfg(test)]
#[path = "ntfs_hostile.rs"]
mod hostile;
