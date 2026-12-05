//! Session on an APFS image or disk: the API the GUI and sync engine use (port of apfs_session.py).
//!
//! Every write call is one transaction: nothing reaches the volume's metadata until commit, and an undo
//! journal protects the commit itself. After writing, new files are read back and hashed against their
//! sources. Cancelling before the commit leaves every allocated block untouched.
use crate::common::{self, clean_rel, ignored, join, key, HashSink};
use totality_core::device::BlockDevice;
use totality_core::fs::Fs;
use crate::view::CommitGate;
use totality_core::{Error, Result};
use common::Entry;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const ISREG: u16 = 0o100000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Preparing,
    Copying,
    Committing,
    Verifying,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Phase::Preparing => "preparing",
            Phase::Copying => "copying",
            Phase::Committing => "committing",
            Phase::Verifying => "verifying",
        }
    }
}

pub struct ProgressInfo<'a> {
    pub phase: Phase,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub files_done: u32,
    pub files_total: u32,
    pub current: &'a str,
}

/// Must be cheap: it is called once per MiB written.
pub trait Progress {
    fn update(&self, p: &ProgressInfo);
}

impl<F: Fn(&ProgressInfo)> Progress for F {
    fn update(&self, p: &ProgressInfo) {
        self(p)
    }
}

pub struct NoProgress;
impl Progress for NoProgress {
    fn update(&self, _: &ProgressInfo) {}
}

#[derive(Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

pub struct Session<D: BlockDevice> {
    fs: Option<Fs<D>>,
    pub writable: bool,
    pub local_trash: PathBuf,
    /// [`trash`](Self::trash) moves into a folder on this volume instead of copying to the PC (vaults: nothing
    /// deleted from one should end up readable outside it)
    pub trash_inside: bool,
    /// shared with read-only views of the same device (see [`crate::view`])
    pub gate: CommitGate,
}

impl<D: BlockDevice> Session<D> {
    /// Open the first volume. A writable session first rolls back an interrupted commit; a read-only one
    /// refuses to open while a journal exists. Returns the session and the number of blocks rolled back.
    pub fn open(dev: D, journal: impl AsRef<Path>, writable: bool, local_trash: impl Into<PathBuf>) -> Result<(Self, usize)> {
        let journal = journal.as_ref();
        let mut restored = 0;
        let mut dev = dev;
        if journal.exists() {
            if !writable {
                return Err(Error::apfs(
                    "an interrupted write was found; reconnect with writing enabled to roll it back",
                ));
            }
            restored = totality_core::tx::recover(&mut dev, journal)?;
        }
        let fs = Fs::open(dev, journal)?;
        Ok((Session { fs: Some(fs), writable, local_trash: local_trash.into(), trash_inside: false, gate: CommitGate::default() }, restored))
    }

    pub fn fs(&mut self) -> &mut Fs<D> {
        self.fs.as_mut().expect("session has a volume")
    }

    pub fn into_device(mut self) -> D {
        self.fs.take().expect("session has a volume").tx.dev
    }

    fn need_write(&self) -> Result<()> {
        if self.writable {
            Ok(())
        } else {
            Err(Error::ReadOnly)
        }
    }

    fn reopen(&mut self) -> Result<()> {
        let Some(fs) = self.fs.take() else { return Err(Error::apfs("the volume could not be reopened; disconnect it and open it again")) };
        self.fs = Some(fs.reopen()?);
        Ok(())
    }

    fn commit(&mut self) -> Result<()> {
        let gate = self.gate.clone();
        let mut count = gate.write();
        *count += 1;
        self.fs().commit()?;
        self.reopen()
    }

    /// Drop buffered metadata; data blocks written so far were unreferenced.
    fn abort(&mut self) {
        // reopening rolls back a commit that failed half way, which changes the disk like a commit does
        let gate = self.gate.clone();
        let mut count = gate.write();
        *count += 1;
        if self.reopen().is_err() {
            // the device is unusable; the caller will see the error on the next call
        }
    }

