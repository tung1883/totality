//! A plain filesystem (FAT, exFAT, NTFS) inside an opened VeraCrypt volume, as a `Vol` the rest of the service can browse,
//! copy to and from, sync and index like a Mac disk.
use crate::{Vol, VolLock};
use totality_transfer::common::{clean_rel, ignored, join, key, Entry};
use totality_transfer::session::{CancelToken, Phase, Progress, ProgressInfo};
use totality_core::{Error, Result};
use totality_fs::{Fs, FsEntry};
use totality_sync::Remote;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};

pub struct FsVol {
    fs: Box<dyn Fs>,
    writable: bool,
    ident: String,
    inos: HashMap<u64, String>,
    next: u64,
}

fn io<T>(r: std::io::Result<T>) -> Result<T> {
    r.map_err(Error::Io)
}

fn entry(e: &FsEntry, path: &str) -> Entry {
    Entry { kind: if e.is_dir { 'd' } else { 'f' }, size: e.size, mtime: e.mtime, name: path.to_string() }
}

impl FsVol {
    pub fn new(fs: Box<dyn Fs>, writable: bool, ident: String) -> FsVol {
        let mut inos = HashMap::new();
        inos.insert(totality_core::ROOT_INO, String::new());
        FsVol { fs, writable, ident, inos, next: totality_core::ROOT_INO + 1 }
    }

    #[allow(dead_code)]
    pub fn kind(&self) -> &'static str {
        self.fs.kind()
    }

    fn need_write(&self) -> Result<()> {
        if self.writable {
            Ok(())
        } else {
            Err(Error::apfs("This volume is open read-only. Reopen it with Read / write to change it."))
        }
    }

    /// Creates every missing folder on the way to `path` (itself included).
    fn ensure_dirs(&mut self, path: &str) -> Result<()> {
        let mut cur = String::new();
        for c in path.split('/').filter(|c| !c.is_empty()) {
            cur = join(&cur, c);
            match io(self.fs.stat(&cur))? {
                Some(e) if e.is_dir => {}
                Some(_) => return Err(Error::apfs(format!("{cur} is a file"))),
                None => io(self.fs.mkdir(&cur))?,
            }
        }
        Ok(())
    }

    /// Move a file or folder to a path that is free, creating the folders on the way.
    pub fn move_to(&mut self, from: &str, to: &str) -> Result<()> {
        self.need_write()?;
        let (from, to) = (clean_rel(from)?, clean_rel(to)?);
        if from.is_empty() || to.is_empty() || key(&to).to_lowercase().starts_with(&format!("{}/", key(&from).to_lowercase())) {
            return Err(Error::apfs("a folder cannot be moved into itself"));
        }
        let Some(e) = io(self.fs.stat(&from))? else { return Err(Error::apfs(format!("{from} not found"))) };
        if io(self.fs.stat(&to))?.is_some() {
            return Err(Error::apfs(format!("{to} already exists")));
        }
        self.ensure_dirs(to.rsplit_once('/').map_or("", |x| x.0))?;
        // FAT: moving a folder to another parent would leave its ".." entry pointing at the old one, so there the
        // folder is made anew and its files are moved one by one
        let r = if e.is_dir && self.fs.kind().starts_with("FAT") { self.move_tree(&from, &to) } else { io(self.fs.rename(&from, &to)) };
        let flushed = io(self.fs.flush());
        r.and(flushed)
    }

    fn move_tree(&mut self, from: &str, to: &str) -> Result<()> {
        io(self.fs.mkdir(to))?;
        for k in io(self.fs.list(from))? {
            let (a, b) = (join(from, &k.name), join(to, &k.name));
            if k.is_dir {
                self.move_tree(&a, &b)?;
            } else {
                io(self.fs.rename(&a, &b))?;
            }
        }
        io(self.fs.remove(from))
    }

    fn remove_all(&mut self, path: &str) -> Result<()> {
        let Some(e) = io(self.fs.stat(path))? else { return Ok(()) };
        if e.is_dir {
            for k in io(self.fs.list(path))? {
                self.remove_all(&join(path, &k.name))?;
            }
        }
        io(self.fs.remove(path))
    }
}

