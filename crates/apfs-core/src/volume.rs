//! Volume superblock and its three trees (fs, extent-reference, object map).
use crate::btree::{omap_lookup, BTree, KeyKind, Resolve};
use crate::btree_mut::NodeAlloc;
use crate::node::Node;
use crate::space::Space;
use crate::container::Container;
use crate::device::BlockDevice;
use crate::tx::Tx;
use crate::{
    rd, Error, Result, FS_UNENCRYPTED, INCOMPAT_CASE_INSENSITIVE, INCOMPAT_NORM_INSENSITIVE, INCOMPAT_SEALED,
};

pub mod off {
    pub const FEATURES: usize = 0x28;
    pub const INCOMPAT: usize = 0x38;
    pub const FS_ALLOC: usize = 0x58;
    pub const OMAP_OID: usize = 0x80;
    pub const ROOT_OID: usize = 0x88;
    pub const EXTREF_OID: usize = 0x90;
    pub const SNAP_OID: usize = 0x98;
    pub const NEXT_OBJ: usize = 0xB0;
    pub const FILES: usize = 0xB8;
    pub const DIRS: usize = 0xC0;
    pub const SYMLINKS: usize = 0xC8;
    pub const OTHER: usize = 0xD0;
    pub const SNAPS: usize = 0xD8;
    pub const ALLOCED: usize = 0xE0;
    pub const FREED: usize = 0xE8;
    pub const LAST_MOD: usize = 0x100;
    pub const FS_FLAGS: usize = 0x108;
}

pub struct Volume {
    pub bs: u32,
    pub vsb_bno: u64,
    pub vsb: Vec<u8>,
    pub incompat: u64,
    pub name: String,
    pub case_fold: bool,
    pub hashed: bool,
    pub xid: u64,
    pub omap: BTree,
    pub fs: BTree,
    pub ext: BTree,
}

impl Volume {
    pub fn open<D: BlockDevice>(cont: &Container, tx: &mut Tx<D>, index: usize) -> Result<Self> {
        let oid = *cont.fs_oids.get(index).ok_or_else(|| Error::apfs("no such volume"))?;
        let vsb_bno = cont.lookup(tx, oid)?;
        let vsb = tx.read(vsb_bno)?;
        if rd::u32(&vsb, 32)? != 0x4253_5041 {
            return Err(Error::apfs("bad volume superblock magic"));
        }
        let incompat = rd::u64(&vsb, off::INCOMPAT)?;
        if rd::u64(&vsb, off::FS_FLAGS)? & FS_UNENCRYPTED == 0 {
            return Err(Error::unsupported("encrypted volumes are not supported"));
        }
        if incompat & INCOMPAT_SEALED != 0 {
            return Err(Error::unsupported("sealed volumes are not supported"));
        }
        if rd::u64(&vsb, off::SNAPS)? != 0 {
            return Err(Error::unsupported(
                "volumes with snapshots are not supported (in-place edits would corrupt them)",
            ));
        }
        let name_raw = &vsb[0x2C0..0x3C0];
        let name_end = name_raw.iter().position(|&b| b == 0).unwrap_or(name_raw.len());
        let name = String::from_utf8_lossy(&name_raw[..name_end]).into_owned();
        let case_fold = incompat & INCOMPAT_CASE_INSENSITIVE != 0;
        let hashed = incompat & (INCOMPAT_CASE_INSENSITIVE | INCOMPAT_NORM_INSENSITIVE) != 0;
        let omap_b = tx.read(rd::u64(&vsb, off::OMAP_OID)?)?;
        if rd::u32(&omap_b, 36)? != 0 {
            return Err(Error::unsupported("volume object map has snapshots"));
        }
        let mut omap = BTree::new(tx, rd::u64(&omap_b, 48)?, KeyKind::Omap, Resolve::Phys)?;
        let virt = Resolve::Virt { omap_root: omap.root, omap_info: omap.info.clone() };
        let root_bno = omap_lookup(tx, omap.root, &omap.info, rd::u64(&vsb, off::ROOT_OID)?, u64::MAX)?;
        let fs = BTree::new(tx, root_bno, KeyKind::Fs { hashed }, virt)?;
        let mut ext = BTree::new(tx, rd::u64(&vsb, off::EXTREF_OID)?, KeyKind::ExtRef, Resolve::Phys)?;
        let mut fs = fs;
        let xid = rd::u64(&vsb, 16)?;
        // new objects are stamped with the volume superblock's xid (never newer than it)
        for t in [&mut fs, &mut ext, &mut omap] {
            t.new_xid = Some(xid);
        }
        ext.physical = true;
        omap.physical = true;
        Ok(Volume { bs: cont.bs, vsb_bno, vsb, incompat, name, case_fold, hashed, xid, omap, fs, ext })
    }

