//! An open disk or vault, shared between copies and browsing.
use crate::Vol;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LockResult, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError};
use totality_transfer::common::Entry;
use totality_core::device::BlockDevice;
use totality_transfer::session::Session;
use totality_transfer::view::{SharedDevice, SnapshotView};
use totality_core::Result;

/// What browsing and previews need from a volume.
pub(crate) trait Peek: Send {
    fn peek_list(&mut self, rel: &str) -> Result<Vec<Entry>>;
    fn peek_stat(&mut self, rel: &str) -> Result<Option<(u64, Entry)>>;
    fn peek_tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>>;
    fn peek_read(&mut self, rel: &str, max: u64) -> Result<Vec<u8>>;
}

impl Peek for Box<dyn Vol> {
    fn peek_list(&mut self, rel: &str) -> Result<Vec<Entry>> {
        self.listdir(rel)
    }
    fn peek_stat(&mut self, rel: &str) -> Result<Option<(u64, Entry)>> {
        self.stat(rel)
    }
    fn peek_tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        self.tree(rel)
    }
    fn peek_read(&mut self, rel: &str, max: u64) -> Result<Vec<u8>> {
        self.read_bytes(rel, max)
    }
}

impl<D: BlockDevice + Send> Peek for SnapshotView<D> {
    fn peek_list(&mut self, rel: &str) -> Result<Vec<Entry>> {
        self.read(|s| s.listdir(rel))
    }
    fn peek_stat(&mut self, rel: &str) -> Result<Option<(u64, Entry)>> {
        self.read(|s| s.stat(rel))
    }
    fn peek_tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        self.read(|s| s.tree(rel))
    }
    fn peek_read(&mut self, rel: &str, max: u64) -> Result<Vec<u8>> {
        self.read(|s| s.read_bytes(rel, max))
    }
}

pub(crate) struct VolLock {
    vol: Mutex<Box<dyn Vol>>,
    /// callers of [`lock`](Self::lock) that are waiting: a copy lets them go first
    waiting: AtomicUsize,
    /// held for a whole copy, delete or rename (see [`write_turn`](Self::write_turn))
    writes: RwLock<()>,
    /// APFS: reads the last committed state while `vol` is busy
    view: Option<Mutex<Box<dyn Peek>>>,
}

impl VolLock {
    pub fn new(vol: Box<dyn Vol>) -> VolLock {
        VolLock { vol: Mutex::new(vol), waiting: AtomicUsize::new(0), writes: RwLock::new(()), view: None }
    }