impl Vol for FsVol {
    fn writable(&self) -> bool {
        self.writable
    }

    fn listdir(&mut self, rel: &str) -> Result<Vec<Entry>> {
        let base = clean_rel(rel)?;
        Ok(io(self.fs.list(&base))?.iter().filter(|e| !ignored(&e.name)).map(|e| entry(e, &e.name)).collect())
    }

    fn tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        Remote::tree(self, rel)
    }

    fn free_total(&mut self) -> (u64, u64) {
        self.fs.free_total().unwrap_or((0, 0))
    }

    fn remote(&mut self) -> &mut dyn Remote {
        self
    }

    fn as_fs(&mut self) -> Option<&mut FsVol> {
        Some(self)
    }

    fn children(&mut self, ino: u64) -> Result<Vec<(u64, Entry)>> {
        let Some(dir) = self.inos.get(&ino).cloned() else { return Ok(Vec::new()) };
        if self.inos.len() > 2_000_000 {
            self.inos.retain(|k, _| *k == totality_core::ROOT_INO);
        }
        let mut out = Vec::new();
        for e in io(self.fs.list(&dir))? {
            if ignored(&e.name) {
                continue;
            }
            let i = self.next;
            self.next += 1;
            if e.is_dir {
                self.inos.insert(i, join(&dir, &e.name));
            }
            out.push((i, entry(&e, &e.name)));
        }
        Ok(out)
    }

    fn stat(&mut self, rel: &str) -> Result<Option<(u64, Entry)>> {
        let p = clean_rel(rel)?;
        let Some(e) = io(self.fs.stat(&p))? else { return Ok(None) };
        let ino = if p.is_empty() { totality_core::ROOT_INO } else { 0 };
        Ok(Some((ino, entry(&e, p.rsplit_once('/').map_or(p.as_str(), |x| x.1)))))
    }

    fn identity(&mut self) -> (String, u64) {
        (self.ident.clone(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_secs().max(1)))
    }

    fn relocate(&mut self, moves: &[(String, String)]) -> Result<()> {
        moves.iter().try_for_each(|(from, to)| self.move_to(from, to))
    }

    fn rename(&mut self, from: &str, to: &str) -> Option<Result<()>> {
        Some((|| {
            self.need_write()?;
            io(self.fs.rename(&clean_rel(from)?, &clean_rel(to)?))?;
            io(self.fs.flush())
        })())
    }

    fn read_bytes(&mut self, rel: &str, max: u64) -> Result<Vec<u8>> {
        let p = clean_rel(rel)?;
        let Some(e) = io(self.fs.stat(&p))? else { return Err(Error::apfs("file not found")) };
        if e.is_dir || e.size > max {
            return Err(Error::unsupported("file is too large for a preview"));
        }
        let mut buf = vec![0u8; e.size as usize];
        let n = io(self.fs.read(&p, 0, &mut buf))?;
        buf.truncate(n);
        Ok(buf)
    }
}

/// Progress for one file copy.
struct Counted<'a, T> {
    inner: T,
    base: u64,
    done: u64,
    total: u64,
    name: &'a str,
    files_done: u32,
    files_total: u32,
    progress: &'a dyn Progress,
    cancel: &'a CancelToken,
}

impl<T: Read> Read for Counted<'_, T> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(std::io::Error::other("cancelled"));
        }
        let n = self.inner.read(b)?;
        self.done += n as u64;
        self.progress.update(&ProgressInfo { phase: Phase::Copying, bytes_done: self.base + self.done, bytes_total: self.total, files_done: self.files_done, files_total: self.files_total, current: self.name });
        Ok(n)
    }
}

fn cancelled(cancel: &CancelToken, e: std::io::Error) -> Error {
    if cancel.is_cancelled() {
        Error::Cancelled
    } else {
        Error::Io(e)
    }
}

