//! NTFS fast scan: build a search [`Index`] by reading the `$MFT` of a volume directly (read-only), instead of walking
//! the directory tree. Needs an elevated process (a volume handle). Parsing is separate from reading: [`Collector`]
//! eats raw file records and knows nothing about disks, so it is tested with synthetic records.
//!
//! Safety: the volume is opened `GENERIC_READ` with full sharing and only ever read.
use crate::walk::{index_attrs, unix_secs, Rules, WalkOptions, ATTR_RECALL_ON_DATA_ACCESS, ATTR_REPARSE};
use totality_index::Index;
use std::collections::VecDeque;
use std::fmt;
use std::fs::File;
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

#[derive(Debug)]
pub enum NtfsError {
    NeedsAdmin,
    NotNtfs,
    Cancelled,
    Corrupt(String),
    Io(io::Error),
}

impl fmt::Display for NtfsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NtfsError::NeedsAdmin => write!(f, "needs administrator rights"),
            NtfsError::NotNtfs => write!(f, "not an NTFS volume"),
            NtfsError::Cancelled => write!(f, "cancelled"),
            NtfsError::Corrupt(m) => write!(f, "unexpected MFT data: {m}"),
            NtfsError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for NtfsError {}

impl From<io::Error> for NtfsError {
    fn from(e: io::Error) -> Self {
        NtfsError::Io(e)
    }
}

/// What a scan did, for the compare tool and the diagnostics.
#[derive(Clone, Debug, Default)]
pub struct ScanStats {
    pub records: u64,
    pub in_use: u64,
    /// records whose update-sequence check failed (torn or corrupt): skipped
    pub corrupt: u64,
    pub bytes_read: u64,
    pub read_ms: u64,
    pub parse_ms: u64,
    pub assemble_ms: u64,
    pub total_ms: u64,
    pub items: usize,
    pub working_set_before: u64,
    pub working_set_after: u64,
}

// -- record parsing --------------------------------------------------------------------------------------
const SECTOR: usize = 512;
const IN_USE: u16 = 1;
const DIR: u16 = 2;
const HAS_SI: u16 = 4;
const HAS_DATA: u16 = 8;
/// NTFS keeps its own metafiles ($MFT, $Bitmap, ...) in the first 24 records.
const FIRST_USER_RECORD: u32 = 24;
const ROOT_RECORD: u32 = 5;

fn rd16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}
fn rd32(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4).map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()))
}
fn rd64(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8).map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap()))
}

/// Check and remove the update sequence array of a file record. `false` = not a usable record.
fn fixup(buf: &mut [u8]) -> bool {
    if buf.len() < 48 || &buf[0..4] != b"FILE" {
        return false;
    }
    let (off, count) = (rd16(buf, 4) as usize, rd16(buf, 6) as usize);
    if count == 0 || off + 2 * count > buf.len() || (count - 1) * SECTOR > buf.len() {
        return false;
    }
    let check = [buf[off], buf[off + 1]];
    for i in 1..count {
        let end = i * SECTOR - 2;
        if buf[end..end + 2] != check {
            return false;
        }
        let (a, b) = (buf[off + 2 * i], buf[off + 2 * i + 1]);
        buf[end] = a;
        buf[end + 1] = b;
    }
    true
}

/// One attribute of a file record (a bounds-checked slice).
struct Attr<'a> {
    ty: u32,
    b: &'a [u8],
}

impl<'a> Attr<'a> {
    fn non_resident(&self) -> bool {
        self.b[8] != 0
    }
    fn unnamed(&self) -> bool {
        self.b[9] == 0
    }
    fn content(&self) -> Option<&'a [u8]> {
        if self.non_resident() {
            return None;
        }
        let (size, off) = (rd32(self.b, 16) as usize, rd16(self.b, 20) as usize);
        self.b.get(off..off.checked_add(size)?)
    }
    fn starting_vcn(&self) -> u64 {
        rd64(self.b, 16)
    }
    fn real_size(&self) -> u64 {
        rd64(self.b, 48)
    }
    fn initialized(&self) -> u64 {
        rd64(self.b, 56)
    }
    fn runs(&self) -> Option<&'a [u8]> {
        self.b.get(rd16(self.b, 32) as usize..)
    }
}

/// The attributes of a fixed-up record. Stops at the end marker or at the first attribute that makes no sense, so bad
/// data can neither loop nor read out of bounds.
fn attrs(buf: &[u8]) -> impl Iterator<Item = Attr<'_>> {
    let used = rd32(buf, 0x18) as usize;
    let limit = if used >= 0x18 && used <= buf.len() { used } else { buf.len() };
    let mut off = rd16(buf, 0x14) as usize;
    std::iter::from_fn(move || {
        if off + 16 > limit {
            return None;
        }
        let (ty, len) = (rd32(buf, off), rd32(buf, off + 4) as usize);
        if ty == 0xFFFF_FFFF || len < 16 || off + len > limit {
            return None;
        }
        let a = Attr { ty, b: &buf[off..off + len] };
        off += (len + 7) & !7;
        Some(a)
    })
}

/// A piece of the `$MFT`'s data on the volume, in clusters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub vcn: u64,
    pub lcn: u64,
    pub len: u64,
}

/// Decode an NTFS run list starting at virtual cluster `start_vcn`.
pub fn decode_runs(b: &[u8], start_vcn: u64) -> Result<Vec<Extent>, String> {
    let (mut i, mut lcn, mut vcn) = (0usize, 0i64, start_vcn);
    let mut out = Vec::new();
    while i < b.len() {
        let h = b[i];
        if h == 0 {
            break;
        }
        i += 1;
        let (ls, os) = ((h & 15) as usize, (h >> 4) as usize);
        if ls == 0 || ls > 8 || os > 8 {
            return Err(format!("bad run header {h:#04x}"));
        }
        if i + ls + os > b.len() {
            return Err("truncated run list".into());
        }
        let mut len = 0u64;
        for (k, &x) in b[i..i + ls].iter().enumerate() {
            len |= (x as u64) << (8 * k);
        }
        i += ls;
        if os == 0 {
            return Err("sparse run".into());
        }
        let mut off = 0i64;
        for (k, &x) in b[i..i + os].iter().enumerate() {
            off |= (x as i64) << (8 * k);
        }
        if b[i + os - 1] & 0x80 != 0 && os < 8 {
            off |= -1i64 << (8 * os); // sign-extend
        }
        i += os;
        lcn = lcn.checked_add(off).filter(|l| *l >= 0).ok_or("run starts before the volume")?;
        if len == 0 {
            return Err("empty run".into());
        }
        out.push(Extent { vcn, lcn: lcn as u64, len });
        vcn = vcn.checked_add(len).ok_or("run list overflows")?;
    }
    Ok(out)
}

