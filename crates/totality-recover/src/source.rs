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
