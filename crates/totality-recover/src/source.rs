//! Where the bytes come from. A source is read-only by construction: there is no way to write through it.
use std::fs::File;
use std::io::{self, Seek, SeekFrom};
use std::path::Path;

/// Bytes of a disk, a partition or an image file.
pub trait Source {
    /// Size in bytes.
    fn len(&self) -> u64;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Fills `buf` from byte offset `off`; an error when the range is not fully inside the source.
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()>;
    /// A hint that the next read will be `len` bytes at `off`, so a source on a slow device can start reading while the caller is busy with
    /// what it has. It never changes what any read returns, and ignoring it is always right (this does).
    fn prefetch(&mut self, _off: u64, _len: usize) {}
}

/// Raw devices only accept sector-aligned reads, so every read here is widened to this.
const ALIGN: u64 = 4096;

/// A stretch read in the background: the aligned range `[start, stop)` and the thread that reads it.
struct Ahead {
    start: u64,
    stop: u64,
    handle: std::thread::JoinHandle<io::Result<Vec<u8>>>,
}

/// The file or device itself, without a cache. Reads are positional (no shared cursor), so a background read and a foreground one never collide.
pub struct RawFile {
    file: std::sync::Arc<File>,
    len: u64,
    ahead: Option<Ahead>,
}

/// Hints shorter than this are not worth a thread.
const PREFETCH_MIN: usize = 64 << 10;

/// Reads at `off` without touching a file cursor.
fn pread(file: &File, buf: &mut [u8], off: u64) -> io::Result<usize> {
    #[cfg(windows)]
    {
        std::os::windows::fs::FileExt::seek_read(file, buf, off)
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_at(file, buf, off)
    }
}

/// Reads `[start, start + n)` completely, or as much as exists.
fn pread_all(file: &File, start: u64, n: usize) -> io::Result<Vec<u8>> {
    let mut wide = vec![0u8; n];
    let mut got = 0;
    while got < wide.len() {
        match pread(file, &mut wide[got..], start + got as u64)? {
            0 => break,
            k => got += k,
        }
    }
    wide.truncate(got);
    Ok(wide)
}

/// A disk image or device with a read cache in front (16 MB of recently read 16 KB blocks), which the scans' many small
/// repeat reads of file records and folder blocks need; big sequential reads bypass it.
pub struct FileSource(CachedSource<RawFile>);

impl FileSource {
    /// Opens a disk image or a raw device (`\\.\PhysicalDrive1`) for reading.
    pub fn open(path: impl AsRef<Path>) -> io::Result<FileSource> {
        let mut file = File::open(path.as_ref())?;
        let len = file.seek(SeekFrom::End(0)).unwrap_or(0);
        // a raw device often reports no length through seek; ask the OS another way
        #[cfg(windows)]
        let len = if len == 0 { windows_device_len(&file).unwrap_or(0) } else { len };
        Ok(FileSource(CachedSource::new(RawFile { file: std::sync::Arc::new(file), len, ahead: None }, 16 * 1024, 1024)))
    }
}

#[cfg(windows)]
fn windows_device_len(file: &File) -> Option<u64> {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct GetLengthInfo {
        length: i64,
    }
    extern "system" {
        fn DeviceIoControl(h: *mut core::ffi::c_void, code: u32, inb: *const u8, insz: u32, out: *mut u8, outsz: u32, ret: *mut u32, ov: *mut u8) -> i32;
    }
    const IOCTL_DISK_GET_LENGTH_INFO: u32 = 0x0007_405C;
    let mut info = GetLengthInfo { length: 0 };
    let mut ret = 0u32;
    let ok = unsafe {
        DeviceIoControl(file.as_raw_handle() as *mut _, IOCTL_DISK_GET_LENGTH_INFO, std::ptr::null(), 0, &mut info as *mut _ as *mut u8, 8, &mut ret, std::ptr::null_mut())
    };
    (ok != 0 && info.length > 0).then_some(info.length as u64)
}

impl Source for FileSource {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_at(off, buf)
    }
    fn prefetch(&mut self, off: u64, len: usize) {
        self.0.prefetch(off, len)
    }
}