/// Unnamed non-resident `$DATA` of a fixed-up record: (its extents, real size, initialized size, starting vcn).
fn data_extents(buf: &[u8]) -> Option<(Vec<Extent>, u64, u64, u64)> {
    let a = attrs(buf).find(|a| a.ty == 0x80 && a.unnamed() && a.non_resident())?;
    let vcn = a.starting_vcn();
    let ext = decode_runs(a.runs()?, vcn).ok()?;
    Some((ext, a.real_size(), a.initialized(), vcn))
}

#[derive(Clone, Copy, Default)]
struct Info {
    seq: u16,
    flags: u16,
    attrs: u32,
    mtime: i64,
    size: u64,
}

struct NameEnt {
    record: u32,
    parent: u32,
    parent_seq: u16,
    off: u32,
    len: u16,
}

/// Turns raw file records into an [`Index`]. Feed it every record of the `$MFT` (in any order), then call `finish`.
pub struct Collector {
    info: Vec<Info>,
    names: Vec<NameEnt>,
    blob: String,
    /// attributes carried by extension records: (base record, file attributes, mtime) and (base record, size)
    ext_si: Vec<(u32, u32, i64)>,
    ext_data: Vec<(u32, u64)>,
    /// `$DATA` pieces of the `$MFT` itself found in its extension records (a fragmented MFT)
    mft_pieces: Vec<Extent>,
    pub stats: ScanStats,
}

impl Collector {
    pub fn new(expected_records: usize) -> Collector {
        Collector {
            info: vec![Info::default(); expected_records],
            names: Vec::with_capacity(expected_records / 2),
            blob: String::with_capacity(expected_records * 8),
            ext_si: Vec::new(),
            ext_data: Vec::new(),
            mft_pieces: Vec::new(),
            stats: ScanStats::default(),
        }
    }

    /// Parse one file record (`buf` is modified: the update sequence fixups are applied).
    pub fn feed(&mut self, record_no: u64, buf: &mut [u8]) {
        self.stats.records += 1;
        if record_no >= u32::MAX as u64 || buf.len() < 48 || &buf[0..4] != b"FILE" {
            return;
        }
        if !fixup(buf) {
            self.stats.corrupt += 1;
            return;
        }
        let hflags = rd16(buf, 0x16);
        if hflags & 1 == 0 {
            return;
        }
        self.stats.in_use += 1;
        let base_raw = rd64(buf, 0x20);
        let base = (base_raw != 0).then_some(base_raw & 0xFFFF_FFFF_FFFF);
        if base.is_some_and(|b| b >= u32::MAX as u64) {
            return;
        }
        let rec = record_no as u32;
        let owner = base.map_or(rec, |b| b as u32);
        let (mut si, mut size): (Option<(u32, i64)>, Option<u64>) = (None, None);
        let first_name = self.names.len();
        for a in attrs(buf) {
            match a.ty {
                0x10 => {
                    if let Some(c) = a.content().filter(|c| c.len() >= 36) {
                        si = Some((rd32(c, 32), unix_secs(rd64(c, 8))));
                    }
                }
                0x30 => {
                    let Some(c) = a.content().filter(|c| c.len() >= 66) else { continue };
                    let (n, ns) = (c[64] as usize, c[65]);
                    if ns == 2 || n == 0 || 66 + 2 * n > c.len() {
                        continue; // the 8.3 alias, or nonsense
                    }
                    let pref = rd64(c, 0);
                    let parent = pref & 0xFFFF_FFFF_FFFF;
                    if parent >= u32::MAX as u64 {
                        continue;
                    }
                    let off = self.blob.len();
                    let units = c[66..66 + 2 * n].chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]]));
                    self.blob.extend(char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')));
                    let len = self.blob.len() - off;
                    let dup = self.names[first_name..].iter().any(|e| e.parent == parent as u32 && self.blob[e.off as usize..e.off as usize + e.len as usize] == self.blob[off..]);
                    if dup || len > u16::MAX as usize || off > u32::MAX as usize {
                        self.blob.truncate(off);
                        continue;
                    }
                    self.names.push(NameEnt { record: owner, parent: parent as u32, parent_seq: (pref >> 48) as u16, off: off as u32, len: len as u16 });
                }
                0x80 if a.unnamed() => {
                    if a.non_resident() {
                        if a.starting_vcn() == 0 {
                            size = Some(a.real_size());
                        }
                        if base == Some(0) {
                            if let Ok(e) = decode_runs(a.runs().unwrap_or(&[]), a.starting_vcn()) {
                                self.mft_pieces.extend(e);
                            }
                        }
                    } else if let Some(c) = a.content() {
                        size = Some(c.len() as u64);
                    }
                }
                _ => {}
            }
        }
        match base {
            None => {
                let mut flags = IN_USE;
                if hflags & 2 != 0 {
                    flags |= DIR;
                }
                let mut inf = Info { seq: rd16(buf, 0x10), flags, ..Default::default() };
                if let Some((a, m)) = si {
                    inf.flags |= HAS_SI;
                    inf.attrs = a;
                    inf.mtime = m;
                }
                if let Some(s) = size {
                    inf.flags |= HAS_DATA;
                    inf.size = s;
                }
                if rec as usize >= self.info.len() {
                    self.info.resize(rec as usize + 1, Info::default());
                }
                self.info[rec as usize] = inf;
            }
            Some(_) => {
                if let Some((a, m)) = si {
                    self.ext_si.push((owner, a, m));
                }
                if let Some(s) = size {
                    self.ext_data.push((owner, s));
                }
            }
        }
    }

    /// Assemble the index: walk down from the root directory so every parent gets its id before its children.
    /// `root_path` (`C:\`) is only used to match path-style exclusions.
    pub fn finish(mut self, uuid: &str, xid: u64, root_path: &str, opts: &WalkOptions, cancelled: &(dyn Fn() -> bool + Sync)) -> Result<Index, NtfsError> {
        for (b, a, m) in std::mem::take(&mut self.ext_si) {
            if let Some(i) = self.info.get_mut(b as usize).filter(|i| i.flags & (IN_USE | HAS_SI) == IN_USE) {
                i.flags |= HAS_SI;
                i.attrs = a;
                i.mtime = m;
            }
        }
        for (b, s) in std::mem::take(&mut self.ext_data) {
            if let Some(i) = self.info.get_mut(b as usize).filter(|i| i.flags & (IN_USE | HAS_DATA) == IN_USE) {
                i.flags |= HAS_DATA;
                i.size = s;
            }
        }
        let n = self.info.len();
        if n <= ROOT_RECORD as usize || self.info[ROOT_RECORD as usize].flags & (IN_USE | DIR) != IN_USE | DIR {
            return Err(NtfsError::Corrupt("root directory record missing".into()));
        }
        // names grouped by parent (counting sort)
        let mut start = vec![0u32; n + 1];
        for e in &self.names {
            if (e.parent as usize) < n {
                start[e.parent as usize + 1] += 1;
            }
        }
        for i in 0..n {
            start[i + 1] += start[i];
        }
        let mut fill = start.clone();
        let mut list = vec![0u32; start[n] as usize];
        for (k, e) in self.names.iter().enumerate() {
            if (e.parent as usize) < n {
                list[fill[e.parent as usize] as usize] = k as u32;
                fill[e.parent as usize] += 1;
            }
        }
        drop(fill);

        let rules = Rules::new(opts);
        let with_paths = rules.has_paths();
        let mut ix = Index::new(uuid, xid);
        // every name is a candidate item: reserve once instead of growing by doubling
        ix.reserve(opts.size_hint.unwrap_or((self.names.len(), self.blob.len(), self.blob.len() + self.names.len())));
        ix.built_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let mut visited = vec![false; n];
        visited[ROOT_RECORD as usize] = true;
        let mut queue: VecDeque<(u32, u32, Option<String>, bool)> = VecDeque::new();
        queue.push_back((ROOT_RECORD, 0, with_paths.then(|| root_path.to_string()), true));
        let mut dirs = 0u32;
        while let Some((dir, id, path, at_root)) = queue.pop_front() {
            dirs += 1;
            if dirs % 2048 == 0 && cancelled() {
                return Err(NtfsError::Cancelled);
            }
            let dir_seq = self.info[dir as usize].seq;
            for &k in &list[start[dir as usize] as usize..start[dir as usize + 1] as usize] {
                let e = &self.names[k as usize];
                let child = e.record;
                if child < FIRST_USER_RECORD || child as usize >= n || e.parent_seq != dir_seq {
                    continue;
                }
                let ci = self.info[child as usize];
                if ci.flags & IN_USE == 0 || (!rules.hidden && ci.attrs & (crate::walk::ATTR_HIDDEN | crate::walk::ATTR_SYSTEM) != 0) {
                    continue;
                }
                let name = &self.blob[e.off as usize..e.off as usize + e.len as usize];
                let is_dir = ci.flags & DIR != 0;
                let child_path = path.as_ref().map(|p| format!("{}\\{}", p.trim_end_matches('\\'), name));
                if is_dir && rules.skipped(name, Path::new(child_path.as_deref().unwrap_or("")), at_root) {
                    continue;
                }
                if is_dir {
                    if visited[child as usize] {
                        continue; // reachable twice: corrupt, do not loop
                    }
                    visited[child as usize] = true;
                }
                let cid = ix.add_attrs(id, name, is_dir, if is_dir { 0 } else { ci.size }, ci.mtime, index_attrs(ci.attrs));
                // On disk 0x40000 means "has extended attributes" (WSL, git), not RECALL_ON_OPEN: Windows hides that bit
                // from find-data, so the walk enters such folders and so must we. Real cloud placeholders are reparse points.
                if is_dir && ci.attrs & (ATTR_REPARSE | ATTR_RECALL_ON_DATA_ACCESS) == 0 {
                    queue.push_back((child, cid, child_path, false));
                }
            }
        }
        Ok(ix)
    }
}

