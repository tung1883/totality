//! Space manager: chunk-info blocks and allocation bitmaps; edited in place.
use crate::container::Container;
use crate::device::BlockDevice;
use crate::tx::Tx;
use crate::checksum::set_cksum;
use crate::{rd, Error, Result};
use std::collections::{HashMap, HashSet};

pub const SM_DEV0: usize = 48;

#[derive(Clone, Copy, Debug)]
pub struct ChunkInfo {
    pub cib_bno: u64,
    pub off: usize,
    pub addr: u64,
    pub count: u32,
    pub free: u32,
    pub bitmap: u64,
}

pub struct Space {
    pub bs: usize,
    pub sm_bno: u64,
    pub sm_blocks: u64,
    pub sm: Vec<u8>,
    pub blocks_per_chunk: u32,
    pub chunks_per_cib: u32,
    pub block_count: u64,
    pub chunk_count: u64,
    pub cib_count: u32,
    pub cab_count: u32,
    pub free_count: u64,
    pub addr_offset: u32,
    /// chunk-info blocks in spaceman order
    pub cibs: Vec<(u64, Vec<u8>)>,
    /// (index into `cibs`, entry index) per chunk
    pub chunks: Vec<(usize, usize)>,
    pub bitmaps: HashMap<u64, Vec<u8>>,
    pub dirty_cibs: HashSet<usize>,
    /// (start, count) of runs freed since the last commit: the volume on the disk still uses them
    pub held: Vec<(u64, u64)>,
    pub hint: usize,
    /// container xid stamped into touched chunk-info entries
    pub xid: u64,
}

impl Space {
    pub fn open<D: BlockDevice>(cont: &Container, tx: &mut Tx<D>) -> Result<Self> {
        let &(sm_bno, size, _) = cont
            .cp_map
            .get(&cont.spaceman_oid)
            .ok_or_else(|| Error::apfs("spaceman not found in checkpoint"))?;
        let bs = cont.bs as usize;
        let sm_blocks = size as u64 / bs as u64;
        let sm = tx.read_range(sm_bno, sm_blocks)?;
        let blocks_per_chunk = rd::u32(&sm, 36)?;
        let chunks_per_cib = rd::u32(&sm, 40)?;
        let block_count = rd::u64(&sm, SM_DEV0)?;
        let chunk_count = rd::u64(&sm, SM_DEV0 + 8)?;
        let cib_count = rd::u32(&sm, SM_DEV0 + 16)?;
        let cab_count = rd::u32(&sm, SM_DEV0 + 20)?;
        let free_count = rd::u64(&sm, SM_DEV0 + 24)?;
        let addr_offset = rd::u32(&sm, SM_DEV0 + 32)?;
        let per = bs as u64 * 8;
        if blocks_per_chunk == 0 || blocks_per_chunk as u64 > per {
            return Err(Error::apfs(format!("implausible chunk size of {blocks_per_chunk} blocks")));
        }
        if block_count > tx.dev.len_blocks() || free_count > block_count {
            return Err(Error::apfs("the space manager counts more blocks than the disk has"));
        }
        if cib_count as usize > sm.len().saturating_sub(addr_offset as usize) / 8 {
            return Err(Error::apfs(format!("implausible number of chunk-info blocks: {cib_count}")));
        }
        if cab_count != 0 {
            return Err(Error::unsupported("containers with chunk-info address blocks (very large) are not supported"));
        }
        let mut cibs = Vec::new();
        let mut chunks = Vec::new();
        for i in 0..cib_count as usize {
            let cib_bno = rd::u64(&sm, addr_offset as usize + 8 * i)?;
            let b = tx.read(cib_bno)?;
            let n = rd::u32(&b, 36)? as usize;
            if n > bs.saturating_sub(40) / 32 || chunks.len() as u64 + n as u64 > block_count.div_ceil(blocks_per_chunk as u64) {
                return Err(Error::apfs(format!("chunk-info block {cib_bno} lists too many chunks")));
            }
            for e in 0..n {
                chunks.push((cibs.len(), e));
            }
            cibs.push((cib_bno, b));
        }
        Ok(Space {
            bs,
            sm_bno,
            sm_blocks,
            sm,
            blocks_per_chunk,
            chunks_per_cib,
            block_count,
            chunk_count,
            cib_count,
            cab_count,
            free_count,
            addr_offset,
            cibs,
            chunks,
            bitmaps: HashMap::new(),
            dirty_cibs: HashSet::new(),
            held: Vec::new(),
            hint: 0,
            xid: cont.xid,
        })
    }

