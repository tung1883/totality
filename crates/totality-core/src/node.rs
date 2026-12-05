//! B-tree node codec.
use crate::checksum::set_cksum;
use crate::{rd, Error, Result, BT_FIXED, BT_LEAF, BT_ROOT};

pub const FOOTER: usize = 40;
pub const HDR: usize = 56;
/// Deeper than any tree on a real volume; bounds what a damaged one can make us walk.
pub const MAX_LEVEL: u16 = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeInfo {
    pub flags: u32,
    pub node_size: u32,
    pub key_size: u32,
    pub val_size: u32,
    pub longest_key: u32,
    pub longest_val: u32,
    pub key_count: u64,
    pub node_count: u64,
}

impl TreeInfo {
    pub fn parse(block: &[u8]) -> Result<Self> {
        let o = block
            .len()
            .checked_sub(FOOTER)
            .ok_or_else(|| Error::apfs("block too small for a btree footer"))?;
        Ok(TreeInfo {
            flags: rd::u32(block, o)?,
            node_size: rd::u32(block, o + 4)?,
            key_size: rd::u32(block, o + 8)?,
            val_size: rd::u32(block, o + 12)?,
            longest_key: rd::u32(block, o + 16)?,
            longest_val: rd::u32(block, o + 20)?,
            key_count: rd::u64(block, o + 24)?,
            node_count: rd::u64(block, o + 32)?,
        })
    }

    pub fn pack(&self) -> [u8; FOOTER] {
        let mut b = [0u8; FOOTER];
        rd::put_u32(&mut b, 0, self.flags);
        rd::put_u32(&mut b, 4, self.node_size);
        rd::put_u32(&mut b, 8, self.key_size);
        rd::put_u32(&mut b, 12, self.val_size);
        rd::put_u32(&mut b, 16, self.longest_key);
        rd::put_u32(&mut b, 20, self.longest_val);
        rd::put_u64(&mut b, 24, self.key_count);
        rd::put_u64(&mut b, 32, self.node_count);
        b
    }
}

pub type Rec = (Vec<u8>, Vec<u8>);

#[derive(Clone, Debug)]
pub struct Node {
    pub bno: u64,
    pub otype: u32,
    pub subtype: u32,
    pub oid: u64,
    pub xid: u64,
    pub flags: u16,
    pub level: u16,
    pub recs: Vec<Rec>,
}

impl Node {
    pub fn leaf(&self) -> bool {
        self.flags & BT_LEAF != 0
    }
    pub fn root(&self) -> bool {
        self.flags & BT_ROOT != 0
    }
}

pub fn parse_node(bno: u64, b: &[u8], info: &TreeInfo) -> Result<Node> {
    let oid = rd::u64(b, 8)?;
    let xid = rd::u64(b, 16)?;
    let otype = rd::u32(b, 24)?;
    let subtype = rd::u32(b, 28)?;
    let flags = rd::u16(b, 32)?;
    let level = rd::u16(b, 34)?;
    let nkeys = rd::u32(b, 36)? as usize;
    let toc_off = rd::u16(b, 40)? as usize;
    let toc_len = rd::u16(b, 42)? as usize;
    let end = b
        .len()
        .checked_sub(if flags & BT_ROOT != 0 { FOOTER } else { 0 })
        .ok_or_else(|| Error::apfs(format!("node {bno}: block too small")))?;
    let toc = HDR + toc_off;
    let kstart = toc + toc_len;
    let entry = if flags & BT_FIXED != 0 { 4 } else { 8 };
    if nkeys > b.len().saturating_sub(toc) / entry {
        return Err(Error::apfs(format!("node {bno}: {nkeys} records cannot fit in a block")));
    }
    if level > MAX_LEVEL || (level == 0) != (flags & BT_LEAF != 0) {
        return Err(Error::apfs(format!("node {bno}: level {level} does not match its flags")));
    }
    let mut recs = Vec::with_capacity(nkeys);
    for i in 0..nkeys {
        let (ko, kl, vo, vl);
        if flags & BT_FIXED != 0 {
            ko = rd::u16(b, toc + 4 * i)? as usize;
            vo = rd::u16(b, toc + 4 * i + 2)? as usize;
            kl = info.key_size as usize;
            vl = if level != 0 { 8 } else { info.val_size as usize };
        } else {
            ko = rd::u16(b, toc + 8 * i)? as usize;
            kl = rd::u16(b, toc + 8 * i + 2)? as usize;
            vo = rd::u16(b, toc + 8 * i + 4)? as usize;
            vl = rd::u16(b, toc + 8 * i + 6)? as usize;
        }
        if vo == 0xFFFF {
            continue;
        }
        let k = b.get(kstart + ko..kstart + ko + kl);
        let v = end.checked_sub(vo).and_then(|s| b.get(s..s + vl));
        match (k, v) {
            (Some(k), Some(v)) => recs.push((k.to_vec(), v.to_vec())),
            _ => return Err(Error::apfs(format!("node {bno}: record {i} out of bounds"))),
        }
    }
    Ok(Node { bno, otype, subtype, oid, xid, flags, level, recs })
}