    /// Open an APFS volume on `dev`, with its read-only view. Also returns the number of blocks rolled back.
    /// `vault`: deletions stay inside the volume.
    pub fn apfs<D: BlockDevice + Send + 'static>(dev: D, journal: impl Into<PathBuf>, writable: bool, trash: PathBuf, vault: bool) -> Result<(VolLock, usize)> {
        let journal = journal.into();
        let dev = SharedDevice::new(dev);
        let reader = dev.read_only();
        let (mut s, restored) = Session::open(dev, &journal, writable, trash.clone())?;
        s.trash_inside = vault;
        let view = SnapshotView::new(reader, s.gate.clone(), journal, trash);
        let mut v = VolLock::new(Box::new(s));
        v.view = Some(Mutex::new(Box::new(view)));
        Ok((v, restored))
    }

    pub fn lock(&self) -> LockResult<MutexGuard<'_, Box<dyn Vol>>> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let g = self.vol.lock();
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        g
    }

    pub fn try_lock(&self) -> std::result::Result<MutexGuard<'_, Box<dyn Vol>>, TryLockError<MutexGuard<'_, Box<dyn Vol>>>> {
        self.vol.try_lock()
    }

    /// For the next step of a long copy: everyone waiting in [`lock`](Self::lock) goes first (a `Mutex` alone would
    /// usually hand the volume straight back to the copy).
    pub fn lock_in_turn(&self) -> MutexGuard<'_, Box<dyn Vol>> {
        while self.waiting.load(Ordering::SeqCst) > 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.vol.lock().unwrap()
    }

    /// Changing the volume: one at a time, and not while something is being copied off it. Take it before `lock`.
    pub fn write_turn(&self) -> RwLockWriteGuard<'_, ()> {
        self.writes.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Copying off the volume, or judging what is on it: waits for changes to finish. Take it before `lock`.
    pub fn read_turn(&self) -> RwLockReadGuard<'_, ()> {
        self.writes.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Read for the screen: from the volume when it is free, from the read-only view while it is busy, and else
    /// (a plain filesystem) as soon as the current step of the copy is over.
    pub fn peek<R>(&self, f: impl FnOnce(&mut dyn Peek) -> R) -> R {
        if let Ok(mut v) = self.vol.try_lock() {
            return f(&mut *v);
        }
        match &self.view {
            Some(view) => f(view.lock().unwrap_or_else(PoisonError::into_inner).as_mut()),
            None => f(&mut *self.lock().unwrap()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsvol::{Chunked, FsVol};
    use std::sync::Arc;
    use totality_transfer::session::{CancelToken, NoProgress, ProgressInfo};
    use totality_fs::FsKind;
    use totality_sync::Remote;

    fn vault(kind: FsKind) -> Arc<VolLock> {
        let mut mem = std::io::Cursor::new(vec![0u8; 32 << 20]);
        totality_fs::format(&mut mem, kind, 32 << 20, "T").unwrap();
        mem.set_position(0);
        let fs = totality_fs::open(Box::new(mem), true).unwrap();
        Arc::new(VolLock::new(Box::new(FsVol::new(fs, true, "t".into()))))
    }

    /// A copy into a vault hands the volume to a waiting reader between files, and between chunks on the way out.
    #[test]
    fn a_vault_can_be_browsed_while_it_is_copied_to_and_from() {
        for (i, kind) in [FsKind::Fat, FsKind::ExFat].into_iter().enumerate() {
            let dir = std::env::temp_dir().join(format!("totality-vollock-{i}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("src")).unwrap();
            let data: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
            let names: Vec<(String, String)> = ["a", "b", "c"].iter().map(|n| (n.to_string(), n.to_string())).collect();
            for (n, _) in &names {
                std::fs::write(dir.join("src").join(n), &data).unwrap();
            }
            let vol = vault(kind);

            let reader = std::cell::RefCell::new(None);
            let progress = |p: &ProgressInfo| {
                if p.bytes_done > 0 && reader.borrow().is_none() {
                    // asked in the middle of the first file
                    let v = vol.clone();
                    *reader.borrow_mut() = Some(std::thread::spawn(move || v.peek(|p| p.peek_list("")).unwrap().len()));
                    while vol.waiting.load(Ordering::SeqCst) == 0 {
                        std::thread::yield_now();
                    }
                }
            };
            Chunked(&vol).push(&dir.join("src"), &names, "", &progress, &CancelToken::new()).unwrap();
            assert_eq!(reader.take().unwrap().join().unwrap(), 1, "{kind:?}: answered after the first file, not after the last");

            // on the way out the volume is free whenever progress is reported, in the middle of a file too
            let free_mid_file = std::cell::Cell::new(0);
            let progress = |p: &ProgressInfo| {
                if p.bytes_done % data.len() as u64 != 0 && vol.try_lock().is_ok() {
                    free_mid_file.set(free_mid_file.get() + 1);
                }
            };
            let files: Vec<String> = names.iter().map(|n| n.0.clone()).collect();
            Chunked(&vol).pull(&files, &dir.join("out"), "", &BTreeMap::new(), &progress, &CancelToken::new()).unwrap();
            assert!(free_mid_file.get() >= 3, "{kind:?}");
            for n in &files {
                assert!(std::fs::read(dir.join("out").join(n)).unwrap() == data, "{kind:?}: {n}");
            }

            // a cancelled copy leaves no half-written file
            let cancel = CancelToken::new();
            let c = cancel.clone();
            let stop = move |p: &ProgressInfo| {
                if p.bytes_done > 0 {
                    c.cancel();
                }
            };
            assert!(Chunked(&vol).push(&dir.join("src"), &names, "again", &stop, &cancel).is_err());
            assert!(vol.peek(|p| p.peek_list("again")).unwrap().is_empty(), "{kind:?}");
            Chunked(&vol).push(&dir.join("src"), &names, "again", &NoProgress, &CancelToken::new()).unwrap();
            assert_eq!(vol.peek(|p| p.peek_list("again")).unwrap().len(), 3);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}
