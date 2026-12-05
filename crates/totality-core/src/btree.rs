//! Generic APFS B-tree: read path (scan/get/floor). Mutation arrives with the allocator (M3).
use crate::device::BlockDevice;
use crate::node::{parse_node, Node, Rec, TreeInfo};
use crate::tx::Tx;
use crate::{rd, Error, Result, BTF_KV_NONALIGNED, OBJ_ID_MASK, R_DREC, R_FILE_EXTENT, R_SIBLING, R_XATTR};
use std::sync::Arc;

/// Sort key: (object id, record type / xid, number, name bytes).
pub type SKey = (u64, u64, u64, Vec<u8>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Fs { hashed: bool },
    Omap,
    ExtRef,
}

#[derive(Clone, Debug)]
pub enum Resolve {
    /// Index values are physical block numbers.
    Phys,
    /// Index values are virtual oids resolved through this object-map tree.
    Virt { omap_root: u64, omap_info: TreeInfo },
}

pub fn sort_key(kind: KeyKind, key: &[u8]) -> Result<SKey> {
    match kind {
        KeyKind::Omap => Ok((rd::u64(key, 0)?, rd::u64(key, 8)?, 0, Vec::new())),
        KeyKind::ExtRef => {
            let h = rd::u64(key, 0)?;
            Ok((h & OBJ_ID_MASK, h >> 60, 0, Vec::new()))
        }
        KeyKind::Fs { hashed } => {
            let h = rd::u64(key, 0)?;
            let (oid, typ) = (h & OBJ_ID_MASK, h >> 60);
            Ok(match typ {
                R_DREC if hashed => {
                    (oid, typ, (rd::u32(key, 8)? & 0xFFFF_FC00) as u64, rd::name_slice(key, 12).to_vec())
                }
                R_DREC => (oid, typ, 0, rd::name_slice(key, 10).to_vec()),
                R_XATTR => (oid, typ, 0, rd::name_slice(key, 10).to_vec()),
                R_FILE_EXTENT | R_SIBLING => (oid, typ, rd::u64(key, 8)?, Vec::new()),
                _ => (oid, typ, 0, Vec::new()),
            })
        }
    }
}

/// Object-map lookup: the physical block of `oid` at the newest xid <= `xid`.
pub fn omap_lookup<D: BlockDevice>(
    tx: &mut Tx<D>,
    omap_root: u64,
    omap_info: &TreeInfo,
    oid: u64,
    xid: u64,
) -> Result<u64> {
    let t = BTree::with_info(omap_root, omap_info.clone(), KeyKind::Omap, Resolve::Phys);
    match t.floor(tx, &(oid, xid, 0, Vec::new()))? {
        Some((k, v)) if rd::u64(&k, 0)? == oid => Ok(rd::i64(&v, 8)? as u64),
        _ => Err(Error::apfs(format!("object {oid} not in object map"))),
    }
}

/// Most nodes one walk may visit, however large the disk.
const MAX_VISITS: u64 = 4 << 20;

/// A child sits exactly one level below its parent, so no walk can go round in circles.
fn check_level(node: &Node, expected: Option<u16>) -> Result<()> {
    if expected.is_some_and(|level| node.level != level) {
        return Err(Error::apfs(format!("node {}: level {} where {} belongs", node.bno, node.level, expected.unwrap_or(0))));
    }
    Ok(())
}

pub struct BTree {
    pub root: u64,
    pub kind: KeyKind,
    pub resolve: Resolve,
    pub info: TreeInfo,
    pub aligned: bool,
    pub info_dirty: bool,
    /// Physical trees need parent xid >= child xid.
    pub physical: bool,
    /// xid stamped on nodes created by splits (must match their omap key).
    pub new_xid: Option<u64>,
}

impl BTree {
    pub fn new<D: BlockDevice>(tx: &mut Tx<D>, root: u64, kind: KeyKind, resolve: Resolve) -> Result<Self> {
        let info = TreeInfo::parse(&tx.read(root)?)?;
        Ok(Self::with_info(root, info, kind, resolve))
    }

    pub fn with_info(root: u64, info: TreeInfo, kind: KeyKind, resolve: Resolve) -> Self {
        let aligned = info.flags & BTF_KV_NONALIGNED == 0;
        BTree { root, kind, resolve, info, aligned, info_dirty: false, physical: false, new_xid: None }
    }

    pub fn keyfn(&self, key: &[u8]) -> Result<SKey> {
        sort_key(self.kind, key)
    }

    /// Map an index value (child id) to a block number.
    pub fn resolve_child<D: BlockDevice>(&self, tx: &mut Tx<D>, id: u64) -> Result<u64> {
        match &self.resolve {
            Resolve::Phys => Ok(id),
            Resolve::Virt { omap_root, omap_info } => omap_lookup(tx, *omap_root, omap_info, id, u64::MAX),
        }
    }

