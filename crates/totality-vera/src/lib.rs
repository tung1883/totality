//! VeraCrypt volumes, written from the published format description (the "Technical Details" chapter of the user guide).
//!
//! ```text
//! host (file / partition)
//!   0        header (512 bytes: 64 salt + 448 encrypted)     } 64 KiB each
//!   64 KiB   hidden-volume header                            }
//!   128 KiB  data area, XTS in 512-byte units ... up to the backup headers
//!   -128 KiB backup header, -64 KiB backup hidden header
//! ```
mod crypto;
mod io;
mod create;
mod keyfile;

pub use crypto::{Algo, Cipher, Keys, Prf};
pub use io::{FileIo, MemIo, RawIo};
pub use create::{change_credentials, create_container, create_hidden, export_headers, restore_headers, restore_internal_backup, CreateParams};
pub use keyfile::{apply_keyfiles, random_keyfile};

use zeroize::Zeroize;

pub const HEADER_SIZE: u64 = 512;
pub const HEADER_AREA: u64 = 64 * 1024;
pub const DATA_OFFSET: u64 = 2 * HEADER_AREA;
pub(crate) const SALT: usize = 64;

#[derive(Debug)]
pub enum Error {
    /// no header decrypted: wrong password, PIM, keyfiles, or not a VeraCrypt volume
    Unlock,
    Io(std::io::Error),
    Invalid(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Unlock => write!(f, "Incorrect password or not a VeraCrypt volume"),
            Error::Io(e) => write!(f, "{e}"),
            Error::Invalid(m) => write!(f, "{m}"),
        }
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

/// What the user types (plus keyfile contents).
#[derive(Clone, Default)]
pub struct Credentials {
    pub password: Vec<u8>,
    /// 0 = the default
    pub pim: u32,
    /// whole contents of each keyfile (only the first MiB counts)
    pub keyfiles: Vec<Vec<u8>>,
    /// open an old TrueCrypt 7.x volume ("TRUE" header, fixed iteration counts, no PIM); read-only use of the format
    pub truecrypt: bool,
}

impl Drop for Credentials {
    fn drop(&mut self) {
        self.password.zeroize();
        for k in &mut self.keyfiles {
            k.zeroize();
        }
    }
}

impl Credentials {
    pub fn new(password: &str) -> Credentials {
        Credentials { password: password.as_bytes().to_vec(), pim: 0, keyfiles: Vec::new(), truecrypt: false }
    }
    fn effective(&self) -> Vec<u8> {
        apply_keyfiles(&self.password, &self.keyfiles)
    }
}

/// Which header of the host to try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Main,
    Hidden,
    BackupMain,
    BackupHidden,
}

impl Slot {
    fn offset(self, host_len: u64) -> u64 {
        match self {
            Slot::Main => 0,
            Slot::Hidden => HEADER_AREA,
            Slot::BackupMain => host_len.saturating_sub(DATA_OFFSET),
            Slot::BackupHidden => host_len.saturating_sub(HEADER_AREA),
        }
    }
    pub fn hidden(self) -> bool {
        matches!(self, Slot::Hidden | Slot::BackupHidden)
    }
}

/// The decrypted header.
#[derive(Clone, Debug)]
pub struct Info {
    pub slot: Slot,
    pub prf: Prf,
    pub algo: Algo,
    pub pim: u32,
    pub version: u16,
    pub min_program: u16,
    /// size of the data area the user sees
    pub volume_size: u64,
    pub hidden_size: u64,
    /// byte offset of the encrypted area in the host
    pub enc_start: u64,
    pub enc_len: u64,
    pub flags: u32,
    pub sector_size: u32,
}

pub(crate) struct Raw {
    pub(crate) info: Info,
    pub(crate) master: Vec<u8>,
}

fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes(b[..8].try_into().unwrap())
}
fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes(b[..4].try_into().unwrap())
}
fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes(b[..2].try_into().unwrap())
}

/// Parses the 448 decrypted bytes of a header (header offset 64 onward); `None` unless magic and both CRCs match.
fn parse(dec: &[u8], truecrypt: bool) -> Option<(Info, Vec<u8>)> {
    if &dec[0..4] != if truecrypt { b"TRUE" } else { b"VERA" } {
        return None;
    }
    if crc32fast::hash(&dec[0..188]) != be32(&dec[188..]) || crc32fast::hash(&dec[192..448]) != be32(&dec[8..]) {
        return None;
    }
    let info = Info {
        slot: Slot::Main,
        prf: Prf::Sha512,
        algo: Algo(vec![]),
        pim: 0,
        version: be16(&dec[4..]),
        min_program: be16(&dec[6..]),
        hidden_size: be64(&dec[28..]),
        volume_size: be64(&dec[36..]),
        enc_start: be64(&dec[44..]),
        enc_len: be64(&dec[52..]),
        flags: be32(&dec[60..]),
        sector_size: match be32(&dec[64..]) {
            0 => 512,
            n => n,
        },
    };
    Some((info, dec[192..448].to_vec()))
}