    pub fn chunk(&self, chunk: usize) -> Result<ChunkInfo> {
        let &(ci, e) = self.chunks.get(chunk).ok_or_else(|| Error::apfs("chunk index out of range"))?;
        let (cib_bno, buf) = &self.cibs[ci];
        let off = 40 + 32 * e;
        let info = ChunkInfo {
            cib_bno: *cib_bno,
            off,
            addr: rd::u64(buf, off + 8)?,
            count: rd::u32(buf, off + 16)?,
            free: rd::u32(buf, off + 20)? & 0xF_FFFF,
            bitmap: rd::u64(buf, off + 24)?,
        };
        let inside = info.addr.checked_add(info.count as u64).is_some_and(|end| end <= self.block_count);
        if !inside || info.count > self.blocks_per_chunk || info.free > info.count {
            return Err(Error::apfs(format!("chunk {chunk} describes blocks that cannot be")));
        }
        Ok(info)
    }

    pub fn free_by_chunks(&self) -> Result<u64> {
        let mut t = 0;
        for i in 0..self.chunks.len() {
            t += self.chunk(i)?.free as u64;
        }
        Ok(t)
    }

    fn set_ci(&mut self, chunk: usize, free: Option<u32>, bmap: Option<u64>) {
        let (ci, e) = self.chunks[chunk];
        let off = 40 + 32 * e;
        let buf = &mut self.cibs[ci].1;
        if let Some(f) = free {
            rd::put_u32(buf, off + 20, f);
        }
        if let Some(b) = bmap {
            rd::put_u64(buf, off + 24, b);
        }
        rd::put_u64(buf, off, self.xid);
        self.dirty_cibs.insert(ci);
    }

    fn bitmap<D: BlockDevice>(&mut self, tx: &mut Tx<D>, bno: u64) -> Result<&mut Vec<u8>> {
        if !self.bitmaps.contains_key(&bno) {
            let b = tx.read(bno)?;
            self.bitmaps.insert(bno, b);
        }
        Ok(self.bitmaps.get_mut(&bno).unwrap())
    }

    /// Allocate one block from the internal pool (for a new chunk bitmap).
    fn ip_alloc<D: BlockDevice>(&mut self, tx: &mut Tx<D>) -> Result<u64> {
        let ip_blocks = rd::u64(&self.sm, 152)?;
        let bm_size = rd::u32(&self.sm, 160)? as u64;
        let bm_base = rd::u64(&self.sm, 168)?;
        let ip_base = rd::u64(&self.sm, 176)?;
        let bm_off = rd::u32(&self.sm, 328)? as usize;
        let per = self.bs as u64 * 8;
        let pool_inside = ip_base.checked_add(ip_blocks).is_some_and(|end| end <= self.block_count);
        if !pool_inside || bm_size > ip_blocks.div_ceil(per) {
            return Err(Error::apfs("the internal pool lies outside the disk"));
        }
        for i in 0..bm_size {
            let idx = rd::u16(&self.sm, bm_off + 2 * i as usize)? as u64;
            let limit = per.min(ip_blocks.saturating_sub(i * per));
            let block = bm_base.checked_add(idx).ok_or_else(|| Error::apfs("internal pool bitmap outside the disk"))?;
            let bm = self.bitmap(tx, block)?;
            if let Some(j) = first_clear(bm, 0, limit) {
                set_bits(bm, j, 1);
                return Ok(ip_base + i * per + j);
            }
        }
        Err(Error::apfs("internal pool is full"))
    }

    /// Allocate up to `want` contiguous blocks; returns (start, count). For metadata, which is buffered until the
    /// commit; file data goes to [`alloc_data_run`](Self::alloc_data_run).
    pub fn alloc_run<D: BlockDevice>(&mut self, tx: &mut Tx<D>, want: u64) -> Result<(u64, u64)> {
        self.alloc_where(tx, want, false)
    }

    /// Like [`alloc_run`](Self::alloc_run), for blocks that are written straight to the device: never one freed in
    /// this transaction, whose old content must survive a cancel and stays readable until the commit.
    pub fn alloc_data_run<D: BlockDevice>(&mut self, tx: &mut Tx<D>, want: u64) -> Result<(u64, u64)> {
        self.alloc_where(tx, want, true)
    }

    fn alloc_where<D: BlockDevice>(&mut self, tx: &mut Tx<D>, want: u64, data: bool) -> Result<(u64, u64)> {
        let per = self.bs as u64 * 8;
        for chunk in self.hint..self.chunks.len() {
            let c = self.chunk(chunk)?;
            if c.free == 0 {
                self.hint = chunk + 1;
                continue;
            }
            let mut bmap = c.bitmap;
            if bmap == 0 {
                bmap = self.ip_alloc(tx)?;
                self.bitmaps.insert(bmap, vec![0u8; self.bs]);
                self.set_ci(chunk, None, Some(bmap));
            }
            let held: Vec<(u64, u64)> = if data { self.held.clone() } else { Vec::new() };
            let free_before = self.free_count;
            let bm = self.bitmap(tx, bmap)?;
            let valid = (c.count as u64).min(per);
            let mut from = 0;
            let found = loop {
                let Some(pos) = first_clear(bm, from, valid) else { break None };
                let at = c.addr + pos;
                match held.iter().find(|(s, n)| (*s..*s + *n).contains(&at)) {
                    Some((s, n)) => from = s + n - c.addr,
                    None => break Some(pos),
                }
            };
            let Some(pos) = found else { continue };
            // the run ends where the next held one begins
            let next_held = held.iter().map(|h| h.0).filter(|&s| s > c.addr + pos).min().map_or(u64::MAX, |s| s - c.addr - pos);
            let run = clear_run(bm, pos, per).min(c.count as u64 - pos).min(want).min(next_held);
            let counted = (c.free as u64).checked_sub(run).zip(free_before.checked_sub(run));
            let Some((free, total)) = counted.filter(|_| run > 0) else {
                return Err(Error::apfs(format!("chunk {chunk} has more free blocks than it counts")));
            };
            set_bits(bm, pos, run);
            self.set_ci(chunk, Some(free as u32), None);
            self.free_count = total;
            return Ok((c.addr + pos, run));
        }
        Err(Error::NoSpace("There is not enough free space on the disk.".into()))
    }

