//! Rename and move inside a volume. Nothing is copied: the directory entry moves and the item's inode learns its new
//! parent and name.
use crate::device::BlockDevice;
use crate::fs::{parse_inode, parse_xfields, Fs, FIXED_INODE, XF_NAME};
use crate::fs_write::xfields;
use crate::{rd, Error, Result, R_INODE, R_SIBLING, ROOT_INO};

fn inode_key(ino: u64) -> Vec<u8> {
    (ino | (R_INODE << 60)).to_le_bytes().to_vec()
}

impl<D: BlockDevice> Fs<D> {
    /// Move the item at `from` to the path `to` (its new name included). The folder `to` is in must exist and must not
    /// hold another item of that name. Everything is checked before anything changes; buffered until the commit.
    ///
    /// Refused (`Unsupported`): files with hard links, and moves between folders that count their sizes separately
    /// (macOS "directory statistics").
    pub fn rename_path(&mut self, from: &str, to: &str) -> Result<()> {
        let (old_parent, old_name, ino, is_dir) = self.resolve_any(from)?;
        let Some(old_parent) = old_parent else { return Err(Error::apfs("cannot move the root folder")) };
        let to = to.replace('\\', "/");
        let to = to.trim_matches('/');
        let (dir, name) = to.rsplit_once('/').unwrap_or(("", to));
        if name.is_empty() || name == "." || name == ".." {
            return Err(Error::apfs("that is not a valid name"));
        }
        let new_parent = self.resolve(dir)?;
        if let Some((other, _)) = self.lookup(new_parent, name)? {
            if other != ino {
                return Err(Error::apfs(format!("{name} already exists")));
            }
        }
        let info = self.inode(ino)?.ok_or_else(|| Error::apfs(format!("inode {ino} missing")))?;
        if is_dir {
            // a folder moved below itself would be cut off from the volume
            let mut at = new_parent;
            for _ in 0..4096 {
                if at == ino {
                    return Err(Error::apfs("a folder cannot be moved into itself"));
                }
                if at == ROOT_INO {
                    break;
                }
                at = self.inode(at)?.ok_or_else(|| Error::apfs(format!("inode {at} missing")))?.parent;
            }
        } else {
            if info.nlink != 1 {
                return Err(Error::unsupported("file has hard links"));
            }
            let lo: crate::btree::SKey = (ino, R_SIBLING, 0, Vec::new());
            let hi: crate::btree::SKey = (ino, R_SIBLING + 1, 0, Vec::new());
            if !self.vol.fs.scan(&mut self.tx, Some(&lo), Some(&hi))?.is_empty() {
                return Err(Error::unsupported("file has sibling (hard link) records"));
            }
        }
        let stats = |fs: &mut Self, p: u64| -> Result<Option<u64>> { Ok(fs.inode(p)?.ok_or_else(|| Error::apfs("folder inode missing"))?.stats_oid) };
        if old_parent != new_parent && stats(self, old_parent)? != stats(self, new_parent)? {
            return Err(Error::unsupported("moving between folders with separate size statistics is not supported"));
        }
        // the new records, built before anything changes
        let new_key = self.drec_key(new_parent, name)?;
        let key = inode_key(ino);
        let Some(mut inode) = self.vol.fs.get(&mut self.tx, &key)? else { return Err(Error::apfs(format!("inode {ino} missing"))) };
        if parse_inode(ino, &inode)?.name != name {
            let mut items = parse_xfields(inode.get(FIXED_INODE..).unwrap_or(&[]));
            let Some(field) = items.iter_mut().find(|i| i.0 == XF_NAME) else { return Err(Error::apfs("inode has no name field")) };
            field.2 = name.as_bytes().to_vec();
            field.2.push(0);
            inode.truncate(FIXED_INODE);
            inode.extend_from_slice(&xfields(&items));
        }
        rd::put_u64(&mut inode, 0, new_parent);
        rd::put_u64(&mut inode, 32, self.now); // change time
        let old_key = self.find_drec_key(old_parent, &old_name, ino)?;
        let Some(mut entry) = self.vol.fs.get(&mut self.tx, &old_key)? else { return Err(Error::apfs("directory entry missing")) };
        rd::put_u64(&mut entry, 8, self.now); // date added
        let size = if is_dir { 0 } else { info.size };

        // apply: the old entry goes first, as a change of letter case keeps the same key on some volumes
        self.fs_replace(&key, &inode)?;
        self.fs_delete(&old_key)?;
        self.touch_parent(old_parent, -1, size)?;
        self.fs_insert(&new_key, &entry)?;
        self.touch_parent(new_parent, 1, size)
    }

    /// Set the owner and permission bits of an item (the file type bits stay).
    pub fn set_owner(&mut self, ino: u64, uid: u32, gid: u32, permissions: u16) -> Result<()> {
        let key = inode_key(ino);
        let Some(mut inode) = self.vol.fs.get(&mut self.tx, &key)? else { return Err(Error::apfs(format!("inode {ino} missing"))) };
        let kind = rd::u16(&inode, 80)? & 0o170000;
        rd::put_u32(&mut inode, 72, uid);
        rd::put_u32(&mut inode, 76, gid);
        rd::put_u16(&mut inode, 80, kind | (permissions & 0o7777));
        rd::put_u64(&mut inode, 32, self.now);
        self.fs_replace(&key, &inode)
    }
}