impl Source for RawFile {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let end = off.checked_add(buf.len() as u64).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
        if self.len != 0 && end > self.len {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("read of {} bytes at {off} is past the end ({})", buf.len(), self.len)));
        }
        let start = off / ALIGN * ALIGN;
        let stop = end.div_ceil(ALIGN) * ALIGN;
        let need = (end - start) as usize;
        // a read that the background read covers is served from it; any other read drops it
        let mut wide = None;
        if let Some(a) = self.ahead.take() {
            if a.start <= start && stop <= a.stop {
                if let Ok(Ok(data)) = a.handle.join() {
                    wide = Some((a.start, data));
                }
            }
        }
        let (base, data) = match wide {
            Some((base, data)) if (start - base) as usize + need <= data.len() => (base, data),
            _ => (start, pread_all(&self.file, start, (stop - start) as usize)?),
        };
        let from = (start - base) as usize;
        if data.len() < from + need {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("short read at {start}: {} of {need} bytes", data.len().saturating_sub(from))));
        }
        let skip = from + (off - start) as usize;
        buf.copy_from_slice(&data[skip..skip + buf.len()]);
        Ok(())
    }

    fn prefetch(&mut self, off: u64, len: usize) {
        let Some(end) = off.checked_add(len as u64) else { return };
        if len < PREFETCH_MIN || (self.len != 0 && end > self.len) {
            return;
        }
        let (start, stop) = (off / ALIGN * ALIGN, end.div_ceil(ALIGN) * ALIGN);
        if self.ahead.as_ref().is_some_and(|a| a.start == start && a.stop == stop) {
            return;
        }
        let file = self.file.clone();
        let handle = std::thread::spawn(move || pread_all(&file, start, (stop - start) as usize));
        // the one before, if it was never used, finishes by itself: its result is dropped
        self.ahead = Some(Ahead { start, stop, handle });
    }
}

impl<S: Source + ?Sized> Source for Box<S> {
    fn len(&self) -> u64 {
        (**self).len()
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        (**self).read_at(off, buf)
    }
    fn prefetch(&mut self, off: u64, len: usize) {
        (**self).prefetch(off, len)
    }
}

/// A window onto another source, for one partition.
pub struct Slice<S: Source> {
    inner: S,
    base: u64,
    len: u64,
}

impl<S: Source> Slice<S> {
    pub fn new(inner: S, base: u64, len: u64) -> Slice<S> {
        Slice { inner, base, len }
    }
}

impl<S: Source> Source for Slice<S> {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let end = off.checked_add(buf.len() as u64).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
        if end > self.len {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "read past the end of the partition"));
        }
        self.inner.read_at(self.base + off, buf)
    }

    fn prefetch(&mut self, off: u64, len: usize) {
        if off.checked_add(len as u64).is_some_and(|e| e <= self.len) {
            self.inner.prefetch(self.base + off, len);
        }
    }
}

/// A partition found in a GPT.
#[derive(Debug, Clone)]
pub struct Partition {
    pub index: usize,
    pub offset: u64,
    pub len: u64,
    pub type_guid: [u8; 16],
}

/// Lists the partitions of a GPT disk. An image that has no GPT gives an empty list.
pub fn gpt_partitions<S: Source>(src: &mut S) -> Vec<Partition> {
    for sector in [512u64, 4096] {
        let mut header = [0u8; 92];
        if src.read_at(sector, &mut header).is_err() || &header[..8] != b"EFI PART" {
            continue;
        }
        let table = u64::from_le_bytes(header[72..80].try_into().unwrap());
        let count = u32::from_le_bytes(header[80..84].try_into().unwrap()) as usize;
        let size = u32::from_le_bytes(header[84..88].try_into().unwrap()) as usize;
        if size < 128 || count == 0 || count > 1024 {
            continue;
        }
        let mut entries = vec![0u8; count * size];
        if src.read_at(table * sector, &mut entries).is_err() {
            continue;
        }
        let mut found = Vec::new();
        for i in 0..count {
            let e = &entries[i * size..(i + 1) * size];
            if e[..16].iter().all(|&b| b == 0) {
                continue;
            }
            let first = u64::from_le_bytes(e[32..40].try_into().unwrap());
            let last = u64::from_le_bytes(e[40..48].try_into().unwrap());
            if last < first {
                continue;
            }
            found.push(Partition { index: i + 1, offset: first * sector, len: (last - first + 1) * sector, type_guid: e[..16].try_into().unwrap() });
        }
        return found;
    }
    Vec::new()
}

