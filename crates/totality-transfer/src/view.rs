//! A read-only view of a volume that stays usable while a [`Session`] on the same device is writing.
//!
//! A write session buffers all metadata until commit and puts file data only into blocks the volume on the disk
//! does not use (see `Space::alloc_data_run`), so between commits the disk holds the last committed state, whole.
//! The commit overwrites metadata in place; the [`CommitGate`] keeps a view from reading during it.
use totality_core::device::BlockDevice;
use crate::session::Session;
use totality_core::{Error, Result};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Held for writing while the volume's metadata changes on disk; the number counts those changes.
#[derive(Clone, Default)]
pub struct CommitGate(Arc<Gate>);

#[derive(Default)]
struct Gate {
    count: RwLock<u64>,
    /// writers waiting for the lock: new readers stay out until they have had it
    writers: AtomicUsize,
}

impl CommitGate {
    /// For changing the disk. Goes ahead of readers that have not started yet: an `RwLock` alone can leave the
    /// writer waiting for a very long time while a busy reader takes the lock again and again.
    pub(crate) fn write(&self) -> RwLockWriteGuard<'_, u64> {
        self.0.writers.fetch_add(1, Ordering::SeqCst);
        let g = self.0.count.write().unwrap_or_else(PoisonError::into_inner);
        self.0.writers.fetch_sub(1, Ordering::SeqCst);
        g
    }

    fn read(&self) -> RwLockReadGuard<'_, u64> {
        while self.0.writers.load(Ordering::SeqCst) > 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        self.0.count.read().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One device used by several owners, one operation at a time. Every handle has its own block size.
pub struct SharedDevice<D> {
    dev: Arc<Mutex<D>>,
    /// writing handles waiting for the device: reading handles let them go first
    writers: Arc<AtomicUsize>,
    bs: u32,
    len: u64,
    writable: bool,
}

impl<D: BlockDevice> SharedDevice<D> {
    pub fn new(dev: D) -> Self {
        let (bs, writable) = (dev.block_size(), dev.writable());
        let len = dev.len_blocks() * bs as u64;
        SharedDevice { dev: Arc::new(Mutex::new(dev)), writers: Arc::default(), bs, len, writable }
    }

    /// Another handle on the same device that refuses to write.
    pub fn read_only(&self) -> Self {
        SharedDevice { dev: self.dev.clone(), writers: self.writers.clone(), bs: self.bs, len: self.len, writable: false }
    }

    fn with<R>(&mut self, f: impl FnOnce(&mut D) -> R) -> R {
        // a `Mutex` alone lets a busy reader take the device again and again while the writer waits for it
        if self.writable {
            self.writers.fetch_add(1, Ordering::SeqCst);
        } else {
            while self.writers.load(Ordering::SeqCst) > 0 {
                std::thread::yield_now();
            }
        }
        let mut d = self.dev.lock().unwrap_or_else(PoisonError::into_inner);
        if self.writable {
            self.writers.fetch_sub(1, Ordering::SeqCst);
        }
        d.set_block_size(self.bs);
        f(&mut d)
    }
}

impl<D: BlockDevice> BlockDevice for SharedDevice<D> {
    fn block_size(&self) -> u32 {
        self.bs
    }
    fn set_block_size(&mut self, bs: u32) {
        self.bs = bs;
    }
    fn len_blocks(&self) -> u64 {
        self.len / self.bs as u64
    }
    fn writable(&self) -> bool {
        self.writable
    }
    fn read(&mut self, bno: u64, buf: &mut [u8]) -> Result<()> {
        self.with(|d| d.read(bno, buf))
    }
    fn write(&mut self, bno: u64, buf: &[u8]) -> Result<()> {
        if !self.writable {
            return Err(Error::ReadOnly);
        }
        self.with(|d| d.write(bno, buf))
    }
    fn flush(&mut self) -> Result<()> {
        if !self.writable {
            return Ok(());
        }
        self.with(|d| d.flush())
    }
}

pub struct SnapshotView<D: BlockDevice> {
    dev: SharedDevice<D>,
    gate: CommitGate,
    journal: PathBuf,
    trash: PathBuf,
    /// the session and the commit count it was opened at
    open: Option<(u64, Session<SharedDevice<D>>)>,
}

impl<D: BlockDevice> SnapshotView<D> {
    pub fn new(dev: SharedDevice<D>, gate: CommitGate, journal: impl Into<PathBuf>, trash: impl Into<PathBuf>) -> Self {
        SnapshotView { dev: dev.read_only(), gate, journal: journal.into(), trash: trash.into(), open: None }
    }

    /// Run `f` on the volume as of its last commit. A commit waits until `f` returns, so keep it short.
    pub fn read<R>(&mut self, f: impl FnOnce(&mut Session<SharedDevice<D>>) -> Result<R>) -> Result<R> {
        let gate = self.gate.clone();
        let now = gate.read();
        if self.open.as_ref().is_none_or(|(at, _)| *at != *now) {
            self.open = None;
            // a read-only session refuses to open over an undo journal (a commit that failed and was not rolled back)
            let (s, _) = Session::open(self.dev.read_only(), &self.journal, false, &self.trash)?;
            self.open = Some((*now, s));
        }
        f(&mut self.open.as_mut().expect("opened above").1)
    }
}
