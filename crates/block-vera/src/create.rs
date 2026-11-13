//! Making volumes and changing what unlocks them.
use crate::{unlock, Algo, Credentials, Error, FileIo, Keys, Prf, RawIo, Result, Slot, Volume, DATA_OFFSET, HEADER_AREA, SALT};
use zeroize::Zeroize;

pub struct CreateParams {
    pub algo: Algo,
    pub prf: Prf,
    pub creds: Credentials,
    /// leave the data area as it is (zeros in a new file) instead of filling it with random bytes
    pub quick: bool,
}

fn random(buf: &mut [u8]) -> Result<()> {
    getrandom::getrandom(buf).map_err(|e| Error::Invalid(format!("no random numbers: {e}")))
}

/// What goes in a header (everything but the salt), 448 bytes, before encryption.
struct Plain<'a> {
    volume_size: u64,
    hidden_size: u64,
    enc_start: u64,
    enc_len: u64,
    flags: u32,
    sector_size: u32,
    master: &'a [u8; 256],
}

fn plain_header(p: &Plain) -> [u8; 448] {
    let mut h = [0u8; 448];
    h[0..4].copy_from_slice(b"VERA");
    h[4..6].copy_from_slice(&5u16.to_be_bytes()); // header format version
    h[6..8].copy_from_slice(&0x010bu16.to_be_bytes()); // minimum program version
    h[8..12].copy_from_slice(&crc32fast::hash(p.master).to_be_bytes());
    h[28..36].copy_from_slice(&p.hidden_size.to_be_bytes());
    h[36..44].copy_from_slice(&p.volume_size.to_be_bytes());
    h[44..52].copy_from_slice(&p.enc_start.to_be_bytes());
    h[52..60].copy_from_slice(&p.enc_len.to_be_bytes());
    h[60..64].copy_from_slice(&p.flags.to_be_bytes());
    h[64..68].copy_from_slice(&p.sector_size.to_be_bytes());
    let crc = crc32fast::hash(&h[0..188]);
    h[188..192].copy_from_slice(&crc.to_be_bytes());
    h[192..448].copy_from_slice(p.master);
    h
}

/// salt + encrypted header, ready to write.
fn seal(plain: &[u8; 448], algo: &Algo, prf: Prf, creds: &Credentials, salt: &[u8; SALT]) -> [u8; 512] {
    let mut pw = creds.effective();
    let mut dk = vec![0u8; algo.key_len() * 2];
    prf.derive(&pw, salt, prf.iterations(creds.pim), &mut dk);
    pw.zeroize();
    let keys = Keys::new(algo, &dk);
    dk.zeroize();
    let mut enc = *plain;
    keys.encrypt(0, &mut enc);
    let mut out = [0u8; 512];
    out[..SALT].copy_from_slice(salt);
    out[SALT..].copy_from_slice(&enc);
    out
}

fn fill_random(io: &mut dyn RawIo, from: u64, len: u64, progress: &dyn Fn(u64, u64) -> bool) -> Result<()> {
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0;
    while done < len {
        let n = (len - done).min(buf.len() as u64) as usize;
        random(&mut buf[..n])?;
        io.write_at(from + done, &buf[..n])?;
        done += n as u64;
        if !progress(done, len) {
            return Err(Error::Invalid("cancelled".into()));
        }
    }
    Ok(())
}