// -- where the MFT lives -----------------------------------------------------------------------------------
struct Chunk {
    offset: u64,
    len: u64,
    first_record: u64,
}

/// Cut `extents` into reads of at most `chunk` bytes, each inside one extent, a whole number of records long, and
/// not beyond the first `valid` bytes of the MFT.
fn plan_chunks(extents: &[Extent], bpc: u64, rec: u64, valid: u64, chunk: u64) -> Vec<Chunk> {
    let unit = bpc.max(rec);
    let chunk = (chunk / unit * unit).max(unit);
    let mut out = Vec::new();
    for e in extents {
        let logical = e.vcn * bpc;
        let bytes = (e.len * bpc).min(valid.saturating_sub(logical)) / rec * rec;
        let mut done = 0;
        while done < bytes {
            let len = chunk.min(bytes - done);
            out.push(Chunk { offset: e.lcn * bpc + done, len, first_record: (logical + done) / rec });
            done += len;
        }
    }
    out
}

/// Do the extents cover the first `valid` bytes of the MFT without a gap?
fn covers(extents: &[Extent], bpc: u64, valid: u64) -> bool {
    let mut sorted: Vec<&Extent> = extents.iter().collect();
    sorted.sort_by_key(|e| e.vcn);
    let mut next = 0u64;
    for e in sorted {
        if e.vcn > next {
            break;
        }
        next = next.max(e.vcn + e.len);
    }
    next * bpc >= valid
}

// -- volume ------------------------------------------------------------------------------------------------
struct Volume {
    file: File,
    bps: u64,
    bpc: u64,
    rec: u64,
    valid: u64,
    mft_offset: u64,
}

const FSCTL_GET_NTFS_VOLUME_DATA: u32 = 0x0009_0064;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_INVALID_FUNCTION: u32 = 1;
const CHUNK_BYTES: u64 = 8 << 20;

/// `Some("C:")` when `root` is exactly a drive root such as `C:\`.
pub fn drive_of_root(root: &Path) -> Option<String> {
    let s = root.to_string_lossy();
    let b = s.as_bytes();
    let ok = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && s[2..].chars().all(|c| c == '\\' || c == '/');
    ok.then(|| format!("{}:", (b[0] as char).to_ascii_uppercase()))
}

