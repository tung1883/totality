//! NTFS, read-only, through the `ntfs` crate.
use crate::{split, Fs, FsEntry, Result, Stream};
use ntfs::indexes::NtfsFileNameIndex;
use ntfs::structured_values::NtfsFileNamespace;
use ntfs::{Ntfs, NtfsFile, NtfsReadSeek};
use std::io::{Read, Seek, SeekFrom};

fn e<T: std::fmt::Display>(x: T) -> std::io::Error {
    std::io::Error::other(x.to_string())
}

fn ro() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::PermissionDenied, "NTFS volumes open read-only in this version")
}

fn unix(nt: u64) -> i64 {
    (nt / 10_000_000) as i64 - 11_644_473_600
}

pub struct NtfsFs {
    s: Box<dyn Stream>,
    ntfs: Ntfs,
}

impl NtfsFs {
    pub fn open(mut s: Box<dyn Stream>) -> Result<NtfsFs> {
        s.seek(SeekFrom::Start(0))?;
        let mut ntfs = Ntfs::new(&mut s).map_err(e)?;
        ntfs.read_upcase_table(&mut s).map_err(e)?;
        Ok(NtfsFs { s, ntfs })
    }
}

fn find_file<'n>(ntfs: &'n Ntfs, s: &mut Box<dyn Stream>, path: &str) -> Result<Option<NtfsFile<'n>>> {
    let mut cur = ntfs.root_directory(s).map_err(e)?;
    for part in path.split('/').filter(|p| !p.is_empty()) {
        let index = cur.directory_index(s).map_err(e)?;
        let mut finder = index.finder();
        let Some(entry) = NtfsFileNameIndex::find(&mut finder, ntfs, s, part) else { return Ok(None) };
        let entry = entry.map_err(e)?;
        cur = entry.to_file(ntfs, s).map_err(e)?;
    }
    Ok(Some(cur))
}

impl Fs for NtfsFs {
    fn kind(&self) -> &'static str {
        "NTFS"
    }
    fn writable(&self) -> bool {
        false
    }
    fn label(&mut self) -> String {
        match self.ntfs.volume_name(&mut self.s) {
            Some(Ok(n)) => n.name().to_string_lossy(),
            _ => String::new(),
        }
    }
    fn serial(&self) -> String {
        format!("{:016x}", self.ntfs.serial_number())
    }

    fn list(&mut self, path: &str) -> Result<Vec<FsEntry>> {
        let NtfsFs { s, ntfs } = self;
        let Some(dir) = find_file(ntfs, s, path)? else { return Err(e("folder not found")) };
        let index = dir.directory_index(s).map_err(e)?;
        let mut it = index.entries();
        let mut out = Vec::new();
        while let Some(entry) = it.next(s) {
            let entry = entry.map_err(e)?;
            let Some(key) = entry.key() else { continue };
            let key = key.map_err(e)?;
            if key.namespace() == NtfsFileNamespace::Dos {
                continue; // the 8.3 twin of a long name
            }
            let name = key.name().to_string_lossy();
            if path.is_empty() && name.starts_with('$') {
                continue; // NTFS metadata files
            }
            out.push(FsEntry { is_dir: key.is_directory(), size: if key.is_directory() { 0 } else { key.data_size() }, mtime: unix(key.modification_time().nt_timestamp()), name });
        }
        Ok(out)
    }

    fn stat(&mut self, path: &str) -> Result<Option<FsEntry>> {
        if path.is_empty() {
            return Ok(Some(FsEntry { name: String::new(), is_dir: true, size: 0, mtime: 0 }));
        }
        let (dir, name) = split(path);
        let l = match self.list(dir) {
            Ok(l) => l,
            Err(_) => return Ok(None),
        };
        Ok(l.into_iter().find(|x| x.name.eq_ignore_ascii_case(name) || x.name.to_lowercase() == name.to_lowercase()))
    }

    fn read(&mut self, path: &str, off: u64, buf: &mut [u8]) -> Result<usize> {
        let NtfsFs { s, ntfs } = self;
        let Some(file) = find_file(ntfs, s, path)? else { return Err(e("file not found")) };
        let Some(item) = file.data(s, "") else { return Ok(0) };
        let item = item.map_err(e)?;
        let attr = item.to_attribute().map_err(e)?;
        let mut v = attr.value(s).map_err(e)?;
        if off >= v.len() {
            return Ok(0);
        }
        v.seek(s, SeekFrom::Start(off)).map_err(e)?;
        let mut n = 0;
        while n < buf.len() {
            match v.read(s, &mut buf[n..]).map_err(e)? {
                0 => break,
                k => n += k,
            }
        }
        Ok(n)
    }

    fn write_file(&mut self, _: &str, _: &mut dyn Read, _: i64) -> Result<u64> {
        Err(ro())
    }
    fn mkdir(&mut self, _: &str) -> Result<()> {
        Err(ro())
    }
    fn remove(&mut self, _: &str) -> Result<()> {
        Err(ro())
    }
    fn rename(&mut self, _: &str, _: &str) -> Result<()> {
        Err(ro())
    }

    fn free_total(&mut self) -> Result<(u64, u64)> {
        let NtfsFs { s, ntfs } = self;
        let cs = ntfs.cluster_size() as u64;
        let total = ntfs.size() / cs;
        // $Bitmap is MFT record 6: one bit per cluster, set = in use
        let f = ntfs.file(s, 6).map_err(e)?;
        let Some(item) = f.data(s, "") else { return Ok((0, total * cs)) };
        let item = item.map_err(e)?;
        let attr = item.to_attribute().map_err(e)?;
        let mut v = attr.value(s).map_err(e)?;
        let mut used = 0u64;
        let mut seen = 0u64;
        let mut buf = vec![0u8; 1 << 20];
        while seen < total {
            let n = v.read(s, &mut buf).map_err(e)?;
            if n == 0 {
                break;
            }
            for (i, b) in buf[..n].iter().enumerate() {
                let bits = (total - seen).min(8) as u32;
                let _ = i;
                used += (*b & ((1u16 << bits) - 1) as u8).count_ones() as u64;
                seen += bits as u64;
                if seen >= total {
                    break;
                }
            }
        }
        Ok(((total - used) * cs, total * cs))
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}