/// Makes a new container file of `size` bytes and unlocks nothing: the caller opens it with `Volume::open` and puts a
/// filesystem on it. `progress(done, total)` returns false to cancel (the half-made file is removed).
pub fn create_container(path: &std::path::Path, size: u64, p: &CreateParams, progress: &dyn Fn(u64, u64) -> bool) -> Result<()> {
    if size % 512 != 0 || size < 4 * DATA_OFFSET {
        return Err(Error::Invalid("the volume must be at least 1 MiB and a multiple of 512 bytes".into()));
    }
    if path.exists() {
        return Err(Error::Invalid("that file already exists".into()));
    }
    let f = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(path)?;
    f.set_len(size)?;
    drop(f);
    let r = (|| -> Result<()> {
        let mut io = FileIo::open(path, true)?;
        let volume_size = size - 2 * DATA_OFFSET;
        let mut master = [0u8; 256];
        random(&mut master)?;
        let plain = plain_header(&Plain { volume_size, hidden_size: 0, enc_start: DATA_OFFSET, enc_len: volume_size, flags: 0, sector_size: 512, master: &master });
        master.zeroize();
        // both header areas and both trailing ones start as random noise, so an unused hidden header is not recognisable
        fill_random(&mut io, 0, DATA_OFFSET, &|_, _| true)?;
        fill_random(&mut io, size - DATA_OFFSET, DATA_OFFSET, &|_, _| true)?;
        let mut salt = [0u8; SALT];
        random(&mut salt)?;
        let sealed = seal(&plain, &p.algo, p.prf, &p.creds, &salt);
        io.write_at(0, &sealed)?;
        io.write_at(size - DATA_OFFSET, &sealed)?; // backup header
        if !p.quick {
            fill_random(&mut io, DATA_OFFSET, volume_size, progress)?;
        }
        io.flush()?;
        Ok(())
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(path);
    }
    r
}

/// Adds a hidden volume of `hidden_size` bytes at the end of the data area of the container at `path`, unlocked
/// by the outer password `outer`. The hidden area is overwritten with random bytes: whatever the outer volume kept
/// there is lost, so create the hidden volume before filling the outer one with decoy files.
pub fn create_hidden(path: &std::path::Path, outer: &Credentials, hidden_size: u64, p: &CreateParams, progress: &dyn Fn(u64, u64) -> bool) -> Result<()> {
    let mut io = FileIo::open(path, true)?;
    let len = io.len();
    let info = unlock(&mut io, outer, &[Slot::Main])?.info;
    let hidden_size = hidden_size / 512 * 512;
    if hidden_size < 64 * 1024 || hidden_size > info.volume_size / 2 {
        return Err(Error::Invalid("the hidden volume must be at least 64 KiB and at most half of the outer volume".into()));
    }
    let enc_start = len - DATA_OFFSET - hidden_size;
    let mut master = [0u8; 256];
    random(&mut master)?;
    let plain = plain_header(&Plain { volume_size: hidden_size, hidden_size, enc_start, enc_len: hidden_size, flags: 0, sector_size: 512, master: &master });
    master.zeroize();
    fill_random(&mut io, enc_start, hidden_size, progress)?;
    let mut salt = [0u8; SALT];
    random(&mut salt)?;
    let sealed = seal(&plain, &p.algo, p.prf, &p.creds, &salt);
    io.write_at(HEADER_AREA, &sealed)?;
    io.write_at(len - HEADER_AREA, &sealed)?; // its backup
    io.flush()?;
    Ok(())
}

/// Re-seals the header that `old` unlocks with a new password / PIM / keyfiles and, if given, a different hash. The
/// data keys are untouched, so nothing in the data area changes. The new header is written to the main slot and its
/// backup, then read back with the new credentials; if that fails the old headers are put back.
pub fn change_credentials(path: &std::path::Path, old: &Credentials, new: &Credentials, new_prf: Option<Prf>) -> Result<()> {
    let mut io = FileIo::open(path, true)?;
    let len = io.len();
    let r = unlock(&mut io, old, &[Slot::Main, Slot::Hidden])?;
    let slot = r.info.slot;
    let (main, backup) = match slot {
        Slot::Hidden => (Slot::Hidden, Slot::BackupHidden),
        _ => (Slot::Main, Slot::BackupMain),
    };
    let (main_off, backup_off) = (slot_off(main, len), slot_off(backup, len));
    let mut keep_main = [0u8; 512];
    let mut keep_backup = [0u8; 512];
    io.read_at(main_off, &mut keep_main)?;
    io.read_at(backup_off, &mut keep_backup)?;
    let mut master = [0u8; 256];
    master.copy_from_slice(&r.master);
    let plain = plain_header(&Plain { volume_size: r.info.volume_size, hidden_size: r.info.hidden_size, enc_start: r.info.enc_start, enc_len: r.info.enc_len, flags: r.info.flags, sector_size: r.info.sector_size, master: &master });
    master.zeroize();
    let mut salt = [0u8; SALT];
    random(&mut salt)?;
    let sealed = seal(&plain, &r.info.algo, new_prf.unwrap_or(r.info.prf), new, &salt);
    io.write_at(main_off, &sealed)?;
    io.write_at(backup_off, &sealed)?;
    io.flush()?;
    // read it back through the normal path
    let mut check = FileIo::open(path, false)?;
    let ok = unlock(&mut check, new, &[main]).is_ok_and(|n| n.info.volume_size == r.info.volume_size && n.master == r.master);
    if !ok {
        io.write_at(main_off, &keep_main)?;
        io.write_at(backup_off, &keep_backup)?;
        io.flush()?;
        return Err(Error::Invalid("the new header did not read back; the old one was restored".into()));
    }
    Ok(())
}

fn slot_off(s: Slot, len: u64) -> u64 {
    match s {
        Slot::Main => 0,
        Slot::Hidden => HEADER_AREA,
        Slot::BackupMain => len - DATA_OFFSET,
        Slot::BackupHidden => len - HEADER_AREA,
    }
}

/// The 128 KiB at the start of the volume (both headers), to keep somewhere safe.
pub fn export_headers(path: &std::path::Path) -> Result<Vec<u8>> {
    let mut io = FileIo::open(path, false)?;
    let mut b = vec![0u8; DATA_OFFSET as usize];
    io.read_at(0, &mut b)?;
    Ok(b)
}

/// Puts an exported header area back at the start of the volume (and its backup), after checking that `creds` unlock it.
pub fn restore_headers(path: &std::path::Path, saved: &[u8], creds: &Credentials) -> Result<()> {
    if saved.len() != DATA_OFFSET as usize {
        return Err(Error::Invalid("that is not a header backup (wrong size)".into()));
    }
    let probe = crate::MemIo(saved.to_vec());
    let mut probe: Box<dyn RawIo> = Box::new(probe);
    unlock(probe.as_mut(), creds, &[Slot::Main, Slot::Hidden])?;
    let mut io = FileIo::open(path, true)?;
    let len = io.len();
    io.write_at(0, saved)?;
    io.write_at(len - DATA_OFFSET, saved)?;
    Ok(io.flush()?)
}

/// Copies the backup header over a damaged main header (when `creds` unlock the backup).
pub fn restore_internal_backup(path: &std::path::Path, creds: &Credentials) -> Result<()> {
    let mut io = FileIo::open(path, true)?;
    let len = io.len();
    let r = unlock(&mut io, creds, &[Slot::BackupMain, Slot::BackupHidden])?;
    let (from, to) = if r.info.slot == Slot::BackupHidden { (Slot::BackupHidden, Slot::Hidden) } else { (Slot::BackupMain, Slot::Main) };
    let mut h = [0u8; 512];
    io.read_at(slot_off(from, len), &mut h)?;
    io.write_at(slot_off(to, len), &h)?;
    Ok(io.flush()?)
}

impl Volume {
    /// Opens the outer volume of `path` for writing while keeping the hidden volume (unlocked by `hidden`) safe from it.
    pub fn open_protecting(path: &std::path::Path, outer: &Credentials, hidden: &Credentials) -> Result<Volume> {
        let mut io = FileIo::open(path, true)?;
        let h = unlock(&mut io, hidden, &[Slot::Hidden])?;
        let mut v = Volume::open_slots(Box::new(io), outer, &[Slot::Main])?;
        v.protect(h.info.enc_start, h.info.enc_len);
        Ok(v)
    }
}
