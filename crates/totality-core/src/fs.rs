//! Filesystem operations: lookup, listing, reading. (Creation/deletion arrive with M3/M5.)
use crate::btree::SKey;
use crate::checksum::{fold_name, name_hash};
use crate::container::Container;
use crate::device::BlockDevice;
use crate::space::Space;
use crate::tx::{recover, Tx};
use crate::volume::Volume;
use crate::{rd, Error, Result, R_DREC, R_FILE_EXTENT, R_INODE, ROOT_INO};
use std::io::Write;
use std::path::Path;

pub const MAX_NAME: usize = 255;
pub const DT_DIR: u16 = 4;
pub const DT_REG: u16 = 8;
pub const XF_NAME: u8 = 4;
pub const XF_DSTREAM: u8 = 8;
pub const XF_DIR_STATS_KEY: u8 = 10;
pub const FIXED_INODE: usize = 0x5C;
pub const IO_CHUNK: u64 = 8 * 1024 * 1024;

pub fn hdr(ino: u64, typ: u64) -> [u8; 8] {
    ((typ << 60) | ino).to_le_bytes()
}

pub fn parse_xfields(buf: &[u8]) -> Vec<(u8, u8, Vec<u8>)> {
    if buf.len() < 4 {
        return Vec::new();
    }
    let num = u16::from_le_bytes([buf[0], buf[1]]) as usize;
    let mut off = 4 + 4 * num;
    let mut out = Vec::new();
    for i in 0..num {
        let m = 4 + 4 * i;
        let Some(meta) = buf.get(m..m + 4) else { break };
        let (t, f, sz) = (meta[0], meta[1], u16::from_le_bytes([meta[2], meta[3]]) as usize);
        let Some(data) = buf.get(off..off + sz) else { break };
        out.push((t, f, data.to_vec()));
        off += (sz + 7) & !7;
    }
    out
}

#[derive(Clone, Debug)]
pub struct Inode {
    pub ino: u64,
    pub parent: u64,
    pub private: u64,
    pub ctime: u64,
    pub mtime: u64,
    pub flags: u64,
    pub nlink: u32,
    pub bsd: u32,
    pub uid: u32,
    pub gid: u32,
    pub mode: u16,
    pub size: u64,
    pub alloced: u64,
    pub name: String,
    pub stats_oid: Option<u64>,
    pub stats_flags: u8,
    pub is_dir: bool,
}

pub fn parse_inode(ino: u64, val: &[u8]) -> Result<Inode> {
    let mut info = Inode {
        ino,
        parent: rd::u64(val, 0)?,
        private: rd::u64(val, 8)?,
        ctime: rd::u64(val, 16)?,
        mtime: rd::u64(val, 24)?,
        flags: rd::u64(val, 48)?,
        nlink: rd::u32(val, 56)?,
        bsd: rd::u32(val, 68)?,
        uid: rd::u32(val, 72)?,
        gid: rd::u32(val, 76)?,
        mode: rd::u16(val, 80)?,
        size: 0,
        alloced: 0,
        name: String::new(),
        stats_oid: None,
        stats_flags: 0x22,
        is_dir: false,
    };
    info.is_dir = info.mode & 0o170000 == 0o040000;
    for (t, f, data) in parse_xfields(val.get(FIXED_INODE..).unwrap_or(&[])) {
        match t {
            XF_NAME => {
                let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
                info.name = String::from_utf8_lossy(&data[..end]).into_owned();
            }
            XF_DSTREAM if data.len() >= 16 => {
                info.size = rd::u64(&data, 0)?;
                info.alloced = rd::u64(&data, 8)?;
            }
            XF_DIR_STATS_KEY if data.len() >= 8 => {
                info.stats_oid = Some(rd::u64(&data, 0)?);
                info.stats_flags = f;
            }
            _ => {}
        }
    }
    Ok(info)
}

#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub ino: u64,
    pub is_dir: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Extent {
    pub logical: u64,
    pub length: u64,
    pub phys: u64,
    pub crypto: u64,
}