impl Volume {
    fn open(drive: &str) -> Result<Volume, NtfsError> {
        let letter = drive_of_root(Path::new(drive)).ok_or(NtfsError::NotNtfs)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(7)
            .open(format!(r"\\.\{letter}"))
            .map_err(|e| if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) { NtfsError::NeedsAdmin } else { NtfsError::Io(e) })?;
        let mut d = [0u8; 256];
        super::ioctl(file.as_raw_handle() as _, FSCTL_GET_NTFS_VOLUME_DATA, None, &mut d).map_err(|e| if e == ERROR_INVALID_FUNCTION { NtfsError::NotNtfs } else { NtfsError::Io(io::Error::from_raw_os_error(e as i32)) })?;
        let (bps, bpc, rec) = (rd32(&d, 40) as u64, rd32(&d, 44) as u64, rd32(&d, 48) as u64);
        let (valid, lcn) = (rd64(&d, 56), rd64(&d, 64));
        let pow2 = |x: u64| x.is_power_of_two();
        if !pow2(bps) || !pow2(bpc) || !pow2(rec) || bps < 512 || bpc < bps || !(512..=65536).contains(&rec) || valid == 0 || (lcn as i64) <= 0 {
            return Err(NtfsError::Corrupt(format!("odd volume geometry (sector {bps}, cluster {bpc}, record {rec})")));
        }
        Ok(Volume { file, bps, bpc, rec, valid: valid / rec * rec, mft_offset: lcn * bpc })
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut done = 0;
        while done < buf.len() {
            let n = self.file.seek_read(&mut buf[done..], offset + done as u64)?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "volume ended inside the MFT"));
            }
            done += n;
        }
        Ok(())
    }
}

/// Scan `drive` (`C:`). Same index a walk would build (same exclusions, attributes, sizes, mtimes), read-only.
pub fn scan(drive: &str, uuid: &str, xid: u64, opts: &WalkOptions, cancelled: &(dyn Fn() -> bool + Sync), progress: &(dyn Fn(usize) + Sync)) -> Result<Index, NtfsError> {
    scan_with_stats(drive, uuid, xid, opts, cancelled, progress).map(|(i, _)| i)
}

