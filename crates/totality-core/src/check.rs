//! Structural self-check (what apfs_inspect does): checksums, record order, counters.
use crate::btree::BTree;
use crate::checksum::check_cksum;
use crate::device::BlockDevice;
use crate::fs::Fs;
use crate::node::parse_node;
use crate::tx::Tx;
use crate::{rd, Result};

/// Visit every node; returns (nodes, records) and appends problems.
pub fn walk_tree<D: BlockDevice>(
    tx: &mut Tx<D>,
    tree: &BTree,
    name: &str,
    problems: &mut Vec<String>,
) -> Result<(u64, u64)> {
    let (mut nodes, mut recs) = (0u64, 0u64);
    let mut stack = vec![tree.root];
    let mut seen = std::collections::HashSet::new();
    while let Some(bno) = stack.pop() {
        if !seen.insert(bno) {
            problems.push(format!("{name}: node {bno} is reached twice"));
            continue;
        }
        let raw = tx.read(bno)?;
        if !check_cksum(&raw) {
            problems.push(format!("{name}: node {bno} bad checksum"));
        }
        let node = parse_node(bno, &raw, &tree.info)?;
        nodes += 1;
        let keys = node.recs.iter().map(|(k, _)| tree.keyfn(k)).collect::<Result<Vec<_>>>()?;
        if keys.windows(2).any(|w| w[0] > w[1]) {
            problems.push(format!("{name}: node {bno} records out of order"));
        }
        if node.leaf() {
            recs += node.recs.len() as u64;
        } else {
            for (_, v) in &node.recs {
                stack.push(tree.resolve_child(tx, rd::u64(v, 0)?)?);
            }
        }
    }
    if tree.info.key_count != recs {
        problems.push(format!("{name}: key_count {} != {recs} found", tree.info.key_count));
    }
    if tree.info.node_count != nodes {
        problems.push(format!("{name}: node_count {} != {nodes} found", tree.info.node_count));
    }
    Ok((nodes, recs))
}

impl<D: BlockDevice> Fs<D> {
    /// Structure check of everything. Empty result = no problems.
    pub fn check(&mut self) -> Result<Vec<String>> {
        let mut problems = Vec::new();
        for (name, t) in [("fs", &self.vol.fs), ("extentref", &self.vol.ext), ("omap", &self.vol.omap)] {
            walk_tree(&mut self.tx, t, name, &mut problems)?;
        }
        if self.space.free_by_chunks()? != self.space.free_count {
            problems.push("free block counters disagree".into());
        }
        Ok(problems)
    }
}