pub struct Fs<D: BlockDevice> {
    pub tx: Tx<D>,
    pub cont: Container,
    pub space: Space,
    pub vol: Volume,
    pub bs: usize,
    /// timestamp stamped on everything this session writes (injectable for tests)
    pub now: u64,
}

impl<D: BlockDevice> Fs<D> {
    /// Open the first volume. A writable device first rolls back any interrupted commit.
    pub fn open(mut dev: D, journal_path: impl AsRef<Path>) -> Result<Self> {
        if dev.writable() {
            recover(&mut dev, journal_path.as_ref())?;
        }
        let mut tx = Tx::new(dev, journal_path.as_ref());
        let cont = Container::open(&mut tx)?;
        let space = Space::open(&cont, &mut tx)?;
        let vol = Volume::open(&cont, &mut tx, 0)?;
        let bs = cont.bs as usize;
        Ok(Fs { tx, cont, space, vol, bs, now: now_ns() })
    }

    // -- lookups ---------------------------------------------------------------------------------------
    pub fn drec_key(&self, parent: u64, name: &str) -> Result<Vec<u8>> {
        let raw = name.as_bytes();
        if raw.len() > MAX_NAME {
            return Err(Error::apfs(format!("name too long: {}...", name.chars().take(40).collect::<String>())));
        }
        let mut k = hdr(parent, R_DREC).to_vec();
        if self.vol.hashed {
            let h = name_hash(name, self.vol.case_fold);
            k.extend_from_slice(&(h | (raw.len() as u32 + 1)).to_le_bytes());
        } else {
            k.extend_from_slice(&(raw.len() as u16 + 1).to_le_bytes());
        }
        k.extend_from_slice(raw);
        k.push(0);
        Ok(k)
    }