impl Remote for FsVol {
    fn tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        let base = clean_rel(rel)?;
        let mut res = BTreeMap::new();
        let mut stack = vec![(base, String::new())];
        while let Some((dir, prefix)) = stack.pop() {
            for e in io(self.fs.list(&dir))? {
                let path = format!("{prefix}{}", e.name);
                if ignored(&path) {
                    continue;
                }
                res.insert(key(&path), entry(&e, &path));
                if e.is_dir {
                    stack.push((join(&dir, &e.name), format!("{path}/")));
                }
            }
        }
        Ok(res)
    }

    fn mkdir(&mut self, rel: &str) -> Result<()> {
        self.need_write()?;
        let r = self.ensure_dirs(&clean_rel(rel)?);
        let _ = self.fs.flush();
        r
    }

    fn push(&mut self, local_root: &Path, names: &[(String, String)], dest: &str, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        push_files(self, local_root, names, dest, progress, cancel)
    }

    fn pull(&mut self, names: &[String], local_root: &Path, src_rel: &str, rename: &BTreeMap<String, String>, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        pull_files(self, names, local_root, src_rel, rename, progress, cancel)
    }

    fn delete(&mut self, names: &[String], base: &str) -> Result<()> {
        self.need_write()?;
        let base = clean_rel(base)?;
        let mut last = Ok(());
        for n in names {
            last = last.and(self.remove_all(&join(&base, &clean_rel(n)?)));
        }
        let _ = self.fs.flush();
        last
    }

    /// Deleted items stay inside the vault, in `trash_rel`.
    fn trash(&mut self, names: &[String], base: &str, trash_rel: &str) -> Result<()> {
        let (base, to) = (clean_rel(base)?, clean_rel(trash_rel)?);
        for n in names {
            self.move_to(&join(&base, n), &join(&to, n))?;
        }
        Ok(())
    }
}

/// Access to the volume for one step of a copy.
trait Turn {
    fn turn<R>(&mut self, f: impl FnOnce(&mut FsVol) -> R) -> R;
}

/// The caller already has the volume to itself.
impl Turn for FsVol {
    fn turn<R>(&mut self, f: impl FnOnce(&mut FsVol) -> R) -> R {
        f(self)
    }
}

/// A shared volume, taken for one file written to it or one chunk read from it, so folders can be opened and files
/// previewed in between. Whoever uses it must hold `VolLock::writes`, so nothing else changes the volume meanwhile.
pub(crate) struct Chunked<'a>(pub &'a VolLock);

impl Turn for Chunked<'_> {
    fn turn<R>(&mut self, f: impl FnOnce(&mut FsVol) -> R) -> R {
        let mut v = self.0.lock_in_turn();
        f(v.as_fs().expect("only made for a plain filesystem volume"))
    }
}

impl Remote for Chunked<'_> {
    fn tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        self.turn(|v| Remote::tree(v, rel))
    }
    fn mkdir(&mut self, rel: &str) -> Result<()> {
        self.turn(|v| Remote::mkdir(v, rel))
    }
    fn push(&mut self, local_root: &Path, names: &[(String, String)], dest: &str, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        push_files(self, local_root, names, dest, progress, cancel)
    }
    fn pull(&mut self, names: &[String], local_root: &Path, src_rel: &str, rename: &BTreeMap<String, String>, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        pull_files(self, names, local_root, src_rel, rename, progress, cancel)
    }
    fn delete(&mut self, names: &[String], base: &str) -> Result<()> {
        self.turn(|v| Remote::delete(v, names, base))
    }
    fn trash(&mut self, names: &[String], base: &str, trash_rel: &str) -> Result<()> {
        self.turn(|v| Remote::trash(v, names, base, trash_rel))
    }
}

