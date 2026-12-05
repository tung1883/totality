//! Container superblock, checkpoint selection, container object map.
use crate::btree::{omap_lookup, BTree, KeyKind, Resolve};
use crate::checksum::{check_cksum, set_cksum};
use crate::device::BlockDevice;
use crate::tx::Tx;
use crate::{rd, Error, Result, T_CPMAP, T_NXSB};
use std::collections::HashMap;

const NXSB_MAGIC: u32 = 0x4253_584E;
const MAX_CHECKPOINT_BLOCKS: u32 = 1 << 16;

pub struct Container {
    pub bs: u32,
    pub xid: u64,
    pub sb_bno: u64,
    pub sb: Vec<u8>,
    pub desc_base: u64,
    pub desc_blocks: u32,
    /// ephemeral oid -> (paddr, size in bytes, type)
    pub cp_map: HashMap<u64, (u64, u32, u32)>,
    pub block0_matches: bool,
    pub spaceman_oid: u64,
    pub omap_oid: u64,
    pub fs_oids: Vec<u64>,
    pub omap: BTree,
}

impl Container {
    pub fn open<D: BlockDevice>(tx: &mut Tx<D>) -> Result<Self> {
        let b0 = tx.read(0)?;
        if rd::u32(&b0, 32)? != NXSB_MAGIC {
            return Err(Error::apfs("not an APFS container (bad NXSB magic)"));
        }
        let bs = rd::u32(&b0, 36)?;
        if !(4096..=65536).contains(&bs) || !bs.is_power_of_two() {
            return Err(Error::apfs(format!("implausible block size {bs}")));
        }
        tx.dev.set_block_size(bs);
        let b0 = tx.read(0)?;
        if !check_cksum(&b0) {
            return Err(Error::apfs("block 0 checksum failed"));
        }
        if rd::u64(&b0, 64)? & 0x100 != 0 {
            return Err(Error::unsupported("Fusion drives are not supported"));
        }
        if rd::u64(&b0, 0x4F0)? & 0x4 != 0 {
            return Err(Error::unsupported("software-encrypted containers are not supported"));
        }
        let desc_blocks = rd::u32(&b0, 104)?;
        let desc_base = rd::i64(&b0, 112)?;
        if desc_blocks & 0x8000_0000 != 0 || desc_base < 0 {
            return Err(Error::unsupported("non-contiguous checkpoint area"));
        }
        let desc_base = desc_base as u64;
        if desc_blocks > MAX_CHECKPOINT_BLOCKS || desc_base.checked_add(desc_blocks as u64).is_none_or(|end| end > tx.dev.len_blocks()) {
            return Err(Error::apfs(format!("implausible checkpoint area: {desc_blocks} blocks at {desc_base}")));
        }
        let mut best: Option<(u64, u64, Vec<u8>)> = None;
        let mut maps: Vec<(u64, Vec<u8>)> = Vec::new();
        for i in 0..desc_blocks as u64 {
            let b = tx.read(desc_base + i)?;
            let xid = rd::u64(&b, 16)?;
            if !check_cksum(&b) {
                continue;
            }
            let t = rd::u32(&b, 24)? & 0xFFFF;
            if t == T_NXSB && rd::u32(&b, 32)? == NXSB_MAGIC {
                if best.as_ref().is_none_or(|(bx, _, _)| xid > *bx) {
                    best = Some((xid, desc_base + i, b));
                }
            } else if t == T_CPMAP {
                maps.push((xid, b));
            }
        }
        let (xid, sb_bno, sb) = best.ok_or_else(|| Error::apfs("no valid checkpoint superblock"))?;
        let mut cp_map = HashMap::new();
        for (mxid, b) in &maps {
            if *mxid != xid {
                continue;
            }
            for j in 0..rd::u32(b, 36)? as usize {
                let o = 40 + 40 * j;
                let typ = rd::u32(b, o)?;
                let size = rd::u32(b, o + 8)?;
                let oid = rd::u64(b, o + 24)?;
                let paddr = rd::u64(b, o + 32)?;
                cp_map.insert(oid, (paddr, size, typ & 0xFFFF));
            }
        }
        let block0_matches = rd::u64(&b0, 16)? == xid;
        let spaceman_oid = rd::u64(&sb, 152)?;
        let omap_oid = rd::u64(&sb, 160)?;
        let mut fs_oids = Vec::new();
        for i in 0..100 {
            let o = rd::u64(&sb, 184 + 8 * i)?;
            if o != 0 {
                fs_oids.push(o);
            }
        }
        let omap_b = tx.read(omap_oid)?;
        let omap = BTree::new(tx, rd::u64(&omap_b, 48)?, KeyKind::Omap, Resolve::Phys)?;
        Ok(Container {
            bs,
            xid,
            sb_bno,
            sb,
            desc_base,
            desc_blocks,
            cp_map,
            block0_matches,
            spaceman_oid,
            omap_oid,
            fs_oids,
            omap,
        })
    }

    /// Physical block of a container-level virtual object at the current checkpoint.
    pub fn lookup<D: BlockDevice>(&self, tx: &mut Tx<D>, oid: u64) -> Result<u64> {
        omap_lookup(tx, self.omap.root, &self.omap.info, oid, self.xid)
    }

    pub fn next_oid(&mut self, count: u64) -> Result<u64> {
        let v = rd::u64(&self.sb, 88)?;
        let next = v.checked_add(count).ok_or_else(|| Error::apfs("object numbers are exhausted"))?;
        rd::put_u64(&mut self.sb, 88, next);
        Ok(v)
    }

    pub fn flush<D: BlockDevice>(&mut self, tx: &mut Tx<D>) -> Result<()> {
        set_cksum(&mut self.sb);
        tx.write(self.sb_bno, &self.sb)?;
        if self.block0_matches {
            tx.write(0, &self.sb)?;
        }
        Ok(())
    }
}