/// [`scan`] plus timings and counters.
pub fn scan_with_stats(drive: &str, uuid: &str, xid: u64, opts: &WalkOptions, cancelled: &(dyn Fn() -> bool + Sync), progress: &(dyn Fn(usize) + Sync)) -> Result<(Index, ScanStats), NtfsError> {
    let t0 = Instant::now();
    let ws0 = super::working_set_bytes();
    if opts.low_priority {
        super::lower_thread_priority();
    }
    let vol = Volume::open(drive)?;

    // record 0 is the $MFT itself: its data runs say where the rest lives
    let mut r0 = vec![0u8; vol.rec.next_multiple_of(vol.bps) as usize];
    vol.read_at(vol.mft_offset, &mut r0)?;
    r0.truncate(vol.rec as usize);
    if !fixup(&mut r0) {
        return Err(NtfsError::Corrupt("record 0 failed its integrity check".into()));
    }
    let (mut extents, _real, init, _) = data_extents(&r0).ok_or_else(|| NtfsError::Corrupt("record 0 has no readable $DATA runs".into()))?;
    let valid = if init > 0 { vol.valid.min(init / vol.rec * vol.rec) } else { vol.valid };

    let mut col = Collector::new((valid / vol.rec) as usize);
    let (mut planned, mut bytes_read) = (0usize, 0u64);
    let (read_ns, mut parse_ns) = (std::sync::atomic::AtomicU64::new(0), 0u128);
    let mut last_report = 0u64;
    while planned < extents.len() {
        let chunks = plan_chunks(&extents[planned..], vol.bpc, vol.rec, valid, CHUNK_BYTES);
        planned = extents.len();
        let (tx, rx) = sync_channel::<io::Result<(u64, Vec<u8>)>>(2);
        let res: Result<(), NtfsError> = std::thread::scope(|s| {
            let vol = &vol;
            let read_ns = &read_ns;
            let low = opts.low_priority;
            s.spawn(move || {
                if low {
                    super::lower_thread_priority();
                }
                for c in &chunks {
                    let t = Instant::now();
                    let mut buf = vec![0u8; c.len as usize];
                    let r = vol.read_at(c.offset, &mut buf).map(|_| (c.first_record, buf));
                    read_ns.fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
                    let failed = r.is_err();
                    if tx.send(r).is_err() || failed {
                        return;
                    }
                }
            });
            for msg in rx {
                if cancelled() {
                    return Err(NtfsError::Cancelled);
                }
                let (first, mut buf) = msg?;
                bytes_read += buf.len() as u64;
                let t = Instant::now();
                for (i, r) in buf.chunks_exact_mut(vol.rec as usize).enumerate() {
                    col.feed(first + i as u64, r);
                }
                parse_ns += t.elapsed().as_nanos();
                if col.stats.records - last_report >= 50_000 {
                    last_report = col.stats.records;
                    progress(last_report as usize);
                }
            }
            Ok(())
        });
        res?;
        // a fragmented MFT lists further pieces of itself in extension records of record 0: read those too
        for p in std::mem::take(&mut col.mft_pieces) {
            if !extents.iter().any(|e| e.vcn == p.vcn) {
                extents.push(p);
            }
        }
    }
    if !covers(&extents, vol.bpc, valid) {
        return Err(NtfsError::Corrupt("the MFT run list does not cover its valid data".into()));
    }
    progress(col.stats.records as usize);

    let t_asm = Instant::now();
    let mut stats = std::mem::take(&mut col.stats);
    let ix = col.finish(uuid, xid, &format!("{drive}\\"), opts, cancelled)?;
    stats.bytes_read = bytes_read;
    stats.read_ms = read_ns.load(std::sync::atomic::Ordering::Relaxed) / 1_000_000;
    stats.parse_ms = (parse_ns / 1_000_000) as u64;
    stats.assemble_ms = t_asm.elapsed().as_millis() as u64;
    stats.total_ms = t0.elapsed().as_millis() as u64;
    stats.items = ix.count();
    stats.working_set_before = ws0;
    stats.working_set_after = super::working_set_bytes();
    Ok((ix, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FT_EPOCH: u64 = 11_644_473_600;
    fn ft(unix: i64) -> u64 {
        (unix as u64 + FT_EPOCH) * 10_000_000
    }
    fn no_cancel() -> bool {
        false
    }
    fn align8(n: usize) -> usize {
        (n + 7) & !7
    }

    /// Builds a file record the way NTFS stores it (header, update sequence array with fixups applied, attributes).
    struct Rec {
        buf: Vec<u8>,
        off: usize,
        usa_count: usize,
    }

    impl Rec {
        fn new(size: usize, flags: u16, seq: u16, base: u64) -> Rec {
            let usa_count = size / SECTOR + 1;
            let mut buf = vec![0u8; size];
            buf[0..4].copy_from_slice(b"FILE");
            buf[4..6].copy_from_slice(&0x30u16.to_le_bytes());
            buf[6..8].copy_from_slice(&(usa_count as u16).to_le_bytes());
            buf[0x10..0x12].copy_from_slice(&seq.to_le_bytes());
            let first = align8(0x30 + 2 * usa_count);
            buf[0x14..0x16].copy_from_slice(&(first as u16).to_le_bytes());
            buf[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
            buf[0x1C..0x20].copy_from_slice(&(size as u32).to_le_bytes());
            buf[0x20..0x28].copy_from_slice(&base.to_le_bytes());
            Rec { buf, off: first, usa_count }
        }

        fn attr(&mut self, ty: u32, non_resident: bool, name: &str, header: usize, body: &[u8], fill: impl FnOnce(&mut [u8])) -> &mut Rec {
            let nlen = name.encode_utf16().count();
            let content_off = if non_resident { header } else { align8(header + 2 * nlen) };
            let len = align8(content_off + body.len());
            let a = &mut self.buf[self.off..self.off + len];
            a[0..4].copy_from_slice(&ty.to_le_bytes());
            a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
            a[8] = non_resident as u8;
            a[9] = nlen as u8;
            a[10..12].copy_from_slice(&(header as u16).to_le_bytes());
            for (i, u) in name.encode_utf16().enumerate() {
                a[header + 2 * i..header + 2 * i + 2].copy_from_slice(&u.to_le_bytes());
            }
            if !non_resident {
                a[16..20].copy_from_slice(&(body.len() as u32).to_le_bytes());
                a[20..22].copy_from_slice(&(content_off as u16).to_le_bytes());
                a[content_off..content_off + body.len()].copy_from_slice(body);
            } else {
                a[32..34].copy_from_slice(&64u16.to_le_bytes());
                a[64..64 + body.len()].copy_from_slice(body);
            }
            fill(a);
            self.off += len;
            self
        }

        fn si(&mut self, attrs: u32, mtime: i64) -> &mut Rec {
            let mut c = vec![0u8; 72];
            c[8..16].copy_from_slice(&ft(mtime).to_le_bytes());
            c[32..36].copy_from_slice(&attrs.to_le_bytes());
            self.attr(0x10, false, "", 24, &c, |_| {})
        }

        fn name(&mut self, parent: u64, pseq: u16, ns: u8, name: &str) -> &mut Rec {
            let units: Vec<u16> = name.encode_utf16().collect();
            let mut c = vec![0u8; 66 + 2 * units.len()];
            c[0..8].copy_from_slice(&(parent | (pseq as u64) << 48).to_le_bytes());
            c[64] = units.len() as u8;
            c[65] = ns;
            for (i, u) in units.iter().enumerate() {
                c[66 + 2 * i..68 + 2 * i].copy_from_slice(&u.to_le_bytes());
            }
            self.attr(0x30, false, "", 24, &c, |_| {})
        }

        fn data(&mut self, size: usize) -> &mut Rec {
            self.attr(0x80, false, "", 24, &vec![7u8; size], |_| {})
        }

        fn ads(&mut self, name: &str, size: usize) -> &mut Rec {
            self.attr(0x80, false, name, 24, &vec![7u8; size], |_| {})
        }

        fn big_data(&mut self, vcn: u64, real: u64, runs: &[u8]) -> &mut Rec {
            self.attr(0x80, true, "", 64, runs, |a| {
                a[16..24].copy_from_slice(&vcn.to_le_bytes());
                a[48..56].copy_from_slice(&real.to_le_bytes());
                a[56..64].copy_from_slice(&real.to_le_bytes());
            })
        }

        fn done(&mut self) -> Vec<u8> {
            let mut b = self.buf.clone();
            b[self.off..self.off + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            let used = self.off + 8;
            b[0x18..0x1C].copy_from_slice(&(used as u32).to_le_bytes());
            let check = [0x34, 0x12];
            b[0x30..0x32].copy_from_slice(&check);
            for i in 1..self.usa_count {
                let end = i * SECTOR - 2;
                let orig = [b[end], b[end + 1]];
                b[0x30 + 2 * i..0x32 + 2 * i].copy_from_slice(&orig);
                b[end..end + 2].copy_from_slice(&check);
            }
            b
        }
    }

    fn file(size: usize, parent: u64, pseq: u16, name: &str) -> Rec {
        let mut r = Rec::new(size, 1, 1, 0);
        r.si(0x20, 1_700_000_000).name(parent, pseq, 1, name);
        r
    }
    fn dir(size: usize, seq: u16, parent: u64, pseq: u16, name: &str) -> Rec {
        let mut r = Rec::new(size, 3, seq, 0);
        r.si(0x10, 1_600_000_000).name(parent, pseq, 1, name);
        r
    }

    fn listing(ix: &Index) -> Vec<(String, bool, u64)> {
        let mut v: Vec<_> = (1..=ix.count() as u32).map(|i| (ix.path(i), ix.is_dir(i), ix.meta(i).0)).collect();
        v.sort();
        v
    }

    // -- run lists --
    #[test]
    fn runs_single_and_multiple() {
        let r = decode_runs(&[0x21, 0x18, 0x34, 0x12, 0x00], 0).unwrap();
        assert_eq!(r, vec![Extent { vcn: 0, lcn: 0x1234, len: 0x18 }]);
        // second run: 0x10 clusters, offset -0x100 relative to the first
        let r = decode_runs(&[0x21, 0x18, 0x34, 0x12, 0x21, 0x10, 0x00, 0xFF, 0x00], 5).unwrap();
        assert_eq!(r[0].vcn, 5);
        assert_eq!(r[1], Extent { vcn: 5 + 0x18, lcn: 0x1234 - 0x100, len: 0x10 });
    }

    #[test]
    fn runs_errors() {
        assert!(decode_runs(&[0x01, 0x10, 0x00], 0).unwrap_err().contains("sparse"));
        assert!(decode_runs(&[0x21, 0x10], 0).unwrap_err().contains("truncated"));
        assert!(decode_runs(&[0x21, 0x18, 0x34, 0x12, 0x21, 0x10, 0x00, 0x80, 0x00], 0).is_err(), "negative lcn");
        assert!(decode_runs(&[0x00, 0x21, 0x01, 0x01], 0).unwrap().is_empty(), "terminator first");
        assert!(decode_runs(&[], 0).unwrap().is_empty());
        assert!(decode_runs(&[0x91, 0x01, 0x01], 0).is_err());
    }

    // -- fixups --
    #[test]
    fn fixups_restore_bytes_and_reject_torn_records() {
        let mut r = file(1024, 5, 5, "a.txt");
        r.buf[510] = 0xAA; // will be saved into the array and restored
        r.buf[1022] = 0xBB;
        let mut good = r.done();
        assert!(fixup(&mut good));
        assert_eq!((good[510], good[511], good[1022], good[1023]), (0xAA, 0, 0xBB, 0));
        for torn in [510, 1022] {
            let mut bad = r.done();
            bad[torn] ^= 0xFF;
            assert!(!fixup(&mut bad));
        }
        let mut c = Collector::new(30);
        let mut bad = r.done();
        bad[1022] = 0;
        c.feed(25, &mut bad);
        assert_eq!(c.stats.corrupt, 1);
    }

    #[test]
    fn fixup_rejects_garbage_headers() {
        let base = file(1024, 5, 5, "a").done();
        for (off, v) in [(6usize, 0u16), (6, 5000), (4, 1020), (4, 0xFFFF)] {
            let mut b = base.clone();
            b[off..off + 2].copy_from_slice(&v.to_le_bytes());
            assert!(!fixup(&mut b), "{off} {v}");
        }
        assert!(!fixup(&mut [0u8; 10]));
        assert!(!fixup(&mut vec![0u8; 1024]));
    }

    // -- record parsing --
    fn one_file_volume(r: &mut Rec, record_no: u64, opts: &WalkOptions) -> Vec<(String, bool, u64)> {
        let mut c = Collector::new(40);
        c.feed(5, &mut dir(1024, 5, 5, 5, ".").done());
        c.feed(record_no, &mut r.done());
        listing(&c.finish("u", 1, r"X:\", opts, &no_cancel).unwrap())
    }

    #[test]
    fn parses_times_attrs_and_namespaces() {
        let mut c = Collector::new(40);
        c.feed(5, &mut dir(1024, 5, 5, 5, ".").done());
        let mut r = Rec::new(1024, 1, 1, 0);
        r.si(0x2 | 0x1, 1_650_000_000).name(5, 5, 2, "SHORT~1.TXT").name(5, 5, 3, "both.txt").data(11);
        c.feed(30, &mut r.done());
        let mut p = Rec::new(1024, 1, 1, 0);
        p.si(0x4, 5).name(5, 5, 0, "posix.txt").name(5, 5, 2, "DOSONLY.TXT");
        c.feed(31, &mut p.done());
        let ix = c.finish("u", 1, r"X:\", &WalkOptions::default(), &no_cancel).unwrap();
        assert_eq!(listing(&ix), vec![("both.txt".into(), false, 11), ("posix.txt".into(), false, 0)]);
        let id = ix.find("both.txt").unwrap();
        assert_eq!(ix.meta(id).1, 1_650_000_000);
        assert_eq!(ix.attrs(id), totality_index::ATTR_HIDDEN | totality_index::ATTR_READONLY);
        assert_eq!(ix.attrs(ix.find("posix.txt").unwrap()), totality_index::ATTR_SYSTEM);
    }

    #[test]
    fn data_resident_nonresident_and_streams() {
        let nr = one_file_volume(file(1024, 5, 5, "big").big_data(0, 5_000_000, &[0x11, 0x10, 0x20, 0x00]), 30, &WalkOptions::default());
        assert_eq!(nr, vec![("big".into(), false, 5_000_000)]);
        // a continuation piece (starting vcn > 0) must not provide the size
        let cont = one_file_volume(file(1024, 5, 5, "frag").big_data(8, 999, &[0x11, 0x10, 0x20, 0x00]), 30, &WalkOptions::default());
        assert_eq!(cont, vec![("frag".into(), false, 0)]);
        let ads = one_file_volume(file(1024, 5, 5, "s.txt").data(3).ads("Zone.Identifier", 40), 30, &WalkOptions::default());
        assert_eq!(ads, vec![("s.txt".into(), false, 3)]);
        let only_ads = one_file_volume(file(1024, 5, 5, "s.txt").ads("x", 40), 30, &WalkOptions::default());
        assert_eq!(only_ads, vec![("s.txt".into(), false, 0)]);
        let d = one_file_volume(&mut dir(1024, 1, 5, 5, "d"), 30, &WalkOptions::default());
        assert_eq!(d, vec![("d".into(), true, 0)]);
    }

    #[test]
    fn works_with_4096_byte_records() {
        let mut c = Collector::new(40);
        c.feed(5, &mut dir(4096, 5, 5, 5, ".").done());
        c.feed(24, &mut dir(4096, 1, 5, 5, "d").done());
        c.feed(25, &mut file(4096, 24, 1, "f.txt").data(10).done());
        let ix = c.finish("u", 1, r"X:\", &WalkOptions::default(), &no_cancel).unwrap();
        assert_eq!(listing(&ix), vec![("d".into(), true, 0), ("d/f.txt".into(), false, 10)]);
    }

    // -- a whole little volume --
    fn mini_volume() -> Collector {
        let mut c = Collector::new(8);
        let root = 5u64;
        c.feed(5, &mut dir(1024, 5, 5, 5, ".").done());
        c.feed(3, &mut file(1024, root, 5, "$Bitmap").data(1).done()); // metafile
        c.feed(24, &mut dir(1024, 1, root, 5, "docs").done());
        c.feed(25, &mut file(1024, 24, 1, "a.txt").data(5).done());
        c.feed(26, &mut file(1024, 24, 1, "big.bin").big_data(0, 5_000_000, &[0x11, 0x10, 0x20, 0x00]).done());
        // hard link: one record, two names
        let mut hl = file(1024, 24, 1, "link1");
        hl.name(root, 5, 1, "link2").data(7);
        c.feed(27, &mut hl.done());
        // DOS + Win32 pair is one logical name
        let mut dn = Rec::new(1024, 1, 1, 0);
        dn.si(0x20, 1).name(root, 5, 2, "LONGFI~1.TXT").name(root, 5, 1, "long file name.txt").data(2);
        c.feed(28, &mut dn.done());
        let mut del = Rec::new(1024, 0, 1, 0);
        del.si(0x20, 1).name(root, 5, 1, "deleted.txt");
        c.feed(29, &mut del.done());
        c.feed(30, &mut file(1024, 99, 1, "orphan.txt").done());
        c.feed(31, &mut file(1024, 24, 9, "stale.txt").done());
        let mut hid = Rec::new(1024, 1, 1, 0);
        hid.si(0x2, 1).name(root, 5, 1, "hid.txt").data(1);
        c.feed(32, &mut hid.done());
        c.feed(33, &mut dir(1024, 1, root, 5, "$Recycle.Bin").done());
        c.feed(34, &mut file(1024, 33, 1, "trash.txt").done());
        let mut junc = Rec::new(1024, 3, 1, 0);
        junc.si(0x10 | 0x400, 1).name(root, 5, 1, "junc");
        c.feed(35, &mut junc.done());
        c.feed(36, &mut file(1024, 35, 1, "bogus.txt").done());
        // base record without data; its extension record adds a name and the size (and arrives BEFORE the base)
        let mut ext = Rec::new(1024, 1, 1, 37 | 1 << 48);
        ext.name(24, 1, 1, "ext-alias.txt").data(42);
        c.feed(38, &mut ext.done());
        let mut base = Rec::new(1024, 1, 1, 0);
        base.si(0x20, 77).name(root, 5, 1, "ext.txt");
        c.feed(37, &mut base.done());
        // an extension whose base is deleted adds nothing
        let mut ext2 = Rec::new(1024, 1, 1, 29 | 1 << 48);
        ext2.name(root, 5, 1, "ghost.txt");
        c.feed(39, &mut ext2.done());
        c.feed(40, &mut file(1024, 24, 1, "s.txt").data(3).ads("Zone.Identifier", 40).done());
        c.feed(41, &mut dir(1024, 1, 24, 1, "node_modules").done());
        c.feed(42, &mut file(1024, 41, 1, "x.js").data(1).done());
        // a directory that two parents claim: only the first is taken
        let mut twice = dir(1024, 1, root, 5, "twice");
        twice.name(24, 1, 1, "twice-again");
        c.feed(43, &mut twice.done());
        c.feed(44, &mut file(1024, 43, 1, "inside").data(4).done());
        c.feed(45, &mut file(1024, 24, 1, "Ünï ✓.txt").data(6).done());
        // a folder with extended attributes (SI bit 0x40000, e.g. made by git/WSL) is a normal folder
        let mut ea = Rec::new(1024, 3, 1, 0);
        ea.si(0x40000, 1).name(root, 5, 0, "ea");
        c.feed(46, &mut ea.done());
        c.feed(47, &mut file(1024, 46, 1, "in-ea").data(9).done());
        c
    }

    fn expect_default() -> Vec<(String, bool, u64)> {
        let mut v: Vec<(String, bool, u64)> = [
            ("docs", true, 0),
            ("docs/Ünï ✓.txt", false, 6),
            ("docs/a.txt", false, 5),
            ("docs/big.bin", false, 5_000_000),
            ("docs/ext-alias.txt", false, 42),
            ("docs/link1", false, 7),
            ("docs/node_modules", true, 0),
            ("docs/node_modules/x.js", false, 1),
            ("docs/s.txt", false, 3),
            ("ea", true, 0),
            ("ea/in-ea", false, 9),
            ("ext.txt", false, 42),
            ("hid.txt", false, 1),
            ("junc", true, 0),
            ("link2", false, 7),
            ("long file name.txt", false, 2),
            // dir 43 is claimed by the root and by docs: BFS reaches the root's name first, the alias is dropped
            ("twice", true, 0),
            ("twice/inside", false, 4),
        ]
        .iter()
        .map(|(p, d, s)| (p.to_string(), *d, *s))
        .collect();
        v.sort();
        v
    }

    #[test]
    fn mini_volume_matches_expected_set() {
        let ix = mini_volume().finish("u", 1, r"X:\", &WalkOptions::default(), &no_cancel).unwrap();
        let got = listing(&ix);
        assert_eq!(got, expect_default());
        // save/load proves parent ids < child ids
        let f = std::env::temp_dir().join(format!("totality-ntfs-{}.bin", std::process::id()));
        ix.save(&f).unwrap();
        assert!(Index::load(&f).is_ok());
        let _ = std::fs::remove_file(&f);
        let id = ix.find("ext.txt").unwrap();
        assert_eq!(ix.meta(id).1, 77);
        assert_eq!(ix.meta(ix.find("docs/a.txt").unwrap()).1, 1_700_000_000);
        assert!(ix.is_dir(ix.find("junc").unwrap()));
    }

    #[test]
    fn exclusions_and_hidden_like_the_walk() {
        let opts = WalkOptions { exclude: vec!["Node_Modules".into()], include_hidden: false, ..Default::default() };
        let got = listing(&mini_volume().finish("u", 1, r"X:\", &opts, &no_cancel).unwrap());
        assert!(!got.iter().any(|(p, _, _)| p.contains("node_modules") || p == "hid.txt"), "{got:?}");
        // path exclusion needs the folder path: X:\docs
        let opts = WalkOptions { exclude: vec![r"x:\DOCS".into()], ..Default::default() };
        let got = listing(&mini_volume().finish("u", 1, r"X:\", &opts, &no_cancel).unwrap());
        assert!(!got.iter().any(|(p, _, _)| p.starts_with("docs")), "{got:?}");
        assert!(got.iter().any(|(p, _, _)| p == "ext.txt"));
        // root excludes off: $Recycle.Bin is listed (and its content)
        let opts = WalkOptions { root_excludes: false, ..Default::default() };
        let got = listing(&mini_volume().finish("u", 1, r"X:\", &opts, &no_cancel).unwrap());
        assert!(got.iter().any(|(p, _, _)| p == "$Recycle.Bin/trash.txt"));
        // junction-like dir listed, not entered
        assert!(got.iter().any(|(p, _, _)| p == "junc") && !got.iter().any(|(p, _, _)| p.starts_with("junc/")));
    }

    #[test]
    fn hard_links_are_one_item_per_name() {
        let got = listing(&mini_volume().finish("u", 1, r"X:\", &WalkOptions::default(), &no_cancel).unwrap());
        assert_eq!(got.iter().filter(|(p, _, s)| (p == "docs/link1" || p == "link2") && *s == 7).count(), 2);
    }

    #[test]
    fn cancel_and_missing_root() {
        let c = Collector::new(10);
        assert!(matches!(c.finish("u", 1, r"X:\", &WalkOptions::default(), &no_cancel), Err(NtfsError::Corrupt(_))));
        let mut c = Collector::new(10_000);
        c.feed(5, &mut dir(1024, 5, 5, 5, ".").done());
        for i in 0..5000u64 {
            c.feed(24 + i, &mut dir(1024, 1, 5, 5, &format!("d{i}")).done());
        }
        assert!(matches!(c.finish("u", 1, r"X:\", &WalkOptions::default(), &|| true), Err(NtfsError::Cancelled)));
    }

    // -- hostile input --
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
    }

    #[test]
    fn garbage_never_panics_or_loops() {
        let mut rng = Lcg(42);
        let template = file(1024, 5, 5, "x.txt").data(4).done();
        let mut c = Collector::new(64);
        c.feed(5, &mut dir(1024, 5, 5, 5, ".").done());
        for round in 0..6000u64 {
            let mut b = template.clone();
            match round % 4 {
                0 => b.iter_mut().for_each(|x| *x = rng.next() as u8),
                1 => {
                    for _ in 0..8 {
                        let i = rng.next() as usize % b.len();
                        b[i] = rng.next() as u8;
                    }
                }
                2 => {
                    // fix the check bytes so the attributes are actually parsed, then wreck an attribute header
                    let i = 0x38 + (rng.next() as usize % 80);
                    b[i] = rng.next() as u8;
                }
                _ => b.truncate(rng.next() as usize % 1024),
            }
            if round % 4 == 0 {
                b[0..4].copy_from_slice(b"FILE");
            }
            c.feed(24 + round % 40, &mut b);
        }
        // attribute with length 0 / past the end
        for len in [0u32, 8, 15, 0x7FFF_FFF0, 2000] {
            let mut r = Rec::new(1024, 1, 1, 0);
            r.name(5, 5, 1, "z");
            let mut b = r.done();
            let first = rd16(&b, 0x14) as usize;
            b[first + 4..first + 8].copy_from_slice(&len.to_le_bytes());
            c.feed(60, &mut b);
        }
        let _ = c.finish("u", 1, r"X:\", &WalkOptions::default(), &no_cancel);
    }

    // -- chunk bookkeeping --
    #[test]
    fn chunks_follow_the_run_list() {
        let (bpc, rec) = (4096u64, 1024u64);
        // two extents: 10 clusters at LCN 100 (vcn 0..10) and 6 clusters at LCN 5000 (vcn 10..16)
        let ex = [Extent { vcn: 0, lcn: 100, len: 10 }, Extent { vcn: 10, lcn: 5000, len: 6 }];
        let c = plan_chunks(&ex, bpc, rec, 16 * bpc, 3 * bpc);
        let shape: Vec<_> = c.iter().map(|c| (c.offset / bpc, c.len / bpc, c.first_record)).collect();
        assert_eq!(shape, vec![(100, 3, 0), (103, 3, 12), (106, 3, 24), (109, 1, 36), (5000, 3, 40), (5003, 3, 52)]);
        // valid data shorter than the runs: cut at a record boundary
        let c = plan_chunks(&ex, bpc, rec, 11 * bpc + 2 * rec + 100, 100 * bpc);
        let total: u64 = c.iter().map(|c| c.len).sum();
        assert_eq!(total, 11 * bpc + 2 * rec);
        assert_eq!(c.last().unwrap().first_record, 10 * 4);
        assert!(c.iter().all(|c| c.len % rec == 0 && c.offset % bpc == 0));
        assert!(covers(&ex, bpc, 16 * bpc));
        assert!(!covers(&ex[..1], bpc, 16 * bpc));
        assert!(!covers(&ex[1..], bpc, 16 * bpc), "gap at the start");
        // 4096-byte records on 512-byte clusters
        let c = plan_chunks(&[Extent { vcn: 8, lcn: 0, len: 64 }], 512, 4096, 1 << 20, 1 << 20);
        assert_eq!((c[0].first_record, c[0].len), (1, 8 * 4096));
    }

    #[test]
    fn mft_extension_records_extend_the_run_list() {
        let mut c = Collector::new(8);
        // extension record of record 0 (base ref has the $MFT's sequence number in the high bits)
        let mut e = Rec::new(1024, 1, 1, 1 << 48);
        e.big_data(100, 0, &[0x11, 0x20, 0x10, 0x00]);
        c.feed(30, &mut e.done());
        assert_eq!(c.mft_pieces, vec![Extent { vcn: 100, lcn: 0x10, len: 0x20 }]);
    }

    #[test]
    fn drive_roots() {
        assert_eq!(drive_of_root(Path::new(r"c:\")).as_deref(), Some("C:"));
        assert_eq!(drive_of_root(Path::new("D:")).as_deref(), Some("D:"));
        assert_eq!(drive_of_root(Path::new(r"C:\Users")), None);
        assert_eq!(drive_of_root(Path::new(r"\\?\C:\")), None);
        assert_eq!(drive_of_root(Path::new("")), None);
    }

    /// Needs administrator rights, reads the real volume. Run elevated:
    /// `cargo test --release -p totality-win -- --ignored --nocapture ntfs_vs_walk`
    #[test]
    #[ignore]
    fn ntfs_vs_walk() {
        let opts = WalkOptions::default();
        let t = Instant::now();
        let (a, st) = scan_with_stats("C:", "t", 1, &opts, &no_cancel, &|_| {}).expect("ntfs scan (run elevated)");
        println!("ntfs: {} items in {:.2}s {st:?}", a.count(), t.elapsed().as_secs_f64());
        let t = Instant::now();
        let b = crate::walk::walk(Path::new(r"C:\"), "t", 1, &opts, &no_cancel, &|_| {}).unwrap();
        println!("walk: {} items in {:.2}s", b.count(), t.elapsed().as_secs_f64());
        let set = |ix: &Index| -> std::collections::HashSet<String> { (1..=ix.count() as u32).map(|i| ix.path(i).to_lowercase()).collect() };
        let (sa, sb) = (set(&a), set(&b));
        let only_a = sa.difference(&sb).count();
        let only_b = sb.difference(&sa).count();
        println!("only ntfs: {only_a}, only walk: {only_b}");
        assert!((only_a + only_b) as f64 <= 0.005 * sb.len() as f64);
        let mut rng = Lcg(7);
        let mut bad = 0;
        for _ in 0..1000 {
            let id = 1 + (rng.next() as u32 % b.count() as u32);
            let p = b.path(id);
            if let Some(i) = a.find(&p) {
                if a.is_dir(i) != b.is_dir(id) {
                    bad += 1;
                }
            }
        }
        assert!(bad < 10, "{bad} of 1000 sampled paths disagree on dir/file");
    }
}
