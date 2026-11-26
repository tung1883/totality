//! Byte-level access to whatever holds the volume: a container file, or a partition / disk.
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

pub type IoResult<T> = std::io::Result<T>;

/// Random access to the host bytes. `read_at` / `write_at` accept any offset and length.
pub trait RawIo: Send {
    fn len(&self) -> u64;
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> IoResult<()>;
    fn write_at(&mut self, off: u64, buf: &[u8]) -> IoResult<()>;
    fn writable(&self) -> bool;
    fn flush(&mut self) -> IoResult<()>;
}

/// A file or a raw device. Devices only accept sector-aligned transfers, so every access is widened to whole sectors.
pub struct FileIo {
    f: File,
    len: u64,
    writable: bool,
}

const SECTOR: u64 = 512;

impl FileIo {
    pub fn open(path: impl AsRef<Path>, writable: bool) -> IoResult<FileIo> {
        let mut f = OpenOptions::new().read(true).write(writable).open(path.as_ref())?;
        let len = f.seek(SeekFrom::End(0))?;
        Ok(FileIo { f, len, writable })
    }

    /// For a raw device, whose length cannot be found by seeking.
    pub fn with_len(mut self, len: u64) -> FileIo {
        self.len = len;
        self
    }
}

impl RawIo for FileIo {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> IoResult<()> {
        let start = off / SECTOR * SECTOR;
        let end = (off + buf.len() as u64).div_ceil(SECTOR) * SECTOR;
        if start == off && end == off + buf.len() as u64 {
            self.f.seek(SeekFrom::Start(off))?;
            return self.f.read_exact(buf);
        }
        let mut tmp = vec![0u8; (end - start) as usize];
        self.f.seek(SeekFrom::Start(start))?;
        // the last sector of a file may be short
        let mut got = 0;
        while got < tmp.len() {
            match self.f.read(&mut tmp[got..])? {
                0 => break,
                n => got += n,
            }
        }
        let a = (off - start) as usize;
        if got < a + buf.len() {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf.copy_from_slice(&tmp[a..a + buf.len()]);
        Ok(())
    }

    fn write_at(&mut self, off: u64, buf: &[u8]) -> IoResult<()> {
        if !self.writable {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "opened read-only"));
        }
        let start = off / SECTOR * SECTOR;
        let end = (off + buf.len() as u64).div_ceil(SECTOR) * SECTOR;
        if start == off && end == off + buf.len() as u64 {
            self.f.seek(SeekFrom::Start(off))?;
            return self.f.write_all(buf);
        }
        let mut tmp = vec![0u8; (end - start) as usize];
        self.read_at(start, &mut tmp)?;
        let a = (off - start) as usize;
        tmp[a..a + buf.len()].copy_from_slice(buf);
        self.f.seek(SeekFrom::Start(start))?;
        self.f.write_all(&tmp)
    }

    fn writable(&self) -> bool {
        self.writable
    }

    fn flush(&mut self) -> IoResult<()> {
        if self.writable {
            let _ = self.f.sync_all();
        }
        Ok(())
    }
}

/// In-memory host, for tests.
pub struct MemIo(pub Vec<u8>);

impl RawIo for MemIo {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> IoResult<()> {
        let o = off as usize;
        buf.copy_from_slice(self.0.get(o..o + buf.len()).ok_or(std::io::ErrorKind::UnexpectedEof)?);
        Ok(())
    }
    fn write_at(&mut self, off: u64, buf: &[u8]) -> IoResult<()> {
        let o = off as usize;
        self.0.get_mut(o..o + buf.len()).ok_or(std::io::ErrorKind::UnexpectedEof)?.copy_from_slice(buf);
        Ok(())
    }
    fn writable(&self) -> bool {
        true
    }
    fn flush(&mut self) -> IoResult<()> {
        Ok(())
    }
}
