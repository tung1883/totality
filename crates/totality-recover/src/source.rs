//! Where the bytes come from. A source is read-only by construction: there is no way to write through it.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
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
}

/// Raw devices only accept sector-aligned reads, so every read here is widened to this.
const ALIGN: u64 = 4096;

pub struct FileSource {
    file: File,
    len: u64,
}

impl FileSource {
    /// Opens a disk image or a raw device (`\\.\PhysicalDrive1`) for reading.
    pub fn open(path: impl AsRef<Path>) -> io::Result<FileSource> {
        let mut file = File::open(path.as_ref())?;
        let len = file.seek(SeekFrom::End(0)).unwrap_or(0);
        // a raw device often reports no length through seek; ask the OS another way
        #[cfg(windows)]
        let len = if len == 0 { windows_device_len(&file).unwrap_or(0) } else { len };
        Ok(FileSource { file, len })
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
        let mut wide = vec![0u8; (stop - start) as usize];
        self.file.seek(SeekFrom::Start(start))?;
        let mut got = 0;
        while got < wide.len() {
            match self.file.read(&mut wide[got..])? {
                0 => break,
                n => got += n,
            }
        }
        let need = (end - start) as usize;
        if got < need {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("short read at {start}: {got} of {need} bytes")));
        }
        let skip = (off - start) as usize;
        buf.copy_from_slice(&wide[skip..skip + buf.len()]);
        Ok(())
    }
}

impl<S: Source + ?Sized> Source for Box<S> {
    fn len(&self) -> u64 {
        (**self).len()
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        (**self).read_at(off, buf)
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

/// Looks for volumes when there is no usable partition table: reads the first sector at every 1 MiB step (where
/// partitions have started since Windows Vista), every 64 KiB in the first 64 MiB, and at the old 63-sector position, and recognises NTFS, exFAT, FAT and
/// APFS by their own boot sector. With `deep` it looks at every 4 KB instead, which reads far more of the disk.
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
        } else {
            continue;
        };
        if len >= 64 * 1024 && off.checked_add(len).is_some_and(|e| e <= total + 4 * MIB) {
            found.push(Partition { index: found.len() + 1, offset: off, len: len.min(total - off), type_guid: [0; 16] });
        }
    }
    found
}