    pub fn u64(&self, o: usize) -> u64 {
        rd::u64(&self.vsb, o).unwrap_or(0)
    }

    pub fn set_u64(&mut self, o: usize, v: u64) {
        rd::put_u64(&mut self.vsb, o, v);
    }

    pub fn add(&mut self, o: usize, d: i64) {
        let v = self.u64(o).wrapping_add(d as u64);
        self.set_u64(o, v);
    }

    pub fn lookup<D: BlockDevice>(&self, tx: &mut Tx<D>, oid: u64) -> Result<u64> {
        omap_lookup(tx, self.omap.root, &self.omap.info, oid, u64::MAX)
    }
}

fn count_blocks(vsb: &mut [u8], n: i64) {
    for o in [off::FS_ALLOC, off::ALLOCED] {
        let v = rd::u64(vsb, o).unwrap_or(0).wrapping_add(n as u64);
        rd::put_u64(vsb, o, v);
    }
}

fn uncount_blocks(vsb: &mut [u8], n: u64) {
    let a = rd::u64(vsb, off::FS_ALLOC).unwrap_or(0).wrapping_sub(n);
    rd::put_u64(vsb, off::FS_ALLOC, a);
    let f = rd::u64(vsb, off::FREED).unwrap_or(0) + n;
    rd::put_u64(vsb, off::FREED, f);
}

/// Count `n` newly allocated blocks in the volume superblock.
pub fn count_alloc(vsb: &mut [u8], n: u64) {
    count_blocks(vsb, n as i64);
}

/// Count `n` freed blocks in the volume superblock.
pub fn count_free(vsb: &mut [u8], n: u64) {
    uncount_blocks(vsb, n);
}

/// Allocator for trees whose children are physical blocks (object map, extent-reference tree).
pub struct PhysAlloc<'a, D: BlockDevice> {
    pub tx: &'a mut Tx<D>,
    pub space: &'a mut Space,
    pub vsb: &'a mut Vec<u8>,
}

impl<D: BlockDevice> NodeAlloc<D> for PhysAlloc<'_, D> {
    fn tx(&mut self) -> &mut Tx<D> {
        self.tx
    }
    fn alloc(&mut self) -> Result<(u64, u64)> {
        let bno = self.space.alloc_block(self.tx)?;
        count_blocks(self.vsb, 1);
        Ok((bno, bno))
    }
    fn free(&mut self, node: &Node) -> Result<()> {
        self.space.free_run(self.tx, node.bno, 1)?;
        uncount_blocks(self.vsb, 1);
        Ok(())
    }
}

/// Allocator for the fs tree: children are virtual oids registered in the volume object map.
pub struct VirtAlloc<'a, D: BlockDevice> {
    pub tx: &'a mut Tx<D>,
    pub space: &'a mut Space,
    pub vsb: &'a mut Vec<u8>,
    pub cont: &'a mut Container,
    pub omap: &'a mut BTree,
    pub xid: u64,
    pub bs: u32,
}

impl<D: BlockDevice> NodeAlloc<D> for VirtAlloc<'_, D> {
    fn tx(&mut self) -> &mut Tx<D> {
        self.tx
    }
    fn alloc(&mut self) -> Result<(u64, u64)> {
        let bno = self.space.alloc_block(self.tx)?;
        count_blocks(self.vsb, 1);
        let oid = self.cont.next_oid(1)?;
        let mut key = [0u8; 16];
        rd::put_u64(&mut key, 0, oid);
        rd::put_u64(&mut key, 8, self.xid);
        let mut val = [0u8; 16];
        rd::put_u32(&mut val, 4, self.bs);
        rd::put_u64(&mut val, 8, bno);
        let mut pa = PhysAlloc { tx: self.tx, space: self.space, vsb: self.vsb };
        self.omap.insert(&mut pa, &key, &val)?;
        Ok((oid, bno))
    }
    fn free(&mut self, node: &Node) -> Result<()> {
        let lo = (node.oid, 0, 0, Vec::new());
        let hi = (node.oid + 1, 0, 0, Vec::new());
        let keys: Vec<Vec<u8>> = self.omap.scan(self.tx, Some(&lo), Some(&hi))?.into_iter().map(|(k, _)| k).collect();
        for k in keys {
            let mut pa = PhysAlloc { tx: self.tx, space: self.space, vsb: self.vsb };
            self.omap.delete(&mut pa, &k)?;
        }
        self.space.free_run(self.tx, node.bno, 1)?;
        uncount_blocks(self.vsb, 1);
        Ok(())
    }
}