fn push_files(vol: &mut impl Turn, local_root: &Path, names: &[(String, String)], dest: &str, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
    vol.turn(|v| v.need_write())?;
    let dest = clean_rel(dest)?;
    let (mut bytes_total, mut files_total) = (0u64, 0u32);
    for (local, _) in names {
        if let Ok(md) = std::fs::metadata(local_root.join(local)) {
            if md.is_file() {
                bytes_total += md.len();
                files_total += 1;
            }
        }
    }
    progress.update(&ProgressInfo { phase: Phase::Preparing, bytes_done: 0, bytes_total, files_done: 0, files_total, current: "" });
    let (mut base, mut n) = (0u64, 0u32);
    for (local, remote) in names {
        cancel.check()?;
        let src = local_root.join(local);
        let target = join(&dest, &clean_rel(remote)?);
        let md = io(std::fs::metadata(&src))?;
        if md.is_dir() {
            vol.turn(|v| v.ensure_dirs(&target))?;
            continue;
        }
        let mtime = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
        let mut r = Counted { inner: io(std::fs::File::open(&src))?, base, done: 0, total: bytes_total, name: remote, files_done: n, files_total, progress, cancel };
        vol.turn(|v| {
            v.ensure_dirs(target.rsplit_once('/').map_or("", |x| x.0))?;
            if let Err(e) = v.fs.write_file(&target, &mut r, mtime) {
                let _ = v.fs.remove(&target); // no half-written file
                let _ = v.fs.flush();
                return Err(cancelled(cancel, e));
            }
            Ok(())
        })?;
        base += md.len();
        n += 1;
    }
    progress.update(&ProgressInfo { phase: Phase::Committing, bytes_done: bytes_total, bytes_total, files_done: files_total, files_total, current: "" });
    vol.turn(|v| io(v.fs.flush()))
}

fn pull_files(vol: &mut impl Turn, names: &[String], local_root: &Path, src_rel: &str, rename: &BTreeMap<String, String>, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
    let base = clean_rel(src_rel)?;
    io(std::fs::create_dir_all(local_root))?;
    let mut bytes_total = 0u64;
    for n in names {
        if let Some(e) = vol.turn(|v| io(v.fs.stat(&join(&base, n))))? {
            if !e.is_dir {
                bytes_total += e.size;
            }
        }
    }
    let (total, mut bytes_done) = (names.len() as u32, 0u64);
    for (i, n) in names.iter().enumerate() {
        cancel.check()?;
        let src = join(&base, n);
        let Some(e) = vol.turn(|v| io(v.fs.stat(&src)))? else { return Err(Error::apfs(format!("{n} not found"))) };
        let target = local_root.join(rename.get(n).unwrap_or(n));
        if e.is_dir {
            io(std::fs::create_dir_all(&target))?;
            continue;
        }
        if let Some(p) = target.parent() {
            io(std::fs::create_dir_all(p))?;
        }
        let mut tmp_name = target.as_os_str().to_owned();
        tmp_name.push(".part");
        let tmp = PathBuf::from(tmp_name);
        {
            let mut f = std::io::BufWriter::new(io(std::fs::File::create(&tmp))?);
            let mut buf = vec![0u8; 512 * 1024];
            let mut off = 0u64;
            loop {
                if cancel.is_cancelled() {
                    drop(f);
                    let _ = std::fs::remove_file(&tmp);
                    return Err(Error::Cancelled);
                }
                let k = match vol.turn(|v| v.fs.read(&src, off, &mut buf)) {
                    Ok(k) => k,
                    Err(e) => {
                        drop(f);
                        let _ = std::fs::remove_file(&tmp);
                        return Err(Error::Io(e));
                    }
                };
                if k == 0 {
                    break;
                }
                std::io::Write::write_all(&mut f, &buf[..k])?;
                off += k as u64;
                progress.update(&ProgressInfo { phase: Phase::Copying, bytes_done: bytes_done + off, bytes_total, files_done: i as u32, files_total: total, current: n });
            }
            std::io::Write::flush(&mut f)?;
        }
        io(std::fs::rename(&tmp, &target))?;
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&target) {
            let _ = f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(e.mtime.max(0) as u64));
        }
        bytes_done += e.size;
        progress.update(&ProgressInfo { phase: Phase::Copying, bytes_done, bytes_total, files_done: i as u32 + 1, files_total: total, current: n });
    }
    Ok(())
}