/// ext, HFS+ and btrfs have no boot sector at the start; their first structure lies further in. Returns the volume's length.
fn other_volume_len<S: Source>(src: &mut S, off: u64) -> Option<u64> {
    let mut sb = [0u8; 512];
    if src.read_at(off + 1024, &mut sb).is_ok() {
        let (le16, le32) = (|o: usize| u16::from_le_bytes([sb[o], sb[o + 1]]) as u64, |o: usize| u32::from_le_bytes(sb[o..o + 4].try_into().unwrap()) as u64);
        // ext: the superblock at 1024 has its magic at 0x38; the size is in blocks of 1 KB shifted by a small number
        if le16(0x38) == 0xEF53 && le32(0x18) <= 6 && le32(0x04) > 0 && le32(0x20) > 0 && le32(0x28) > 0 {
            return Some(le32(0x04) * (1024 << le32(0x18)));
        }
        // HFS+ and HFSX: the volume header at 1024 starts with H+ or HX; its numbers are big-endian
        if matches!(&sb[..2], b"H+" | b"HX") {
            let (bs, blocks) = (u32::from_be_bytes(sb[0x28..0x2C].try_into().unwrap()) as u64, u32::from_be_bytes(sb[0x2C..0x30].try_into().unwrap()) as u64);
            if bs >= 512 && bs.is_power_of_two() && blocks > 0 {
                return Some(bs * blocks);
            }
        }
    }
    // btrfs: the superblock lies 64 KB in, with its magic at 0x40 and the size of the file system at 0x70
    let mut b = [0u8; 0x78];
    if src.read_at(off + 0x10000, &mut b).is_ok() && &b[0x40..0x48] == b"_BHRfS_M" {
        let total = u64::from_le_bytes(b[0x70..0x78].try_into().unwrap());
        if total >= 1 << 20 {
            return Some(total);
        }
    }
    None
}

/// Looks for volumes when there is no usable partition table: reads the first sector at every 1 MiB step (where
/// partitions have started since Windows Vista), every 64 KiB in the first 64 MiB, and at the old 63-sector position, and recognises NTFS, exFAT, FAT and
/// APFS by their own boot sector, and ext, HFS+ and btrfs by their first structure. With `deep` it looks at every 4 KB instead, which reads far more of the disk.
pub fn find_volumes<S: Source>(src: &mut S, deep: bool) -> Vec<Partition> {
    const MIB: u64 = 1 << 20;
    let total = src.len();
    let step = if deep { 4096 } else { MIB };
    let mut found: Vec<Partition> = Vec::new();
    let mut offsets: Vec<u64> = vec![0, 63 * 512];
    if !deep {
        // small disks align partitions to 64 KiB, so look that closely at the start where they are
        offsets.extend((1..(64 * MIB).min(total) / (64 * 1024)).map(|k| k * 64 * 1024));
    }
    offsets.extend((1..total / step.max(1)).map(|k| k * step));
    offsets.sort_unstable();
    offsets.dedup();
    let mut sector = [0u8; 512];
    for off in offsets {
        if found.last().is_some_and(|p| off < p.offset + p.len) || off + 512 > total || src.read_at(off, &mut sector).is_err() {
            continue;
        }
        let b = &sector;
        let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as u64;
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as u64;
        let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        let bps = u16_at(0x0B);
        let boot = b[510] == 0x55 && b[511] == 0xAA && (512..=4096).contains(&bps) && bps.is_power_of_two();
        let len = if boot && &b[3..11] == b"NTFS    " {
            (u64_at(0x28) + 1) * bps
        } else if boot && &b[3..11] == b"EXFAT   " {
            u64_at(0x48) * (1u64 << b[0x6C].min(12))
        } else if boot && (&b[0x52..0x5A] == b"FAT32   " || &b[0x36..0x3E] == b"FAT16   " || &b[0x36..0x3E] == b"FAT12   ") {
            (if u16_at(0x13) != 0 { u16_at(0x13) } else { u32_at(0x20) }) * bps
        } else if &b[32..36] == b"NXSB" {
            u32_at(36) * u64_at(40)
        } else if let Some(l) = other_volume_len(src, off) {
            l
        } else {
            continue;
        };
        if len >= 64 * 1024 && off.checked_add(len).is_some_and(|e| e <= total + 4 * MIB) {
            found.push(Partition { index: found.len() + 1, offset: off, len: len.min(total - off), type_guid: [0; 16] });
        }
    }
    found
}