/// Lay out `node` into a block; `None` if the records do not fit.
pub fn build_node(node: &Node, info: &TreeInfo, bs: usize, aligned: bool) -> Option<Vec<u8>> {
    let fixed = node.flags & BT_FIXED != 0;
    let end = bs - if node.root() { FOOTER } else { 0 };
    let n = node.recs.len();
    let toc_len;
    if fixed {
        // fixed-size trees preallocate the whole table (apfsck insists on it)
        let vsz = if node.level != 0 { 8 } else { info.val_size as usize };
        let count = (bs - HDR) / (info.key_size as usize + vsz + 4);
        if n > count {
            return None;
        }
        toc_len = count * 4;
    } else {
        toc_len = (n / 8 + 1) * 8 * 8;
    }
    let pad = |x: usize| if aligned && !fixed { (x + 7) & !7 } else { x };
    let ksz: usize = node.recs.iter().map(|(k, _)| pad(k.len())).sum();
    let vsz: usize = node.recs.iter().map(|(_, v)| pad(v.len())).sum();
    if HDR + toc_len + ksz + vsz > end {
        return None;
    }
    let mut b = vec![0u8; bs];
    let kstart = HDR + toc_len;
    let (mut koff, mut voff) = (0usize, 0usize);
    for (i, (k, v)) in node.recs.iter().enumerate() {
        voff += pad(v.len());
        b[kstart + koff..kstart + koff + k.len()].copy_from_slice(k);
        b[end - voff..end - voff + v.len()].copy_from_slice(v);
        if fixed {
            rd::put_u16(&mut b, HDR + 4 * i, koff as u16);
            rd::put_u16(&mut b, HDR + 4 * i + 2, voff as u16);
        } else {
            rd::put_u16(&mut b, HDR + 8 * i, koff as u16);
            rd::put_u16(&mut b, HDR + 8 * i + 2, k.len() as u16);
            rd::put_u16(&mut b, HDR + 8 * i + 4, voff as u16);
            rd::put_u16(&mut b, HDR + 8 * i + 6, v.len() as u16);
        }
        koff += pad(k.len());
    }
    rd::put_u64(&mut b, 8, node.oid);
    rd::put_u64(&mut b, 16, node.xid);
    rd::put_u32(&mut b, 24, node.otype);
    rd::put_u32(&mut b, 28, node.subtype);
    rd::put_u16(&mut b, 32, node.flags);
    rd::put_u16(&mut b, 34, node.level);
    rd::put_u32(&mut b, 36, n as u32);
    rd::put_u16(&mut b, 40, 0);
    rd::put_u16(&mut b, 42, toc_len as u16);
    rd::put_u16(&mut b, 44, koff as u16);
    rd::put_u16(&mut b, 46, (end - kstart - koff - voff) as u16);
    rd::put_u16(&mut b, 48, 0xFFFF);
    rd::put_u16(&mut b, 50, 0);
    rd::put_u16(&mut b, 52, 0xFFFF);
    rd::put_u16(&mut b, 54, 0);
    if node.root() {
        b[bs - FOOTER..].copy_from_slice(&info.pack());
    }
    set_cksum(&mut b);
    Some(b)
}