    /// The node in block `bno`, from memory when it was read before.
    pub fn load<D: BlockDevice>(&self, tx: &mut Tx<D>, bno: u64) -> Result<Arc<Node>> {
        if let Some(n) = tx.cached_node(bno) {
            return Ok(n);
        }
        let node = Arc::new(parse_node(bno, &tx.read(bno)?, &self.info)?);
        tx.cache_node(node.clone());
        Ok(node)
    }

    /// Visit records in order; `lo` inclusive / `hi` exclusive (pruning is best effort).
    /// The callback returns `false` to stop early.
    pub fn scan_with<D: BlockDevice>(
        &self,
        tx: &mut Tx<D>,
        lo: Option<&SKey>,
        hi: Option<&SKey>,
        f: &mut dyn FnMut(&[u8], &[u8]) -> Result<bool>,
    ) -> Result<()> {
        let mut budget = tx.dev.len_blocks().min(MAX_VISITS);
        self.scan_node(tx, self.root, None, lo, hi, &mut budget, f).map(|_| ())
    }

    fn scan_node<D: BlockDevice>(
        &self,
        tx: &mut Tx<D>,
        bno: u64,
        level: Option<u16>,
        lo: Option<&SKey>,
        hi: Option<&SKey>,
        budget: &mut u64,
        f: &mut dyn FnMut(&[u8], &[u8]) -> Result<bool>,
    ) -> Result<bool> {
        *budget = budget.checked_sub(1).ok_or_else(|| Error::apfs("tree walk does not end: the tree is damaged"))?;
        let node = self.load(tx, bno)?;
        check_level(&node, level)?;
        if node.leaf() {
            for (k, v) in &node.recs {
                let sk = self.keyfn(k)?;
                if lo.is_some_and(|lo| sk < *lo) {
                    continue;
                }
                if hi.is_some_and(|hi| sk >= *hi) {
                    return Ok(false);
                }
                if !f(k, v)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let keys = node.recs.iter().map(|(k, _)| self.keyfn(k)).collect::<Result<Vec<_>>>()?;
        for (i, (_, v)) in node.recs.iter().enumerate() {
            if hi.is_some_and(|hi| keys[i] >= *hi) {
                return Ok(false);
            }
            if i + 1 < keys.len() && lo.is_some_and(|lo| keys[i + 1] <= *lo) {
                continue;
            }
            let child = self.resolve_child(tx, rd::u64(v, 0)?)?;
            if !self.scan_node(tx, child, Some(node.level - 1), lo, hi, budget, f)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn scan<D: BlockDevice>(&self, tx: &mut Tx<D>, lo: Option<&SKey>, hi: Option<&SKey>) -> Result<Vec<Rec>> {
        let mut out = Vec::new();
        self.scan_with(tx, lo, hi, &mut |k, v| {
            out.push((k.to_vec(), v.to_vec()));
            Ok(true)
        })?;
        Ok(out)
    }

    /// The leaf that would hold `skey`.
    pub fn find_leaf<D: BlockDevice>(&self, tx: &mut Tx<D>, skey: &SKey) -> Result<Arc<Node>> {
        let mut bno = self.root;
        let mut level = None;
        loop {
            let node = self.load(tx, bno)?;
            check_level(&node, level)?;
            if node.leaf() {
                return Ok(node);
            }
            let mut idx = 0;
            for (i, (k, _)) in node.recs.iter().enumerate() {
                if self.keyfn(k)? <= *skey {
                    idx = i;
                } else {
                    break;
                }
            }
            let child = node.recs.get(idx).ok_or_else(|| Error::apfs("empty index node"))?;
            level = Some(node.level - 1);
            bno = self.resolve_child(tx, rd::u64(&child.1, 0)?)?;
        }
    }

    pub fn get<D: BlockDevice>(&self, tx: &mut Tx<D>, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let skey = self.keyfn(key)?;
        let leaf = self.find_leaf(tx, &skey)?;
        for (k, v) in &leaf.recs {
            if self.keyfn(k)? == skey {
                return Ok(Some(v.clone()));
            }
        }
        Ok(None)
    }

    /// Last record with sort key <= `skey`.
    pub fn floor<D: BlockDevice>(&self, tx: &mut Tx<D>, skey: &SKey) -> Result<Option<Rec>> {
        let leaf = self.find_leaf(tx, skey)?;
        let mut best = None;
        for (k, v) in &leaf.recs {
            if self.keyfn(k)? <= *skey {
                best = Some((k, v));
            } else {
                break;
            }
        }
        Ok(best.map(|(k, v)| (k.clone(), v.clone())))
    }
}