/// One thread per hash: derive its 192 bytes of key (in parallel blocks), then try every algorithm on the 448
/// encrypted bytes. The first hash that unlocks the header stops the others mid-derivation.
fn try_header(raw: &[u8; 512], creds: &Credentials, slot: Slot) -> Option<Raw> {
    let (salt, enc) = raw.split_at(SALT);
    let mut pw = creds.effective();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let found: std::sync::Mutex<Option<Raw>> = std::sync::Mutex::new(None);
    let tc = creds.truecrypt;
    let algos = if tc { Algo::truecrypt() } else { Algo::all() };
    let prfs: &[Prf] = if tc { &Prf::TRUECRYPT } else { &Prf::ALL };
    std::thread::scope(|s| {
        for &prf in prfs {
            let (pw, stop, found, algos, pim) = (&pw, &stop, &found, &algos, if tc { 0 } else { creds.pim });
            s.spawn(move || {
                let iters = if tc { prf.iterations_truecrypt() } else { prf.iterations(pim) };
                let blocks = 192usize.div_ceil(prf.block_len());
                let parts: Vec<Option<Vec<u8>>> = std::thread::scope(|s2| {
                    let hs: Vec<_> = (1..=blocks as u32).map(|i| s2.spawn(move || prf.derive_block(pw, salt, iters, i, stop))).collect();
                    hs.into_iter().map(|h| h.join().unwrap()).collect()
                });
                if parts.iter().any(Option::is_none) {
                    return; // another hash already won
                }
                let mut dk: Vec<u8> = parts.into_iter().flatten().flatten().collect();
                for algo in algos {
                    let keys = Keys::new(algo, &dk[..algo.key_len() * 2]);
                    let mut dec = enc.to_vec();
                    keys.decrypt(0, &mut dec);
                    if let Some((mut info, master)) = parse(&dec, tc) {
                        info.slot = slot;
                        info.prf = prf;
                        info.algo = algo.clone();
                        info.pim = pim;
                        *found.lock().unwrap() = Some(Raw { info, master });
                        stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    dec.zeroize();
                }
                dk.zeroize();
            });
        }
    });
    pw.zeroize();
    found.into_inner().unwrap()
}

/// Finds the first of `slots` that `creds` unlock.
pub(crate) fn unlock(io: &mut dyn RawIo, creds: &Credentials, slots: &[Slot]) -> Result<Raw> {
    let len = io.len();
    for &slot in slots {
        let off = slot.offset(len);
        if len < off + HEADER_SIZE || (matches!(slot, Slot::BackupMain | Slot::BackupHidden) && len < 3 * DATA_OFFSET) {
            continue;
        }
        let mut raw = [0u8; 512];
        io.read_at(off, &mut raw)?;
        if let Some(r) = try_header(&raw, creds, slot) {
            return Ok(r);
        }
    }
    Err(Error::Unlock)
}

/// An unlocked volume: reads and writes its plain data.
pub struct Volume {
    io: Box<dyn RawIo>,
    info: Info,
    keys: Keys,
    /// (start, len) of the host range, inside the data area, that must not be written (the hidden volume, when the
    /// outer one is open for writing with its password)
    fence: Option<(u64, u64)>,
}

impl Volume {
    /// Tries the main header, then the hidden one.
    pub fn open(io: Box<dyn RawIo>, creds: &Credentials) -> Result<Volume> {
        Self::open_slots(io, creds, &[Slot::Main, Slot::Hidden])
    }

    pub fn open_slots(mut io: Box<dyn RawIo>, creds: &Credentials, slots: &[Slot]) -> Result<Volume> {
        let r = unlock(io.as_mut(), creds, slots)?;
        Ok(Volume::from_raw(io, r))
    }

    fn from_raw(io: Box<dyn RawIo>, mut r: Raw) -> Volume {
        let keys = Keys::new(&r.info.algo, &r.master[..r.info.algo.key_len() * 2]);
        r.master.zeroize();
        Volume { io, info: r.info, keys, fence: None }
    }

    pub fn info(&self) -> &Info {
        &self.info
    }

    /// Bytes of plain data.
    pub fn size(&self) -> u64 {
        self.info.volume_size
    }

    pub fn writable(&self) -> bool {
        self.io.writable()
    }

    /// Forbid writes that would touch `[start, start + len)` of the host (the hidden volume).
    pub fn protect(&mut self, start: u64, len: u64) {
        self.fence = Some((start, len));
    }

    fn unit(&self, host_off: u64) -> u64 {
        host_off / 512
    }

    pub fn read(&mut self, off: u64, buf: &mut [u8]) -> Result<()> {
        if off + buf.len() as u64 > self.info.volume_size {
            return Err(Error::Invalid("read past the end of the volume".into()));
        }
        let host = self.info.enc_start + off;
        let a = host / 512 * 512;
        let end = (host + buf.len() as u64).div_ceil(512) * 512;
        let mut tmp = vec![0u8; (end - a) as usize];
        self.io.read_at(a, &mut tmp)?;
        self.keys.decrypt_units(self.unit(a), &mut tmp);
        let s = (host - a) as usize;
        buf.copy_from_slice(&tmp[s..s + buf.len()]);
        Ok(())
    }

    pub fn write(&mut self, off: u64, data: &[u8]) -> Result<()> {
        if off + data.len() as u64 > self.info.volume_size {
            return Err(Error::Invalid("write past the end of the volume".into()));
        }
        let host = self.info.enc_start + off;
        if let Some((fs, fl)) = self.fence {
            if host < fs + fl && host + data.len() as u64 > fs {
                return Err(Error::Invalid("the write would damage the hidden volume (protected)".into()));
            }
        }
        let a = host / 512 * 512;
        let end = (host + data.len() as u64).div_ceil(512) * 512;
        let mut tmp = vec![0u8; (end - a) as usize];
        if a != host || end != host + data.len() as u64 {
            self.io.read_at(a, &mut tmp)?;
            self.keys.decrypt_units(self.unit(a), &mut tmp);
        }
        let s = (host - a) as usize;
        tmp[s..s + data.len()].copy_from_slice(data);
        self.keys.encrypt_units(self.unit(a), &mut tmp);
        self.io.write_at(a, &tmp)?;
        Ok(())
    }

    pub fn flush(&mut self) -> Result<()> {
        Ok(self.io.flush()?)
    }
}

/// `Read + Write + Seek` over the plain data of a volume, with a small cache, for filesystem drivers that want a stream.
pub struct VolStream {
    vol: Volume,
    pos: u64,
    cache: Option<(u64, Vec<u8>)>, // (volume offset, bytes) of the last chunk read
}

const CHUNK: u64 = 64 * 1024;

impl VolStream {
    pub fn new(vol: Volume) -> VolStream {
        VolStream { vol, pos: 0, cache: None }
    }
    pub fn volume(&mut self) -> &mut Volume {
        &mut self.vol
    }
    pub fn into_volume(self) -> Volume {
        self.vol
    }
}

fn ioerr(e: Error) -> std::io::Error {
    match e {
        Error::Io(e) => e,
        e => std::io::Error::other(e.to_string()),
    }
}

impl std::io::Read for VolStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let size = self.vol.size();
        if self.pos >= size || buf.is_empty() {
            return Ok(0);
        }
        let hit = matches!(&self.cache, Some((o, c)) if self.pos >= *o && self.pos < *o + c.len() as u64);
        if !hit {
            let o = self.pos / CHUNK * CHUNK;
            let mut c = vec![0u8; (CHUNK.min(size - o)) as usize];
            self.vol.read(o, &mut c).map_err(ioerr)?;
            self.cache = Some((o, c));
        }
        let (o, c) = self.cache.as_ref().unwrap();
        let s = (self.pos - o) as usize;
        let n = buf.len().min(c.len() - s);
        buf[..n].copy_from_slice(&c[s..s + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl std::io::Write for VolStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let size = self.vol.size();
        if self.pos >= size {
            return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "volume full"));
        }
        let n = buf.len().min((size - self.pos) as usize);
        self.vol.write(self.pos, &buf[..n]).map_err(ioerr)?;
        // keep the cache coherent
        if let Some((o, c)) = &mut self.cache {
            let (a, b) = (self.pos.max(*o), (self.pos + n as u64).min(*o + c.len() as u64));
            if a < b {
                c[(a - *o) as usize..(b - *o) as usize].copy_from_slice(&buf[(a - self.pos) as usize..(b - self.pos) as usize]);
            }
        }
        self.pos += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.vol.flush().map_err(ioerr)
    }
}

impl std::io::Seek for VolStream {
    fn seek(&mut self, p: std::io::SeekFrom) -> std::io::Result<u64> {
        let n = match p {
            std::io::SeekFrom::Start(n) => n as i128,
            std::io::SeekFrom::End(d) => self.vol.size() as i128 + d as i128,
            std::io::SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if n < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "negative seek"));
        }
        self.pos = n as u64;
        Ok(self.pos)
    }
}