    // -- reading -------------------------------------------------------------------------------------
    fn ino(&mut self, rel: &str) -> Result<u64> {
        Ok(self.fs().resolve_any(rel)?.2)
    }

    fn entry(&mut self, ino: u64, is_dir: bool, rel: &str) -> Result<Option<Entry>> {
        let Some(info) = self.fs().inode(ino)? else { return Ok(None) };
        let mtime = (info.mtime / 1_000_000_000) as i64;
        if is_dir {
            return Ok(Some(Entry { kind: 'd', size: 0, mtime, name: rel.to_string() }));
        }
        if info.mode & 0o170000 != ISREG {
            return Ok(None); // symlinks, sockets...: not synced
        }
        Ok(Some(Entry { kind: 'f', size: info.size, mtime, name: rel.to_string() }))
    }

    /// One folder level, folders first, then by lower-cased name.
    pub fn listdir(&mut self, rel: &str) -> Result<Vec<Entry>> {
        let base = clean_rel(rel)?;
        let dir = self.ino(&base)?;
        let mut out = Vec::new();
        for e in self.fs().listdir(dir)? {
            if ignored(&e.name) {
                continue;
            }
            if let Some(x) = self.entry(e.ino, e.is_dir, &e.name)? {
                out.push(x);
            }
        }
        out.sort_by_key(|e| (e.kind != 'd', e.name.to_lowercase()));
        Ok(out)
    }

