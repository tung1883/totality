use crate::{Error, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

/// Block device view over an image file or a partition. Offsets are in blocks of `block_size()`.
pub trait BlockDevice {
    fn block_size(&self) -> u32;
    /// Called once the container's real block size is known (initially 4096).
    fn set_block_size(&mut self, bs: u32);
    fn len_blocks(&self) -> u64;
    fn writable(&self) -> bool;
    /// Read `buf.len() / block_size` blocks starting at `bno`.
    fn read(&mut self, bno: u64, buf: &mut [u8]) -> Result<()>;
    fn write(&mut self, bno: u64, buf: &[u8]) -> Result<()>;
    fn flush(&mut self) -> Result<()>;
}

pub struct FileDevice {
    f: File,
    offset: u64,
    size: u64,
    bs: u32,
    writable: bool,
}

impl FileDevice {
    pub fn open(path: impl AsRef<Path>, writable: bool) -> Result<Self> {
        Self::open_range(path, 0, None, writable)
    }

    pub fn open_range(path: impl AsRef<Path>, offset: u64, size: Option<u64>, writable: bool) -> Result<Self> {
        let mut f = OpenOptions::new().read(true).write(writable).open(path)?;
        let size = match size {
            Some(s) => s,
            None => f.seek(SeekFrom::End(0))?.saturating_sub(offset),
        };
        Ok(FileDevice { f, offset, size, bs: 4096, writable })
    }

    pub fn size_bytes(&self) -> u64 {
        self.size
    }
}

impl BlockDevice for FileDevice {
    fn block_size(&self) -> u32 {
        self.bs
    }
    fn set_block_size(&mut self, bs: u32) {
        self.bs = bs;
    }
    fn len_blocks(&self) -> u64 {
        self.size / self.bs as u64
    }
    fn writable(&self) -> bool {
        self.writable
    }

    fn read(&mut self, bno: u64, buf: &mut [u8]) -> Result<()> {
        self.f.seek(SeekFrom::Start(self.offset + bno * self.bs as u64))?;
        self.f.read_exact(buf).map_err(|e| {
            if e.kind() == std::io::ErrorKind::UnexpectedEof {
                Error::apfs(format!("short read at block {bno}"))
            } else {
                e.into()
            }
        })
    }

    fn write(&mut self, bno: u64, buf: &[u8]) -> Result<()> {
        if !self.writable {
            return Err(Error::apfs("device opened read-only"));
        }
        debug_assert_eq!(buf.len() % self.bs as usize, 0);
        self.f.seek(SeekFrom::Start(self.offset + bno * self.bs as u64))?;
        self.f.write_all(buf)?;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if self.writable {
            // fsync can fail on some device handles; the Python reference ignores that too
            let _ = self.f.sync_all();
        }
        Ok(())
    }
}
