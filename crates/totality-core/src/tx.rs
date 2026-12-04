//! Transaction: buffers metadata block writes; `commit` journals the old contents first.
use crate::device::BlockDevice;
use crate::node::Node;
use crate::{rd, Error, Result};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const JOURNAL_MAGIC: &[u8; 16] = b"APFSUNDO1\0\0\0\0\0\0\0";

/// Largest structure read in one piece.
const MAX_RANGE: u64 = 64 << 20;

/// How many parsed tree nodes are kept: some tens of MB at the most, enough for the trees behind large folders.
const NODE_CACHE: usize = 4096;

pub struct Tx<D: BlockDevice> {
    pub dev: D,
    pub journal_path: PathBuf,
    pub dirty: BTreeMap<u64, Vec<u8>>,
    /// tree nodes already read and parsed, by block; every write to a block drops its entry
    nodes: HashMap<u64, Arc<Node>>,
}

impl<D: BlockDevice> Tx<D> {
    pub fn new(dev: D, journal_path: impl Into<PathBuf>) -> Self {
        Tx { dev, journal_path: journal_path.into(), dirty: BTreeMap::new(), nodes: HashMap::new() }
    }

    pub fn bs(&self) -> usize {
        self.dev.block_size() as usize
    }

    pub fn read(&mut self, bno: u64) -> Result<Vec<u8>> {
        if let Some(b) = self.dirty.get(&bno) {
            return Ok(b.clone());
        }
        let mut buf = vec![0u8; self.bs()];
        self.dev.read(bno, &mut buf)?;
        Ok(buf)
    }

    pub fn write(&mut self, bno: u64, data: &[u8]) -> Result<()> {
        if data.len() != self.bs() {
            return Err(Error::apfs("Tx::write needs exactly one block"));
        }
        self.nodes.remove(&bno);
        self.dirty.insert(bno, data.to_vec());
        Ok(())
    }

    /// Write file data straight to the device, outside the transaction.
    pub fn write_data(&mut self, bno: u64, data: &[u8]) -> Result<()> {
        // a block that held a tree node earlier may hold file data now
        for b in bno..bno + (data.len() / self.bs()) as u64 {
            self.nodes.remove(&b);
        }
        self.dev.write(bno, data)
    }

    pub(crate) fn cached_node(&self, bno: u64) -> Option<Arc<Node>> {
        self.nodes.get(&bno).cloned()
    }

    pub(crate) fn cache_node(&mut self, node: Arc<Node>) {
        if self.nodes.len() >= NODE_CACHE {
            self.nodes.clear(); // simple, and what is still in use comes straight back
        }
        self.nodes.insert(node.bno, node);
    }

    pub fn read_range(&mut self, bno: u64, count: u64) -> Result<Vec<u8>> {
        if count > MAX_RANGE / self.bs() as u64 || bno.checked_add(count).is_none_or(|end| end > self.dev.len_blocks()) {
            return Err(Error::apfs(format!("implausible run of {count} blocks at {bno}")));
        }
        let mut out = Vec::with_capacity(count as usize * self.bs());
        for i in 0..count {
            out.extend_from_slice(&self.read(bno + i)?);
        }
        Ok(out)
    }

    pub fn write_range(&mut self, bno: u64, data: &[u8]) -> Result<()> {
        let bs = self.bs();
        for (i, chunk) in data.chunks_exact(bs).enumerate() {
            self.write(bno + i as u64, chunk)?;
        }
        Ok(())
    }

    /// Journal the old contents (fsynced), write the new blocks, flush, delete the journal.
    /// With no dirty blocks this is a no-op.
    pub fn commit(&mut self) -> Result<()> {
        if self.dirty.is_empty() {
            return Ok(());
        }
        let bs = self.bs();
        {
            let mut j = File::create(&self.journal_path)?;
            let mut head = Vec::with_capacity(24);
            head.extend_from_slice(JOURNAL_MAGIC);
            head.extend_from_slice(&(bs as u32).to_le_bytes());
            head.extend_from_slice(&(self.dirty.len() as u32).to_le_bytes());
            j.write_all(&head)?;
            let mut old = vec![0u8; bs];
            for &bno in self.dirty.keys() {
                self.dev.read(bno, &mut old)?;
                j.write_all(&bno.to_le_bytes())?;
                j.write_all(&old)?;
            }
            j.flush()?;
            j.sync_all()?;
        }
        self.dev.flush()?;
        for (&bno, data) in &self.dirty {
            self.dev.write(bno, data)?;
        }
        self.dev.flush()?;
        fs::remove_file(&self.journal_path)?;
        self.dirty.clear();
        Ok(())
    }
}

/// Roll back an interrupted commit. Returns the number of blocks restored (0 if no journal).
pub fn recover<D: BlockDevice>(dev: &mut D, journal_path: &Path) -> Result<usize> {
    if !journal_path.exists() {
        return Ok(0);
    }
    let mut j = File::open(journal_path)?;
    let mut head = [0u8; 24];
    read_full(&mut j, &mut head).map_err(|_| Error::apfs("bad undo journal"))?;
    if &head[..16] != JOURNAL_MAGIC {
        return Err(Error::apfs("bad undo journal"));
    }
    let bs = rd::u32(&head, 16)? as usize;
    let n = rd::u32(&head, 20)? as usize;
    let mut entries = Vec::with_capacity(n);
    for _ in 0..n {
        let mut rec = vec![0u8; 8 + bs];
        if read_full(&mut j, &mut rec).is_err() {
            return Err(Error::apfs(
                "undo journal is truncated: it was being written, so the volume was not modified yet",
            ));
        }
        entries.push((rd::u64(&rec, 0)?, rec[8..].to_vec()));
    }
    drop(j);
    for (bno, data) in &entries {
        dev.write(*bno, data)?;
    }
    dev.flush()?;
    fs::remove_file(journal_path)?;
    Ok(entries.len())
}

fn read_full(f: &mut File, buf: &mut [u8]) -> std::io::Result<()> {
    f.read_exact(buf)
}
