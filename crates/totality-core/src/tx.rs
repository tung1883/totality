//! Transaction: buffers metadata block writes; `commit` journals the old contents first.
use crate::device::BlockDevice;
use crate::node::Node;
use crate::{rd, Error, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The first journal format; still read.
pub const JOURNAL_MAGIC: &[u8; 16] = b"APFSUNDO1\0\0\0\0\0\0\0";
/// Journals with checksums and the identity of their volume.
pub const JOURNAL_MAGIC_2: &[u8; 16] = b"APFSUNDO2\0\0\0\0\0\0\0";
/// magic, block size, entries, blocks on the device, volume identifier, checksum
const HEAD: usize = 16 + 4 + 4 + 8 + 16 + 32;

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
        self.write_journal()?;
        // nothing on the volume has changed yet: a device that cannot flush stops here, and cleanly
        if let Err(e) = self.dev.flush() {
            let _ = fs::remove_file(&self.journal_path);
            return Err(e);
        }
        for (&bno, data) in &self.dirty {
            self.dev.write(bno, data)?;
        }
        self.dev.flush()?;
        fs::remove_file(&self.journal_path)?;
        self.dirty.clear();
        Ok(())
    }

    /// Puts the old contents of every block about to change into the journal. It appears under its name only
    /// once it is whole and on disk, so a journal found there was complete when the volume began to change.
    fn write_journal(&mut self) -> Result<()> {
        let bs = self.bs();
        let identity = identity(&mut self.dev)?;
        let mut head = Vec::with_capacity(HEAD);
        head.extend_from_slice(JOURNAL_MAGIC_2);
        head.extend_from_slice(&(bs as u32).to_le_bytes());
        head.extend_from_slice(&(self.dirty.len() as u32).to_le_bytes());
        head.extend_from_slice(&self.dev.len_blocks().to_le_bytes());
        head.extend_from_slice(&identity);
        head.extend_from_slice(&Sha256::digest(&head));
        let partial = partial_path(&self.journal_path);
        let mut j = File::create(&partial)?;
        j.write_all(&head)?;
        let mut old = vec![0u8; bs];
        for (index, &bno) in self.dirty.keys().enumerate() {
            self.dev.read(bno, &mut old)?;
            j.write_all(&bno.to_le_bytes())?;
            j.write_all(&old)?;
            j.write_all(&entry_digest(&head, index as u64, bno, &old))?;
        }
        j.flush()?;
        j.sync_all()?;
        drop(j);
        fs::rename(&partial, &self.journal_path)?;
        Ok(())
    }
}

/// What tells one volume from another: the container's identifier in block 0.
fn identity<D: BlockDevice>(dev: &mut D) -> Result<[u8; 16]> {
    let mut block = vec![0u8; dev.block_size() as usize];
    dev.read(0, &mut block)?;
    block.get(72..88).and_then(|b| b.try_into().ok()).ok_or_else(|| Error::apfs("block 0 is too small"))
}

fn partial_path(journal: &Path) -> PathBuf {
    let mut name = journal.as_os_str().to_owned();
    name.push(".partial");
    name.into()
}

/// Ties an entry to its journal and to its place in it.
fn entry_digest(head: &[u8], index: u64, bno: u64, data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(head);
    h.update(index.to_le_bytes());
    h.update(bno.to_le_bytes());
    h.update(data);
    h.finalize().into()
}