    pub fn alloc_block<D: BlockDevice>(&mut self, tx: &mut Tx<D>) -> Result<u64> {
        Ok(self.alloc_run(tx, 1)?.0)
    }

    pub fn free_run<D: BlockDevice>(&mut self, tx: &mut Tx<D>, mut start: u64, mut count: u64) -> Result<()> {
        let bpc = self.blocks_per_chunk as u64;
        self.held.push((start, count));
        while count > 0 {
            let chunk = (start / bpc) as usize;
            let c = self.chunk(chunk)?;
            let n = count.min((c.addr + c.count as u64).saturating_sub(start));
            if start < c.addr || n == 0 {
                return Err(Error::apfs(format!("block {start} does not belong to chunk {chunk}")));
            }
            if c.bitmap == 0 {
                return Err(Error::apfs("freeing blocks in a chunk that has no bitmap"));
            }
            let bm = self.bitmap(tx, c.bitmap)?;
            let at = start - c.addr;
            if clear_run_set(bm, at, n) != n {
                return Err(Error::apfs(format!("freeing blocks that are not allocated ({start}+{n})")));
            }
            for b in at..at + n {
                bm[(b / 8) as usize] &= !(1 << (b % 8));
            }
            if c.free as u64 + n > c.count as u64 {
                return Err(Error::apfs(format!("chunk {chunk} would have more free blocks than blocks")));
            }
            self.set_ci(chunk, Some(c.free + n as u32), None);
            self.free_count = self.free_count.saturating_add(n);
            start += n;
            count -= n;
        }
        self.hint = 0;
        Ok(())
    }

    /// Whether `bno` is marked in use (blocks outside any chunk, or in a chunk without a bitmap, count as free).
    pub fn is_allocated<D: BlockDevice>(&mut self, tx: &mut Tx<D>, bno: u64) -> Result<bool> {
        let chunk = (bno / self.blocks_per_chunk as u64) as usize;
        if chunk >= self.chunks.len() {
            return Ok(false);
        }
        let c = self.chunk(chunk)?;
        if c.bitmap == 0 {
            return Ok(false);
        }
        let Some(at) = bno.checked_sub(c.addr).filter(|&at| at < c.count as u64) else { return Ok(false) };
        let bm = self.bitmap(tx, c.bitmap)?;
        Ok(bit(bm, at))
    }

    pub fn flush<D: BlockDevice>(&mut self, tx: &mut Tx<D>) -> Result<()> {
        for (bno, bm) in &self.bitmaps {
            tx.write(*bno, bm)?;
        }
        for &ci in &self.dirty_cibs {
            let (bno, buf) = &mut self.cibs[ci];
            set_cksum(buf);
            tx.write(*bno, buf)?;
        }
        rd::put_u64(&mut self.sm, SM_DEV0 + 24, self.free_count);
        set_cksum(&mut self.sm);
        tx.write_range(self.sm_bno, &self.sm)
    }
}

fn bit(bm: &[u8], i: u64) -> bool {
    bm[(i / 8) as usize] >> (i % 8) & 1 != 0
}

/// First clear bit in [from, limit).
fn first_clear(bm: &[u8], from: u64, limit: u64) -> Option<u64> {
    let mut i = from;
    while i < limit {
        if i % 8 == 0 && bm[(i / 8) as usize] == 0xFF {
            i += 8;
            continue;
        }
        if !bit(bm, i) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Length of the clear run starting at `pos`, up to `limit` bits.
fn clear_run(bm: &[u8], pos: u64, limit: u64) -> u64 {
    let mut i = pos;
    while i < limit && !bit(bm, i) {
        i += 1;
    }
    i - pos
}

/// How many of the `n` bits from `pos` are set.
fn clear_run_set(bm: &[u8], pos: u64, n: u64) -> u64 {
    (pos..pos + n).filter(|&i| bit(bm, i)).count() as u64
}

fn set_bits(bm: &mut [u8], pos: u64, n: u64) {
    for i in pos..pos + n {
        bm[(i / 8) as usize] |= 1 << (i % 8);
    }
}