/// Reads `buf.len()` bytes at `off` and goes on around damage. A range that cannot be read is filled with zeros, and
/// the damaged parts come back as `(offset, length)` pairs, narrowed down to `granule` bytes (a sector). A clean read
/// costs one call; a failed one is split in halves, so one bad sector costs a handful of extra reads and does not take
/// the neighbouring data with it. A range outside the source counts as damage as well.
pub fn read_best_effort<S: Source + ?Sized>(src: &mut S, off: u64, buf: &mut [u8], granule: u64) -> Vec<(u64, u64)> {
    let mut bad: Vec<(u64, u64)> = Vec::new();
    best_effort(src, off, buf, granule.max(1), &mut bad);
    // join neighbours so one long bad stretch is one entry
    let mut joined: Vec<(u64, u64)> = Vec::new();
    for (o, l) in bad {
        match joined.last_mut() {
            Some(last) if last.0 + last.1 == o => last.1 += l,
            _ => joined.push((o, l)),
        }
    }
    joined
}

fn best_effort<S: Source + ?Sized>(src: &mut S, off: u64, buf: &mut [u8], granule: u64, bad: &mut Vec<(u64, u64)>) {
    if buf.is_empty() {
        return;
    }
    if src.read_at(off, buf).is_ok() {
        return;
    }
    if buf.len() as u64 <= granule {
        buf.fill(0);
        bad.push((off, buf.len() as u64));
        return;
    }
    // split at a multiple of the granule so the pieces stay sector-aligned
    let half = ((buf.len() as u64 / 2).div_ceil(granule) * granule).min(buf.len() as u64 - 1).max(1) as usize;
    let (a, b) = buf.split_at_mut(half);
    best_effort(src, off, a, granule, bad);
    best_effort(src, off + half as u64, b, granule, bad);
}

/// Keeps recently read blocks in memory. Scans read the same few places over and over (file records, folder blocks, run
/// lists), and a disk is slow at that. Big reads go straight through, so a long scan does not push the useful blocks out.
pub struct CachedSource<S: Source> {
    inner: S,
    block: u64,
    capacity: usize,
    blocks: std::collections::HashMap<u64, (Vec<u8>, u64)>,
    clock: u64,
    /// reads served from memory, and reads that went to the source (for tests and tuning)
    pub hits: u64,
    pub misses: u64,
}

impl<S: Source> CachedSource<S> {
    /// `block` is the size of one cached piece (a power of two), `capacity` how many pieces are kept.
    pub fn new(inner: S, block: u64, capacity: usize) -> CachedSource<S> {
        assert!(block.is_power_of_two() && capacity > 0);
        CachedSource { inner, block, capacity, blocks: std::collections::HashMap::new(), clock: 0, hits: 0, misses: 0 }
    }

    pub fn into_inner(self) -> S {
        self.inner
    }

    fn load(&mut self, index: u64) -> io::Result<()> {
        self.clock += 1;
        if let Some(entry) = self.blocks.get_mut(&index) {
            entry.1 = self.clock;
            self.hits += 1;
            return Ok(());
        }
        self.misses += 1;
        let start = index * self.block;
        let n = self.block.min(self.inner.len().saturating_sub(start)) as usize;
        let mut data = vec![0u8; n];
        self.inner.read_at(start, &mut data)?;
        if self.blocks.len() >= self.capacity {
            if let Some(&oldest) = self.blocks.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| k) {
                self.blocks.remove(&oldest);
            }
        }
        self.blocks.insert(index, (data, self.clock));
        Ok(())
    }
}

