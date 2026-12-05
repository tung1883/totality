//! B-tree mutation: insert/replace/delete with node splitting (port of `BTree` writes in apfs_native.py).
use crate::btree::{BTree, SKey};
use crate::checksum::set_cksum;
use crate::device::BlockDevice;
use crate::node::{build_node, Node, Rec, FOOTER};
use crate::tx::Tx;
use crate::{rd, Error, Result, BT_LEAF, BT_ROOT, T_BTNODE};

/// Node allocation hooks for tree mutation. `alloc` returns (child id for the parent's index record, block).
pub trait NodeAlloc<D: BlockDevice> {
    fn tx(&mut self) -> &mut Tx<D>;
    fn alloc(&mut self) -> Result<(u64, u64)>;
    /// Release a node removed from the tree.
    fn free(&mut self, node: &Node) -> Result<()>;
}

type Path = Vec<(Node, usize)>;

/// The tree's own counts of keys and nodes come from the disk and can be anything.
fn counted(count: u64, change: i64) -> Result<u64> {
    count.checked_add_signed(change).ok_or_else(|| Error::apfs("a tree's count of keys or nodes cannot be true"))
}

impl BTree {
    fn find_path<D: BlockDevice>(&self, tx: &mut Tx<D>, skey: &SKey) -> Result<Path> {
        let mut bno = self.root;
        let mut path = Vec::new();
        loop {
            let node = Node::clone(&*self.load(tx, bno)?); // a copy to change
            if node.leaf() {
                path.push((node, 0));
                return Ok(path);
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
            let next = self.resolve_child(tx, rd::u64(&child.1, 0)?)?;
            path.push((node, idx));
            bno = next;
        }
    }

    fn note(&mut self, key: &[u8], val: &[u8]) -> Result<()> {
        self.info.key_count = counted(self.info.key_count, 1)?;
        self.info.longest_key = self.info.longest_key.max(key.len() as u32);
        self.info.longest_val = self.info.longest_val.max(val.len() as u32);
        self.info_dirty = true;
        Ok(())
    }

    pub fn insert<D: BlockDevice>(&mut self, a: &mut dyn NodeAlloc<D>, key: &[u8], val: &[u8]) -> Result<()> {
        let skey = self.keyfn(key)?;
        let mut path = self.find_path(a.tx(), &skey)?;
        let leaf = &mut path.last_mut().unwrap().0;
        let mut pos = 0;
        while pos < leaf.recs.len() && self.keyfn(&leaf.recs[pos].0)? < skey {
            pos += 1;
        }
        if pos < leaf.recs.len() && self.keyfn(&leaf.recs[pos].0)? == skey {
            return Err(Error::apfs(format!("duplicate key in tree: {skey:?}")));
        }
        leaf.recs.insert(pos, (key.to_vec(), val.to_vec()));
        self.note(key, val)?;
        self.store(a, &mut path)
    }

    pub fn replace<D: BlockDevice>(&mut self, a: &mut dyn NodeAlloc<D>, key: &[u8], val: &[u8]) -> Result<()> {
        let skey = self.keyfn(key)?;
        let mut path = self.find_path(a.tx(), &skey)?;
        let leaf = &mut path.last_mut().unwrap().0;
        for i in 0..leaf.recs.len() {
            if self.keyfn(&leaf.recs[i].0)? == skey {
                leaf.recs[i].1 = val.to_vec();
                self.info.longest_val = self.info.longest_val.max(val.len() as u32);
                self.info_dirty = true;
                return self.store(a, &mut path);
            }
        }
        Err(Error::apfs(format!("key not found for replace: {skey:?}")))
    }

    pub fn delete<D: BlockDevice>(&mut self, a: &mut dyn NodeAlloc<D>, key: &[u8]) -> Result<()> {
        let skey = self.keyfn(key)?;
        let mut path = self.find_path(a.tx(), &skey)?;
        let leaf = &mut path.last_mut().unwrap().0;
        let mut found = None;
        for (i, (k, _)) in leaf.recs.iter().enumerate() {
            if self.keyfn(k)? == skey {
                found = Some(i);
                break;
            }
        }
        let Some(i) = found else {
            return Err(Error::apfs(format!("key not found for delete: {skey:?}")));
        };
        leaf.recs.remove(i);
        self.info.key_count = counted(self.info.key_count, -1)?;
        self.info_dirty = true;
        let mut i = path.len() as isize - 1;
        while i >= 0 {
            let iu = i as usize;
            if iu > 0 && path[iu].0.recs.is_empty() {
                // empty children must not exist: unlink and free
                let node = path[iu].0.clone();
                a.free(&node)?;
                self.info.node_count = counted(self.info.node_count, -1)?;
                let pidx = path[iu - 1].1;
                path[iu - 1].0.recs.remove(pidx);
                i -= 1;
                continue;
            }
            let mut parent_changed = false;
            if iu > 0 {
                let first = path[iu].0.recs[0].0.clone();
                let pidx = path[iu - 1].1;
                if path[iu - 1].0.recs[pidx].0 != first {
                    path[iu - 1].0.recs[pidx].0 = first;
                    parent_changed = true;
                }
            }
            if iu == 0 && !path[0].0.leaf() && path[0].0.recs.is_empty() {
                // tree emptied: root becomes an empty leaf
                path[0].0.flags |= BT_LEAF;
                path[0].0.level = 0;
            }
            if !self.write(a.tx(), &path[iu].0)? {
                return Err(Error::apfs("node does not fit after delete"));
            }
            if iu == 0 || !parent_changed {
                break;
            }
            i -= 1;
        }
        Ok(())
    }

    fn write<D: BlockDevice>(&self, tx: &mut Tx<D>, node: &Node) -> Result<bool> {
        match build_node(node, &self.info, tx.bs(), self.aligned) {
            None => Ok(false),
            Some(b) => {
                tx.write(node.bno, &b)?;
                Ok(true)
            }
        }
    }

    /// A new non-root node shaped like `like`; returns (node, child id for the parent's index record).
    fn new_node<D: BlockDevice>(
        &mut self,
        a: &mut dyn NodeAlloc<D>,
        like: &Node,
        recs: Vec<Rec>,
        flags: u16,
        level: u16,
    ) -> Result<(Node, u64)> {
        let (child_id, bno) = a.alloc()?;
        let node = Node {
            bno,
            otype: (like.otype & 0xFFFF_0000) | T_BTNODE,
            subtype: like.subtype,
            oid: child_id,
            xid: self.new_xid.filter(|&x| x != 0).unwrap_or(like.xid),
            flags,
            level,
            recs,
        };
        self.info.node_count = counted(self.info.node_count, 1)?;
        self.info_dirty = true;
        Ok((node, child_id))
    }

    /// Write path[-1], splitting upward as needed, and keep ancestors' first-key entries exact.
    fn store<D: BlockDevice>(&mut self, a: &mut dyn NodeAlloc<D>, path: &mut Path) -> Result<()> {
        let nodes_before = self.info.node_count;
        self.store_path(a, path)?;
        if let (true, Some(nx)) = (self.physical, self.new_xid.filter(|&x| x != 0)) {
            if self.info.node_count != nodes_before {
                // a newer child appeared: every ancestor must be at least as new
                for (node, _) in path.iter_mut() {
                    if node.xid < nx {
                        node.xid = nx;
                        self.write(a.tx(), node)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn store_path<D: BlockDevice>(&mut self, a: &mut dyn NodeAlloc<D>, path: &mut Path) -> Result<()> {
        let mut i = path.len() - 1;
        loop {
            let mut parent_changed = false;
            if i > 0 && !path[i].0.recs.is_empty() {
                let first = path[i].0.recs[0].0.clone();
                let pidx = path[i - 1].1;
                if path[i - 1].0.recs[pidx].0 != first {
                    path[i - 1].0.recs[pidx].0 = first;
                    parent_changed = true;
                }
            }
            if !self.write(a.tx(), &path[i].0)? {
                let mut node = path[i].0.clone();
                let half = split_point(&node);
                let right_recs = node.recs.split_off(half);
                let left_recs = std::mem::take(&mut node.recs);
                if node.root() {
                    let (lnode, lid) = self.new_node(a, &node, left_recs.clone(), node.flags & !BT_ROOT, node.level)?;
                    let (rnode, rid) = self.new_node(a, &node, right_recs.clone(), node.flags & !BT_ROOT, node.level)?;
                    if !(self.write(a.tx(), &lnode)? && self.write(a.tx(), &rnode)?) {
                        return Err(Error::apfs("node still too big after split"));
                    }
                    node.flags &= !BT_LEAF;
                    node.level += 1;
                    node.recs = vec![
                        (left_recs[0].0.clone(), lid.to_le_bytes().to_vec()),
                        (right_recs[0].0.clone(), rid.to_le_bytes().to_vec()),
                    ];
                    if !self.write(a.tx(), &node)? {
                        return Err(Error::apfs("root too big"));
                    }
                    path[i].0 = node;
                    return Ok(());
                }
                let (rnode, rid) = self.new_node(a, &node, right_recs.clone(), node.flags, node.level)?;
                node.recs = left_recs;
                if !(self.write(a.tx(), &node)? && self.write(a.tx(), &rnode)?) {
                    return Err(Error::apfs("node still too big after split"));
                }
                path[i].0 = node;
                let pidx = path[i - 1].1;
                path[i - 1].0.recs.insert(pidx + 1, (right_recs[0].0.clone(), rid.to_le_bytes().to_vec()));
                parent_changed = true;
            }
            if i == 0 || !parent_changed {
                return Ok(());
            }
            i -= 1;
        }
    }

    /// Persist the key/node counters into the root footer.
    pub fn flush<D: BlockDevice>(&mut self, tx: &mut Tx<D>) -> Result<()> {
        if !self.info_dirty {
            return Ok(());
        }
        let mut b = tx.read(self.root)?;
        let n = b.len();
        b[n - FOOTER..].copy_from_slice(&self.info.pack());
        set_cksum(&mut b);
        tx.write(self.root, &b)?;
        self.info_dirty = false;
        Ok(())
    }
}

fn split_point(node: &Node) -> usize {
    let sizes: Vec<usize> = node.recs.iter().map(|(k, v)| k.len() + v.len() + 8).collect();
    let total: usize = sizes.iter().sum();
    let mut acc = 0;
    for (i, s) in sizes.iter().enumerate() {
        acc += s;
        if acc >= total / 2 {
            return (i + 1).min(sizes.len() - 1).max(1);
        }
    }
    (sizes.len() / 2).max(1)
}

#[cfg(test)]
mod tests {
    use super::counted;

    #[test]
    fn a_count_that_cannot_change_is_an_error() {
        assert_eq!((counted(5, 1).unwrap(), counted(1, -1).unwrap()), (6, 0));
        assert!(counted(0, -1).is_err() && counted(u64::MAX, 1).is_err());
    }
}