    /// Everything below `rel`: NFC key -> Entry with paths relative to `rel`.
    pub fn tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        let base = clean_rel(rel)?;
        let mut res = BTreeMap::new();
        let mut stack = vec![(self.ino(&base)?, String::new())];
        while let Some((ino, prefix)) = stack.pop() {
            for e in self.fs().listdir(ino)? {
                let path = format!("{prefix}{}", e.name);
                if ignored(&path) {
                    continue;
                }
                let Some(x) = self.entry(e.ino, e.is_dir, &path)? else { continue };
                res.insert(key(&path), x);
                if e.is_dir {
                    stack.push((e.ino, format!("{path}/")));
                }
            }
        }
        Ok(res)
    }

    /// Entries of one folder by inode (for index walks, which lock the volume per folder).
    pub fn children(&mut self, ino: u64) -> Result<Vec<(u64, Entry)>> {
        let mut out = Vec::new();
        for e in self.fs().listdir(ino)? {
            if ignored(&e.name) {
                continue;
            }
            if let Some(x) = self.entry(e.ino, e.is_dir, &e.name)? {
                out.push((e.ino, x));
            }
        }
        Ok(out)
    }

    /// Inode and entry at `rel`; `None` when it does not exist.
    pub fn stat(&mut self, rel: &str) -> Result<Option<(u64, Entry)>> {
        let base = clean_rel(rel)?;
        let (_, _, ino, is_dir) = match self.fs().resolve_any(&base) {
            Ok(v) => v,
            Err(e) if e.to_string().starts_with("no such") => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(self.entry(ino, is_dir, &base)?.map(|e| (ino, e)))
    }

    /// Whole content of a file, refusing anything over `max` bytes (thumbnails and previews).
    pub fn read_bytes(&mut self, rel: &str, max: u64) -> Result<Vec<u8>> {
        let base = clean_rel(rel)?;
        let (_, _, ino, is_dir) = self.fs().resolve_any(&base)?;
        if is_dir {
            return Err(Error::apfs("that is a folder"));
        }
        let size = self.fs().inode(ino)?.map_or(0, |i| i.size);
        if size > max {
            return Err(Error::unsupported("file is too large for a preview"));
        }
        let mut out = Vec::with_capacity(size as usize);
        self.fs().read_file(ino, &mut out)?;
        Ok(out)
    }

    /// Volume UUID (hex) and container xid: the key and freshness stamp of a search index.
    pub fn identity(&mut self) -> (String, u64) {
        let fs = self.fs();
        let uuid: String = fs.vol.vsb.get(240..256).unwrap_or(&[]).iter().map(|b| format!("{b:02x}")).collect();
        (uuid, fs.cont.xid)
    }

    pub fn free_bytes(&mut self) -> u64 {
        let fs = self.fs();
        fs.space.free_count * fs.bs as u64
    }

    pub fn sha256(&mut self, names: &[String], base_rel: &str) -> Result<BTreeMap<String, String>> {
        let base = clean_rel(base_rel)?;
        let mut out = BTreeMap::new();
        for n in names {
            let ino = self.ino(&join(&base, n))?;
            let mut h = HashSink::new();
            self.fs().read_file(ino, &mut h)?;
            out.insert(key(n), common::hex(&h.finish()));
        }
        Ok(out)
    }

    /// Copy files from the volume into `local_root`. `rename` maps a name to a different local name.
    pub fn pull(
        &mut self,
        names: &[String],
        local_root: &Path,
        src_rel: &str,
        rename: &BTreeMap<String, String>,
        progress: &dyn Progress,
        cancel: &CancelToken,
    ) -> Result<()> {
        let base = clean_rel(src_rel)?;
        std::fs::create_dir_all(local_root)?;
        let total = names.len() as u32;
        let mut bytes_total = 0u64;
        for n in names {
            let (_, _, ino, is_dir) = self.fs().resolve_any(&join(&base, n))?;
            if !is_dir {
                bytes_total += self.fs().inode(ino)?.map_or(0, |i| i.size);
            }
        }
        let mut bytes_done = 0u64;
        for (i, n) in names.iter().enumerate() {
            cancel.check()?;
            let (_, _, ino, is_dir) = self.fs().resolve_any(&join(&base, n))?;
            let target = local_root.join(rename.get(n).unwrap_or(n));
            if is_dir {
                std::fs::create_dir_all(&target)?;
                continue;
            }
            let info = self.fs().inode(ino)?.ok_or_else(|| Error::apfs("inode missing"))?;
            if info.bsd & 0x20 != 0 {
                return Err(Error::unsupported(format!("{n} is stored compressed by macOS; reading it is not supported yet")));
            }
            if let Some(p) = target.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut tmp_name = target.as_os_str().to_owned();
            tmp_name.push(".part");
            let tmp = PathBuf::from(tmp_name);
            {
                let f = std::fs::File::create(&tmp)?;
                let mut w = CountingWriter { inner: std::io::BufWriter::new(f), done: 0, base_done: bytes_done, size: bytes_total, name: n, files_done: i as u32, files_total: total, progress, cancel };
                let r = self.fs().read_file(ino, &mut w);
                if let Err(e) = r {
                    drop(w);
                    let _ = std::fs::remove_file(&tmp);
                    return Err(if cancel.is_cancelled() { Error::Cancelled } else { e });
                }
                std::io::Write::flush(&mut w)?;
            }
            std::fs::rename(&tmp, &target)?;
            let mt = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(info.mtime);
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&target) {
                let _ = f.set_modified(mt);
            }
            bytes_done += info.size;
            progress.update(&ProgressInfo { phase: Phase::Copying, bytes_done, bytes_total, files_done: i as u32 + 1, files_total: total, current: n });
        }
        Ok(())
    }

    // -- writing -------------------------------------------------------------------------------------
    pub fn mkdir(&mut self, rel: &str) -> Result<()> {
        self.need_write()?;
        let r = (|| {
            let p = clean_rel(rel)?;
            self.fs().ensure_dirs(&p)?;
            self.commit()
        })();
        if r.is_err() {
            self.abort();
        }
        r
    }

    /// Copy files/folders into `dest_rel` (overwriting same-named files) in one transaction, then verify
    /// them from the disk. `names` are (local relative name, name on the volume) pairs; a directory entry
    /// only creates the folder (list its children yourself, or use [`expand_local`]).
    pub fn push(
        &mut self,
        local_root: &Path,
        names: &[(String, String)],
        dest_rel: &str,
        progress: &dyn Progress,
        cancel: &CancelToken,
    ) -> Result<()> {
        self.need_write()?;
        let dest = clean_rel(dest_rel)?;
        // preparing: totals
        let mut bytes_total = 0u64;
        let mut files_total = 0u32;
        for (local, _) in names {
            let p = local_root.join(local);
            if let Ok(md) = std::fs::metadata(&p) {
                if md.is_file() {
                    bytes_total += md.len();
                    files_total += 1;
                }
            }
        }
        progress.update(&ProgressInfo { phase: Phase::Preparing, bytes_done: 0, bytes_total, files_done: 0, files_total, current: "" });

        let mut sources: Vec<(String, [u8; 32])> = Vec::new();
        let r = self.push_inner(local_root, names, &dest, bytes_total, files_total, progress, cancel, &mut sources);
        if let Err(e) = r {
            self.abort();
            return Err(e);
        }
        // no cancelling from here on: the commit is the point of no return
        progress.update(&ProgressInfo { phase: Phase::Committing, bytes_done: bytes_total, bytes_total, files_done: files_total, files_total, current: "" });
        if let Err(e) = self.commit() {
            self.abort();
            return Err(e);
        }
        let mut bad = Vec::new();
        for (i, (rel, want)) in sources.iter().enumerate() {
            progress.update(&ProgressInfo { phase: Phase::Verifying, bytes_done: 0, bytes_total, files_done: i as u32, files_total, current: rel });
            let ino = self.ino(rel)?;
            let mut h = HashSink::new();
            self.fs().read_file(ino, &mut h)?;
            if &h.finish() != want {
                bad.push(rel.clone());
            }
        }
        if !bad.is_empty() {
            bad.truncate(3);
            return Err(Error::VerifyFailed(format!("verification failed after writing: {}", bad.join(", "))));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_inner(
        &mut self,
        local_root: &Path,
        names: &[(String, String)],
        dest: &str,
        bytes_total: u64,
        files_total: u32,
        progress: &dyn Progress,
        cancel: &CancelToken,
        sources: &mut Vec<(String, [u8; 32])>,
    ) -> Result<()> {
        let mut bytes_done = 0u64;
        let mut files_done = 0u32;
        for (local, arc) in names {
            cancel.check()?;
            let src = local_root.join(local);
            let arc = clean_rel(arc)?;
            let parent = self.fs().ensure_dirs(&join(dest, common::dirname(&arc)))?;
            let base = common::basename(&arc).to_string();
            let md = std::fs::metadata(&src)?;
            if md.is_dir() {
                let mt = md.modified()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
                self.fs().mkdir(parent, &base, Some(mt))?;
                continue;
            }
            if let Some((ino, is_dir)) = self.fs().lookup(parent, &base)? {
                if is_dir {
                    return Err(Error::apfs(format!("{arc} is a folder on the disk")));
                }
                self.fs().delete_file(parent, &base, ino)?;
            }
            let start = bytes_done;
            let mut hook = |n: u64| -> Result<()> {
                cancel.check()?;
                bytes_done += n;
                progress.update(&ProgressInfo { phase: Phase::Copying, bytes_done, bytes_total, files_done, files_total, current: &arc });
                Ok(())
            };
            let (_, digest) = self.fs().create_file_hooked(parent, &base, &src, None, &mut hook)?;
            debug_assert!(bytes_done >= start);
            files_done += 1;
            sources.push((join(dest, &arc), digest));
        }
        Ok(())
    }

    pub fn delete(&mut self, names: &[String], base_rel: &str) -> Result<()> {
        self.need_write()?;
        let r = (|| {
            let base = clean_rel(base_rel)?;
            for n in names {
                self.fs().delete_path(&format!("/{}", join(&base, &clean_rel(n)?)))?;
            }
            self.commit()
        })();
        if r.is_err() {
            self.abort();
        }
        r
    }

    /// Move items inside the volume, all in one transaction: either every one of them moves or none does. The folders
    /// the targets are in are created when missing.
    pub fn move_many(&mut self, moves: &[(String, String)]) -> Result<()> {
        self.need_write()?;
        let r = (|| {
            for (from, to) in moves {
                let (from, to) = (clean_rel(from)?, clean_rel(to)?);
                self.fs().ensure_dirs(common::dirname(&to))?;
                self.fs().rename_path(&from, &to)?;
            }
            self.commit()
        })();
        if r.is_err() {
            self.abort();
        }
        r
    }

    /// The folder this Mac volume keeps deleted items in, for the user who owns `item`: `.Trashes/<user id>`,
    /// created the way macOS lays it out when it is not there yet. Returns its path.
    pub fn trash_folder(&mut self, item: &str) -> Result<String> {
        self.need_write()?;
        let ino = self.ino(&clean_rel(item)?)?;
        let owner = self.fs().inode(ino)?.map_or(0, |i| i.uid);
        // volumes that ignore ownership show "unknown" owners: those belong to the first user, 501
        let uid = if (501..60_000).contains(&owner) { owner } else { 501 };
        let path = format!(".Trashes/{uid}");
        if self.stat(&path)?.is_some() {
            return Ok(path);
        }
        let r = (|| {
            if self.stat(".Trashes")?.is_none() {
                let top = self.fs().ensure_dirs(".Trashes")?;
                self.fs().set_owner(top, 0, 0, 0o1333)?;
            }
            let mine = self.fs().ensure_dirs(&path)?;
            self.fs().set_owner(mine, uid, 20, 0o700)?;
            self.commit()
        })();
        if r.is_err() {
            self.abort();
        }
        r.map(|()| path)
    }

    /// Safe delete: keep a copy of each file on this PC, then remove it from the disk.
    pub fn trash(&mut self, names: &[String], base_rel: &str, trash_rel: &str) -> Result<()> {
        let base = clean_rel(base_rel)?;
        if self.trash_inside {
            let to = clean_rel(trash_rel)?;
            let moves: Vec<(String, String)> = names.iter().map(|n| (join(&base, n), join(&to, n))).collect();
            return self.move_many(&moves);
        }
        let keep = clean_rel(trash_rel)?.split('/').fold(self.local_trash.clone(), |p, c| p.join(c));
        let mut files = Vec::new();
        for n in names {
            let (_, _, _, is_dir) = self.fs().resolve_any(&join(&base, n))?;
            if !is_dir {
                files.push(n.clone());
            }
        }
        self.pull(&files, &keep, &base, &BTreeMap::new(), &NoProgress, &CancelToken::new())?;
        self.delete(names, &base)
    }

    /// Structure check of everything. Empty = ok.
    pub fn check(&mut self) -> Result<Vec<String>> {
        self.fs().check()
    }
}

/// Recursively expand folders in `names` into (local, volume) pairs, parents before children.
pub fn expand_local(local_root: &Path, names: &[String]) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut stack: Vec<String> = names.iter().rev().cloned().collect();
    while let Some(n) = stack.pop() {
        let p = local_root.join(&n);
        let md = std::fs::metadata(&p)?;
        out.push((n.clone(), n.clone()));
        if md.is_dir() {
            let mut kids: Vec<String> = std::fs::read_dir(&p)?
                .collect::<std::io::Result<Vec<_>>>()?
                .into_iter()
                .map(|e| join(&n, &e.file_name().to_string_lossy()))
                .filter(|k| !ignored(k))
                .collect();
            kids.sort();
            stack.extend(kids.into_iter().rev());
        }
    }
    Ok(out)
}

struct CountingWriter<'a, W: std::io::Write> {
    inner: W,
    done: u64,
    base_done: u64,
    size: u64,
    name: &'a str,
    files_done: u32,
    files_total: u32,
    progress: &'a dyn Progress,
    cancel: &'a CancelToken,
}

impl<W: std::io::Write> std::io::Write for CountingWriter<'_, W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(std::io::Error::other("cancelled"));
        }
        let n = self.inner.write(b)?;
        self.done += n as u64;
        self.progress.update(&ProgressInfo { phase: Phase::Copying, bytes_done: self.base_done + self.done, bytes_total: self.size, files_done: self.files_done, files_total: self.files_total, current: self.name });
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