impl<S: Source> Source for CachedSource<S> {
    fn len(&self) -> u64 {
        self.inner.len()
    }

    fn prefetch(&mut self, off: u64, len: usize) {
        // only the reads that bypass the cache can be answered from a read ahead
        if len as u64 >= self.block * 4 {
            self.inner.prefetch(off, len);
        }
    }

    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let end = off.checked_add(buf.len() as u64).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
        // a read of more than a few blocks is a scan, not a lookup
        if buf.len() as u64 >= self.block * 4 || end > self.inner.len() {
            return self.inner.read_at(off, buf);
        }
        let mut pos = off;
        while pos < end {
            let index = pos / self.block;
            if self.load(index).is_err() {
                // a bad sector somewhere in the block must not fail a read that does not touch it
                return self.inner.read_at(pos, &mut buf[(pos - off) as usize..]);
            }
            let data = &self.blocks[&index].0;
            let from = (pos - index * self.block) as usize;
            let take = (data.len() - from).min((end - pos) as usize);
            if take == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "read past the end"));
            }
            buf[(pos - off) as usize..(pos - off) as usize + take].copy_from_slice(&data[from..from + take]);
            pos += take as u64;
        }
        Ok(())
    }
}

/// A source held in memory.
pub struct MemSource(pub Vec<u8>);