/// Roll back an interrupted commit. Returns the number of blocks restored (0 if no journal).
///
/// Nothing is written unless the whole journal checks out, and belongs to this device.
pub fn recover<D: BlockDevice>(dev: &mut D, journal_path: &Path) -> Result<usize> {
    // left behind while a journal was being written: the volume had not been touched
    let _ = fs::remove_file(partial_path(journal_path));
    if !journal_path.exists() {
        return Ok(0);
    }
    let mut j = File::open(journal_path)?;
    let length = j.metadata()?.len();
    let mut magic = [0u8; 16];
    j.read_exact(&mut magic).map_err(|_| bad_journal("it is too short"))?;
    let before = dev.block_size();
    let entries = match &magic {
        m if m == JOURNAL_MAGIC_2 => read_journal(dev, &mut j, length),
        m if m == JOURNAL_MAGIC => read_old_journal(dev, &mut j, length),
        _ => Err(bad_journal("it is not an undo journal")),
    };
    drop(j);
    let restored = entries.and_then(|entries| {
        for (bno, data) in &entries {
            dev.write(*bno, data)?;
        }
        dev.flush()?;
        Ok(entries.len())
    });
    dev.set_block_size(before);
    let restored = restored?;
    fs::remove_file(journal_path)?;
    Ok(restored)
}

type Entries = Vec<(u64, Vec<u8>)>;

fn bad_journal(why: &str) -> Error {
    Error::apfs(format!("the undo journal cannot be used: {why}. The volume was left as it is"))
}

/// Takes the block size a journal was written with, if it is one APFS can have.
fn journal_block_size<D: BlockDevice>(dev: &mut D, bs: u32) -> Result<usize> {
    if !(4096..=65536).contains(&bs) || !bs.is_power_of_two() {
        return Err(bad_journal("implausible block size"));
    }
    dev.set_block_size(bs);
    Ok(bs as usize)
}

fn read_journal<D: BlockDevice>(dev: &mut D, j: &mut File, length: u64) -> Result<Entries> {
    let mut head = vec![0u8; HEAD];
    head[..16].copy_from_slice(JOURNAL_MAGIC_2);
    j.read_exact(&mut head[16..]).map_err(|_| bad_journal("its header is cut short"))?;
    if Sha256::digest(&head[..HEAD - 32])[..] != head[HEAD - 32..] {
        return Err(bad_journal("its header is damaged"));
    }
    let bs = journal_block_size(dev, rd::u32(&head, 16)?)?;
    let count = rd::u32(&head, 20)? as u64;
    if rd::u64(&head, 24)? != dev.len_blocks() {
        return Err(bad_journal("it was written for a disk of another size"));
    }
    if count.checked_mul(8 + bs as u64 + 32).is_none_or(|n| n + HEAD as u64 != length) {
        return Err(bad_journal("its length does not match its header"));
    }
    let mut entries = Vec::with_capacity(count as usize);
    for index in 0..count {
        let mut record = vec![0u8; 8 + bs + 32];
        j.read_exact(&mut record)?;
        let bno = rd::u64(&record, 0)?;
        if record[8 + bs..] != entry_digest(&head, index, bno, &record[8..8 + bs]) || bno >= dev.len_blocks() {
            return Err(bad_journal("an entry is damaged"));
        }
        entries.push((bno, record[8..8 + bs].to_vec()));
    }
    // every version of block 0 carries the same identifier, so also one written half has it
    if identity(dev)? != head[32..48] {
        return Err(bad_journal("it belongs to another volume"));
    }
    Ok(entries)
}

/// The first format, without checksums or an identity: written by earlier versions and the Python tool.
fn read_old_journal<D: BlockDevice>(dev: &mut D, j: &mut File, length: u64) -> Result<Entries> {
    let mut sizes = [0u8; 8];
    j.read_exact(&mut sizes).map_err(|_| bad_journal("its header is cut short"))?;
    let bs = journal_block_size(dev, rd::u32(&sizes, 0)?)?;
    let count = rd::u32(&sizes, 4)? as u64;
    if count.checked_mul(8 + bs as u64).is_none_or(|n| n + 24 > length) {
        return Err(Error::apfs("undo journal is truncated: it was being written, so the volume was not modified yet"));
    }
    let mut entries = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let mut record = vec![0u8; 8 + bs];
        j.read_exact(&mut record)?;
        let bno = rd::u64(&record, 0)?;
        if bno >= dev.len_blocks() {
            return Err(bad_journal("an entry points outside the disk"));
        }
        entries.push((bno, record[8..].to_vec()));
    }
    Ok(entries)
}