    fn drec_name<'a>(&self, key: &'a [u8]) -> String {
        let n = rd::name_slice(key, if self.vol.hashed { 12 } else { 10 });
        String::from_utf8_lossy(n).into_owned()
    }

    /// (ino, is_dir) of `name` in directory `parent`.
    pub fn lookup(&mut self, parent: u64, name: &str) -> Result<Option<(u64, bool)>> {
        if self.vol.hashed {
            let want = fold_name(name, self.vol.case_fold);
            let h = (rd::u32(&self.drec_key(parent, name)?, 8)? & 0xFFFF_FC00) as u64;
            let lo: SKey = (parent, R_DREC, h, Vec::new());
            let hi: SKey = (parent, R_DREC, h + 1024, Vec::new());
            for (k, v) in self.vol.fs.scan(&mut self.tx, Some(&lo), Some(&hi))? {
                if fold_name(&self.drec_name(&k), self.vol.case_fold) == want {
                    return Ok(Some((rd::u64(&v, 0)?, rd::u16(&v, 16)? & 0xF == DT_DIR)));
                }
            }
            return Ok(None);
        }
        let key = self.drec_key(parent, name)?;
        match self.vol.fs.get(&mut self.tx, &key)? {
            Some(v) => Ok(Some((rd::u64(&v, 0)?, rd::u16(&v, 16)? & 0xF == DT_DIR))),
            None => Ok(None),
        }
    }

    fn parts(path: &str) -> Vec<String> {
        path.replace('\\', "/").split('/').filter(|p| !p.is_empty()).map(String::from).collect()
    }

    /// Inode of an existing directory path.
    pub fn resolve(&mut self, path: &str) -> Result<u64> {
        let mut ino = ROOT_INO;
        for part in Self::parts(path) {
            match self.lookup(ino, &part)? {
                Some((i, true)) => ino = i,
                _ => return Err(Error::apfs(format!("no such directory: {path}"))),
            }
        }
        Ok(ino)
    }

    /// (parent_ino, name, ino, is_dir) for an existing path; the root has no parent.
    pub fn resolve_any(&mut self, path: &str) -> Result<(Option<u64>, String, u64, bool)> {
        let parts = Self::parts(path);
        let Some((last, dirs)) = parts.split_last() else {
            return Ok((None, String::new(), ROOT_INO, true));
        };
        let mut parent = ROOT_INO;
        for part in dirs {
            match self.lookup(parent, part)? {
                Some((i, true)) => parent = i,
                _ => return Err(Error::apfs(format!("no such path: {path}"))),
            }
        }
        match self.lookup(parent, last)? {
            Some((ino, is_dir)) => Ok((Some(parent), last.clone(), ino, is_dir)),
            None => Err(Error::apfs(format!("no such path: {path}"))),
        }
    }

    pub fn listdir(&mut self, ino: u64) -> Result<Vec<DirEntry>> {
        let lo: SKey = (ino, R_DREC, 0, Vec::new());
        let hi: SKey = (ino, R_DREC + 1, 0, Vec::new());
        let mut out = Vec::new();
        for (k, v) in self.vol.fs.scan(&mut self.tx, Some(&lo), Some(&hi))? {
            out.push(DirEntry {
                name: self.drec_name(&k),
                ino: rd::u64(&v, 0)?,
                is_dir: rd::u16(&v, 16)? & 0xF == DT_DIR,
            });
        }
        Ok(out)
    }

    pub fn inode(&mut self, ino: u64) -> Result<Option<Inode>> {
        match self.vol.fs.get(&mut self.tx, &hdr(ino, R_INODE))? {
            Some(v) => Ok(Some(parse_inode(ino, &v)?)),
            None => Ok(None),
        }
    }

    pub fn file_extents(&mut self, ino: u64) -> Result<Vec<Extent>> {
        let lo: SKey = (ino, R_FILE_EXTENT, 0, Vec::new());
        let hi: SKey = (ino, R_FILE_EXTENT + 1, 0, Vec::new());
        let mut out = Vec::new();
        for (k, v) in self.vol.fs.scan(&mut self.tx, Some(&lo), Some(&hi))? {
            out.push(Extent {
                logical: rd::u64(&k, 8)?,
                length: rd::u64(&v, 0)? & 0x00FF_FFFF_FFFF_FFFF,
                phys: rd::u64(&v, 8)?,
                crypto: rd::u64(&v, 16)?,
            });
        }
        Ok(out)
    }

    /// Write the contents of a plain (uncompressed, unencrypted) file to `out`.
    pub fn read_file(&mut self, ino: u64, out: &mut dyn Write) -> Result<()> {
        let info = self.inode(ino)?.ok_or_else(|| Error::apfs(format!("inode {ino} missing")))?;
        if info.bsd & 0x20 != 0 {
            return Err(Error::unsupported("file is compressed by macOS (decmpfs); reading it is not supported yet"));
        }
        let (mut pos, size) = (0u64, info.size);
        let bs = self.bs as u64;
        for e in self.file_extents(ino)? {
            if e.logical > pos {
                zeros(out, (e.logical - pos).min(size.saturating_sub(pos)))?;
                pos = e.logical;
            }
            if e.phys == 0 {
                // sparse hole
                let n = e.length.min(size.saturating_sub(pos));
                zeros(out, n)?;
                pos += n;
                continue;
            }
            let mut left = e.length.min(size.saturating_sub(pos));
            let mut blk = e.phys;
            while left > 0 {
                let n = left.min(IO_CHUNK);
                let nb = n.div_ceil(bs);
                let mut buf = vec![0u8; (nb * bs) as usize];
                self.tx.dev.read(blk, &mut buf)?;
                out.write_all(&buf[..n as usize])?;
                blk += nb;
                left -= n;
                pos += n;
            }
        }
        if pos < size {
            zeros(out, size - pos)?;
        }
        Ok(())
    }
}

fn zeros(out: &mut dyn Write, mut n: u64) -> Result<()> {
    let z = [0u8; 65536];
    while n > 0 {
        let k = n.min(z.len() as u64) as usize;
        out.write_all(&z[..k])?;
        n -= k as u64;
    }
    Ok(())
}

pub fn now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}