impl Source for MemSource {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let end = off.checked_add(buf.len() as u64).filter(|&e| e <= self.0.len() as u64).ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "read past the end"))?;
        buf.copy_from_slice(&self.0[off as usize..end as usize]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fails every read that touches one of the listed ranges, and counts the reads.
    struct Flaky {
        data: Vec<u8>,
        bad: Vec<(u64, u64)>,
        reads: u64,
    }
    impl Source for Flaky {
        fn len(&self) -> u64 {
            self.data.len() as u64
        }
        fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
            self.reads += 1;
            let end = off + buf.len() as u64;
            if self.bad.iter().any(|&(s, l)| s < end && s + l > off) {
                return Err(io::Error::other("bad sector"));
            }
            buf.copy_from_slice(&self.data[off as usize..end as usize]);
            Ok(())
        }
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8 + 1).collect()
    }

    #[test]
    fn a_clean_read_is_one_call() {
        let mut s = Flaky { data: pattern(1 << 20), bad: vec![], reads: 0 };
        let mut buf = vec![0u8; 1 << 20];
        assert!(read_best_effort(&mut s, 0, &mut buf, 512).is_empty());
        assert_eq!(s.reads, 1);
        assert_eq!(buf, s.data);
    }

    #[test]
    fn one_bad_sector_costs_only_that_sector() {
        let mut s = Flaky { data: pattern(1 << 20), bad: vec![(300 * 512, 512)], reads: 0 };
        let mut buf = vec![0u8; 1 << 20];
        let bad = read_best_effort(&mut s, 0, &mut buf, 512);
        assert_eq!(bad, vec![(300 * 512, 512)]);
        assert!(buf[300 * 512..301 * 512].iter().all(|&b| b == 0));
        assert_eq!(&buf[..300 * 512], &s.data[..300 * 512]);
        assert_eq!(&buf[301 * 512..], &s.data[301 * 512..]);
        assert!(s.reads < 60, "narrowing down should take about 2*log2(2048) reads, took {}", s.reads);
    }

    #[test]
    fn neighbouring_bad_sectors_are_one_stretch() {
        let mut s = Flaky { data: pattern(64 * 512), bad: vec![(10 * 512, 3 * 512), (40 * 512, 512)], reads: 0 };
        let mut buf = vec![0u8; 64 * 512];
        let bad = read_best_effort(&mut s, 0, &mut buf, 512);
        assert_eq!(bad, vec![(10 * 512, 3 * 512), (40 * 512, 512)]);
    }

    #[test]
    fn offsets_that_are_not_aligned_still_report_the_right_range() {
        let mut s = Flaky { data: pattern(32 * 512), bad: vec![(5 * 512, 512)], reads: 0 };
        let mut buf = vec![0u8; 8 * 512];
        let bad = read_best_effort(&mut s, 2 * 512, &mut buf, 512);
        assert_eq!(bad, vec![(5 * 512, 512)]);
        assert_eq!(&buf[..3 * 512], &s.data[2 * 512..5 * 512]);
    }

    #[test]
    fn everything_bad_is_all_zeros() {
        let mut s = Flaky { data: pattern(8 * 512), bad: vec![(0, 8 * 512)], reads: 0 };
        let mut buf = vec![7u8; 8 * 512];
        let bad = read_best_effort(&mut s, 0, &mut buf, 512);
        assert_eq!(bad, vec![(0, 8 * 512)]);
        assert!(buf.iter().all(|&b| b == 0));
    }

    #[test]
    fn past_the_end_is_damage_not_a_panic() {
        let mut s = MemSource(pattern(1024));
        let mut buf = vec![9u8; 2048];
        let bad = read_best_effort(&mut s, 0, &mut buf, 512);
        assert_eq!(bad, vec![(1024, 1024)]);
        assert_eq!(&buf[..1024], &s.0[..]);
    }

    #[test]
    fn the_cache_answers_repeat_reads_from_memory() {
        let mut c = CachedSource::new(MemSource(pattern(1 << 20)), 4096, 8);
        let mut a = [0u8; 100];
        c.read_at(5000, &mut a).unwrap();
        c.read_at(5010, &mut a).unwrap();
        assert_eq!((c.hits, c.misses), (1, 1));
        assert_eq!(a[0], c.into_inner().0[5010]);
    }

    #[test]
    fn a_read_across_blocks_is_assembled_right() {
        let data = pattern(1 << 16);
        let mut c = CachedSource::new(MemSource(data.clone()), 4096, 8);
        let mut buf = vec![0u8; 6000];
        c.read_at(4000, &mut buf).unwrap();
        assert_eq!(buf, &data[4000..10000]);
    }

    #[test]
    fn the_oldest_block_leaves_first_and_big_reads_skip_the_cache() {
        let mut c = CachedSource::new(MemSource(pattern(1 << 20)), 4096, 2);
        let mut b = [0u8; 8];
        for at in [0u64, 4096, 8192] {
            c.read_at(at, &mut b).unwrap();
        }
        c.read_at(0, &mut b).unwrap(); // block 0 was evicted by block 8192
        assert_eq!(c.misses, 4);
        let mut big = vec![0u8; 4 * 4096];
        c.read_at(0, &mut big).unwrap();
        assert_eq!(c.misses, 4);
    }

    #[test]
    fn a_bad_sector_in_a_block_does_not_fail_reads_beside_it() {
        let data = pattern(1 << 16);
        let flaky = Flaky { data: data.clone(), bad: vec![(2048, 512)], reads: 0 };
        let mut c = CachedSource::new(flaky, 4096, 4);
        let mut near = vec![0u8; 512];
        c.read_at(0, &mut near).unwrap(); // same 4 KB block as the bad sector
        assert_eq!(near, &data[..512]);
        let mut across = vec![0u8; 1024];
        c.read_at(3072, &mut across).unwrap();
        assert_eq!(across, &data[3072..4096]);
        assert!(c.read_at(2048, &mut near).is_err(), "the bad sector itself still fails");
    }

    fn temp_file(name: &str, data: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("totality-source-{name}-{}", std::process::id()));
        std::fs::write(&p, data).unwrap();
        p
    }

    fn big_pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| ((i * 31 + i / 4096) % 251) as u8 + 1).collect()
    }

    #[test]
    fn a_read_ahead_gives_the_same_bytes_as_a_plain_read() {
        let data = big_pattern(5 << 20);
        let path = temp_file("ahead-same", &data);
        let mut s = FileSource::open(&path).unwrap();
        // hint, then read exactly that: served from the background read
        s.prefetch(1 << 20, 1 << 20);
        let mut a = vec![0u8; 1 << 20];
        s.read_at(1 << 20, &mut a).unwrap();
        assert!(a == data[1 << 20..2 << 20]);
        // hint one thing, read another: the hint is dropped and the answer is still right
        s.prefetch(3 << 20, 1 << 20);
        let mut b = vec![0u8; 5000];
        s.read_at(100, &mut b).unwrap();
        assert_eq!(b, &data[100..5100]);
        // a read that lies inside a bigger hint is served from it
        s.prefetch(2 << 20, 2 << 20);
        let mut c = vec![0u8; 70_000];
        s.read_at((2 << 20) + 12_345, &mut c).unwrap();
        assert_eq!(c, &data[(2 << 20) + 12_345..(2 << 20) + 12_345 + 70_000]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn hints_that_cannot_be_used_are_ignored() {
        let data = big_pattern(1 << 20);
        let path = temp_file("ahead-ignored", &data);
        let mut s = FileSource::open(&path).unwrap();
        s.prefetch(900_000, 1 << 20); // past the end
        s.prefetch(u64::MAX - 10, 1 << 20); // overflows
        s.prefetch(0, 0);
        s.prefetch(0, 100); // too small to be worth a thread
        let mut a = vec![0u8; 4096];
        s.read_at(500_000, &mut a).unwrap();
        assert_eq!(a, &data[500_000..504_096]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_stride_of_hints_and_reads_matches_a_plain_source() {
        // the pattern of a jumping scan: each piece is hinted while the one before is used
        let data = big_pattern(6 << 20);
        let path = temp_file("ahead-stride", &data);
        let mut s = FileSource::open(&path).unwrap();
        let pieces: Vec<u64> = vec![0, 4, 2, 6, 1, 5, 3, 7].into_iter().map(|k| k * (700 << 10)).collect();
        let mut buf = vec![0u8; 700 << 10];
        for (i, &off) in pieces.iter().enumerate() {
            let len = (700 << 10).min(data.len() as u64 - off) as usize;
            s.read_at(off, &mut buf[..len]).unwrap();
            assert!(buf[..len] == data[off as usize..off as usize + len], "piece {i}");
            if let Some(&next) = pieces.get(i + 1) {
                s.prefetch(next, (700 << 10).min(data.len() - next as usize));
            }
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn random_hints_and_reads_never_change_an_answer() {
        let data = big_pattern(3 << 20);
        let path = temp_file("ahead-random", &data);
        let mut s = FileSource::open(&path).unwrap();
        let mut x = 0x9E37_79B9u32;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as usize
        };
        for _ in 0..300 {
            let (off, len) = (next() % (3 << 20), 1 + next() % 300_000);
            let len = len.min((3 << 20) - off);
            if next() % 2 == 0 {
                // a hint that is right about half the time
                let (hoff, hlen) = if next() % 2 == 0 { (off, len) } else { (next() % (2 << 20), 100_000 + next() % 400_000) };
                s.prefetch(hoff as u64, hlen.min((3 << 20) - hoff));
            }
            let mut b = vec![0u8; len];
            s.read_at(off as u64, &mut b).unwrap();
            assert!(b == data[off..off + len], "read {len} at {off}");
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn dropping_a_source_with_a_read_ahead_under_way_is_clean() {
        let data = big_pattern(8 << 20);
        let path = temp_file("ahead-drop", &data);
        for _ in 0..20 {
            let mut s = FileSource::open(&path).unwrap();
            s.prefetch(0, 4 << 20);
            drop(s);
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_slice_passes_hints_on_inside_its_window() {
        let data = big_pattern(4 << 20);
        let path = temp_file("ahead-slice", &data);
        let mut s = Slice::new(FileSource::open(&path).unwrap(), 1 << 20, 2 << 20);
        s.prefetch(0, 1 << 20);
        s.prefetch(5 << 20, 1 << 20); // outside the window: ignored, not an error
        let mut a = vec![0u8; 1 << 20];
        s.read_at(0, &mut a).unwrap();
        assert!(a == data[1 << 20..2 << 20]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_last_short_block_and_the_end_are_handled() {
        let data = pattern(5000);
        let mut c = CachedSource::new(MemSource(data.clone()), 4096, 4);
        let mut buf = vec![0u8; 904];
        c.read_at(4096, &mut buf).unwrap();
        assert_eq!(buf, &data[4096..]);
        let mut over = vec![0u8; 10];
        assert!(c.read_at(4995, &mut over).is_err());
    }
}
