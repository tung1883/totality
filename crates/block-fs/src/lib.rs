//! Plain filesystems on top of a byte stream: one small trait, one driver per filesystem.
mod exfat;
mod fat;
mod ntfs_fs;
pub use exfat::{format as format_exfat, ExFat};
pub use fat::FatFs;
pub use ntfs_fs::NtfsFs;

use std::io::{Read, Seek, Write};

/// Seconds to add to UTC to get local time. FAT and exFAT store local time without a zone.
pub fn local_offset() -> i64 {
    static OFFSET: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        #[cfg(windows)]
        {
            #[repr(C)]
            struct Tzi {
                bias: i32,
                standard_name: [u16; 32],
                standard_date: [u16; 8],
                standard_bias: i32,
                daylight_name: [u16; 32],
                daylight_date: [u16; 8],
                daylight_bias: i32,
            }
            extern "system" {
                fn GetTimeZoneInformation(info: *mut Tzi) -> u32;
            }
            let mut t: Tzi = unsafe { std::mem::zeroed() };
            let state = unsafe { GetTimeZoneInformation(&mut t) };
            let extra = if state == 2 { t.daylight_bias } else { t.standard_bias };
            return -((t.bias + extra) as i64) * 60;
        }
        #[cfg(not(windows))]
        0
    })
}

pub type Result<T> = std::io::Result<T>;

/// Anything a driver can sit on.
pub trait Stream: Read + Write + Seek + Send {}
impl<T: Read + Write + Seek + Send> Stream for T {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// unix seconds
    pub mtime: i64,
}

/// Paths are `/`-separated and relative to the root; "" is the root.
pub trait Fs: Send {
    /// "FAT12", "FAT16", "FAT32", "exFAT", "NTFS"
    fn kind(&self) -> &'static str;
    fn label(&mut self) -> String;
    /// false when the driver can only read
    fn writable(&self) -> bool {
        true
    }
    fn serial(&self) -> String;
    fn list(&mut self, path: &str) -> Result<Vec<FsEntry>>;
    fn stat(&mut self, path: &str) -> Result<Option<FsEntry>>;
    /// Reads up to `buf.len()` bytes at `off`; returns how many (0 at the end).
    fn read(&mut self, path: &str, off: u64, buf: &mut [u8]) -> Result<usize>;
    /// Creates or replaces a file with everything `src` yields.
    fn write_file(&mut self, path: &str, src: &mut dyn Read, mtime: i64) -> Result<u64>;
    fn mkdir(&mut self, path: &str) -> Result<()>;
    /// A file or an empty folder.
    fn remove(&mut self, path: &str) -> Result<()>;
    fn rename(&mut self, from: &str, to: &str) -> Result<()>;
    /// (free, total) bytes
    fn free_total(&mut self) -> Result<(u64, u64)>;
    fn flush(&mut self) -> Result<()>;
}

pub fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// Opens whichever filesystem the first sector says it is.
pub fn open(mut s: Box<dyn Stream>, writable: bool) -> Result<Box<dyn Fs>> {
    let mut b = [0u8; 512];
    s.seek(std::io::SeekFrom::Start(0))?;
    s.read_exact(&mut b)?;
    s.seek(std::io::SeekFrom::Start(0))?;
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
    if &b[3..11] == b"EXFAT   " {
        return Ok(Box::new(ExFat::open(s, writable)?));
    }
    if &b[3..11] == b"NTFS    " {
        return Ok(Box::new(NtfsFs::open(s, writable)?));
    }
    if b[510] == 0x55 && b[511] == 0xAA {
        return Ok(Box::new(FatFs::open(s, writable)?));
    }
    Err(bad("unknown filesystem"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsKind {
    /// FAT12/16/32, whichever suits the size
    Fat,
    ExFat,
}

/// Puts a new, empty filesystem on `s` (`size` bytes).
pub fn format(s: &mut dyn Stream, kind: FsKind, size: u64, label: &str) -> Result<()> {
    s.seek(std::io::SeekFrom::Start(0))?;
    match kind {
        FsKind::ExFat => format_exfat(s, size, label),
        FsKind::Fat => {
            let mut l = [b' '; 11];
            for (i, b) in label.bytes().filter(u8::is_ascii).take(11).enumerate() {
                l[i] = b.to_ascii_uppercase();
            }
            fatfs::format_volume(&mut *s, fatfs::FormatVolumeOptions::new().volume_label(l))?;
            s.flush()
        }
    }
}
