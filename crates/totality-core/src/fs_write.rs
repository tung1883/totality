//! Filesystem writes: mkdir, create_file, put_tree, commit (port of apfs_fs.py).
use crate::device::BlockDevice;
use crate::fs::*;
use crate::volume::{count_alloc, off, PhysAlloc, VirtAlloc};
use crate::{
    rd, Error, Result, INODE_MAINTAIN_DIR_STATS, INODE_NO_RSRC_FORK, R_DIR_STATS, R_DSTREAM_ID, R_EXTENT,
    R_FILE_EXTENT, R_INODE, ROOT_INO,
};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// items: (type, flags, bytes) -> xf_blob bytes.
pub fn xfields(items: &[(u8, u8, Vec<u8>)]) -> Vec<u8> {
    if items.is_empty() {
        return Vec::new();
    }
    let (mut metas, mut datas) = (Vec::new(), Vec::new());
    for (t, f, data) in items {
        metas.push(*t);
        metas.push(*f);
        metas.extend_from_slice(&(data.len() as u16).to_le_bytes());
        datas.extend_from_slice(data);
        datas.resize(datas.len() + (8 - data.len() % 8) % 8, 0);
    }
    let mut out = Vec::new();
    out.extend_from_slice(&(items.len() as u16).to_le_bytes());
    out.extend_from_slice(&(datas.len() as u16).to_le_bytes());
    out.extend_from_slice(&metas);
    out.extend_from_slice(&datas);
    out
}

#[allow(clippy::too_many_arguments)]
pub fn inode_val(
    parent: u64,
    ino: u64,
    name: &str,
    mode: u16,
    now: u64,
    mtime: u64,
    nlink_or_children: u32,
    size: u64,
    alloced: u64,
    stats_oid: Option<u64>,
    stats_flags: u8,
) -> Vec<u8> {
    let mut nm = name.as_bytes().to_vec();
    nm.push(0);
    let mut items = vec![(XF_NAME, 0x02, nm)];
    if size > 0 {
        let mut d = Vec::new();
        for v in [size, alloced, 0, 0, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        items.push((XF_DSTREAM, 0x20, d));
    }
    let mut flags = INODE_NO_RSRC_FORK;
    if let Some(oid) = stats_oid {
        flags |= INODE_MAINTAIN_DIR_STATS;
        items.push((XF_DIR_STATS_KEY, stats_flags, oid.to_le_bytes().to_vec()));
    }
    let mut v = vec![0u8; FIXED_INODE];
    for (i, x) in [parent, ino, now, mtime, now, mtime, flags].iter().enumerate() {
        rd::put_u64(&mut v, 8 * i, *x);
    }
    rd::put_u32(&mut v, 56, nlink_or_children);
    rd::put_u32(&mut v, 72, 501);
    rd::put_u32(&mut v, 76, 20);
    rd::put_u16(&mut v, 80, mode);
    v.extend_from_slice(&xfields(&items));
    v
}

impl<D: BlockDevice> Fs<D> {
    // Each wrapper builds the right allocator from disjoint fields of `self`.
    pub(crate) fn fs_insert(&mut self, key: &[u8], val: &[u8]) -> Result<()> {
        let v = &mut self.vol;
        let mut a = VirtAlloc {
            tx: &mut self.tx,
            space: &mut self.space,
            vsb: &mut v.vsb,
            cont: &mut self.cont,
            omap: &mut v.omap,
            xid: v.xid,
            bs: v.bs,
        };
        v.fs.insert(&mut a, key, val)
    }

    pub(crate) fn fs_replace(&mut self, key: &[u8], val: &[u8]) -> Result<()> {
        let v = &mut self.vol;
        let mut a = VirtAlloc {
            tx: &mut self.tx,
            space: &mut self.space,
            vsb: &mut v.vsb,
            cont: &mut self.cont,
            omap: &mut v.omap,
            xid: v.xid,
            bs: v.bs,
        };
        v.fs.replace(&mut a, key, val)
    }

    pub(crate) fn fs_delete(&mut self, key: &[u8]) -> Result<()> {
        let v = &mut self.vol;
        let mut a = VirtAlloc {
            tx: &mut self.tx,
            space: &mut self.space,
            vsb: &mut v.vsb,
            cont: &mut self.cont,
            omap: &mut v.omap,
            xid: v.xid,
            bs: v.bs,
        };
        v.fs.delete(&mut a, key)
    }

    fn ext_insert(&mut self, key: &[u8], val: &[u8]) -> Result<()> {
        let v = &mut self.vol;
        let mut a = PhysAlloc { tx: &mut self.tx, space: &mut self.space, vsb: &mut v.vsb };
        v.ext.insert(&mut a, key, val)
    }

    pub(crate) fn ext_delete(&mut self, key: &[u8]) -> Result<()> {
        let v = &mut self.vol;
        let mut a = PhysAlloc { tx: &mut self.tx, space: &mut self.space, vsb: &mut v.vsb };
        v.ext.delete(&mut a, key)
    }

    // -- directory statistics ------------------------------------------------------------------------------
    fn update_stats(&mut self, oid: u64, d_children: i64, d_size: i64) -> Result<()> {
        let key = hdr(oid, R_DIR_STATS);
        let val = self.vol.fs.get(&mut self.tx, &key)?;
        let Some(val) = val.filter(|v| v.len() == 32) else {
            return Err(Error::apfs(format!("directory statistics record {oid} missing")));
        };
        let mut nv = val.clone();
        rd::put_u64(&mut nv, 0, rd::u64(&val, 0)?.wrapping_add(d_children as u64));
        rd::put_u64(&mut nv, 8, rd::u64(&val, 8)?.wrapping_add(d_size as u64));
        self.fs_replace(&key, &nv)
    }

    pub(crate) fn touch_parent(&mut self, parent: u64, delta: i64, size: u64) -> Result<()> {
        let key = hdr(parent, R_INODE);
        let Some(mut val) = self.vol.fs.get(&mut self.tx, &key)? else {
            return Err(Error::apfs(format!("parent inode {parent} missing")));
        };
        let info = parse_inode(parent, &val)?;
        let n = rd::u32(&val, 0x38)?;
        rd::put_u32(&mut val, 0x38, n.wrapping_add(delta as u32));
        rd::put_u64(&mut val, 0x18, self.now);
        rd::put_u64(&mut val, 0x20, self.now);
        self.fs_replace(&key, &val)?;
        if let Some(oid) = info.stats_oid {
            self.update_stats(oid, delta, delta * size as i64)?;
        }
        Ok(())
    }

    // -- creation ---------------------------------------------------------------------------------------
    fn new_ino(&mut self) -> u64 {
        let ino = self.vol.u64(off::NEXT_OBJ);
        self.vol.set_u64(off::NEXT_OBJ, ino + 1);
        ino
    }

    fn add_drec(&mut self, parent: u64, name: &str, ino: u64, is_dir: bool, size: u64) -> Result<()> {
        let key = self.drec_key(parent, name)?;
        let mut val = Vec::with_capacity(18);
        val.extend_from_slice(&ino.to_le_bytes());
        val.extend_from_slice(&self.now.to_le_bytes());
        val.extend_from_slice(&(if is_dir { DT_DIR } else { DT_REG }).to_le_bytes());
        self.fs_insert(&key, &val)?;
        self.touch_parent(parent, 1, size)
    }

    pub fn mkdir(&mut self, parent: u64, name: &str, mtime_ns: Option<u64>) -> Result<u64> {
        if let Some((ino, is_dir)) = self.lookup(parent, name)? {
            if is_dir {
                return Ok(ino);
            }
            return Err(Error::apfs(format!("{name} exists and is not a folder")));
        }
        let pinfo = self.inode(parent)?.ok_or_else(|| Error::apfs("parent inode missing"))?;
        let ino = self.new_ino();
        let val = inode_val(
            parent,
            ino,
            name,
            0o040755,
            self.now,
            mtime_ns.unwrap_or(self.now),
            0,
            0,
            0,
            pinfo.stats_oid,
            pinfo.stats_flags,
        );
        self.fs_insert(&hdr(ino, R_INODE), &val)?;
        self.add_drec(parent, name, ino, true, 0)?;
        self.vol.add(off::DIRS, 1);
        Ok(ino)
    }

    pub fn ensure_dirs(&mut self, path: &str) -> Result<u64> {
        let mut ino = ROOT_INO;
        for part in path.replace('\\', "/").split('/').filter(|p| !p.is_empty()) {
            ino = self.mkdir(ino, part, None)?;
        }
        Ok(ino)
    }

    /// Create a file from a local path. Data goes to free blocks first; metadata stays in the Tx.
    pub fn create_file(&mut self, parent: u64, name: &str, src: &Path, mtime_ns: Option<u64>) -> Result<u64> {
        Ok(self.create_file_hooked(parent, name, src, mtime_ns, &mut |_| Ok(()))?.0)
    }

    /// Like `create_file`; `hook(bytes)` runs after every chunk written (return Err to abort, e.g. on cancel)
    /// and the SHA-256 of the source data as written is returned.
    pub fn create_file_hooked(
        &mut self,
        parent: u64,
        name: &str,
        src: &Path,
        mtime_ns: Option<u64>,
        hook: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<(u64, [u8; 32])> {
        if self.lookup(parent, name)?.is_some() {
            return Err(Error::apfs(format!("{name} already exists")));
        }
        let meta = std::fs::metadata(src)?;
        let size = meta.len();
        let mt = match mtime_ns {
            Some(m) => m,
            None => meta
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64),
        };
        let ino = self.new_ino();
        let bs = self.bs as u64;
        let nblocks = size.div_ceil(bs);
        let mut runs: Vec<(u64, u64)> = Vec::new();
        let mut left = nblocks;
        while left > 0 {
            let (start, cnt) = self.space.alloc_data_run(&mut self.tx, left)?;
            match runs.last_mut() {
                Some(last) if last.0 + last.1 == start => last.1 += cnt,
                _ => runs.push((start, cnt)),
            }
            left -= cnt;
        }
        count_alloc(&mut self.vol.vsb, nblocks);
        let digest = self.write_data(src, size, &runs, hook)?;

        let val = inode_val(parent, ino, name, 0o100644, self.now, mt, 1, size, nblocks * bs, None, 0x22);
        self.fs_insert(&hdr(ino, R_INODE), &val)?;
        let mut logical = 0u64;
        for &(start, cnt) in &runs {
            let mut k = hdr(ino, R_FILE_EXTENT).to_vec();
            k.extend_from_slice(&logical.to_le_bytes());
            let mut v = Vec::with_capacity(24);
            for x in [cnt * bs, start, 0] {
                v.extend_from_slice(&x.to_le_bytes());
            }
            self.fs_insert(&k, &v)?;
            let mut ev = Vec::with_capacity(20);
            ev.extend_from_slice(&((1u64 << 60) | cnt).to_le_bytes());
            ev.extend_from_slice(&ino.to_le_bytes());
            ev.extend_from_slice(&1u32.to_le_bytes());
            self.ext_insert(&hdr(start, R_EXTENT), &ev)?;
            logical += cnt * bs;
        }
        if !runs.is_empty() {
            self.fs_insert(&hdr(ino, R_DSTREAM_ID), &1u32.to_le_bytes())?;
        }
        self.add_drec(parent, name, ino, false, size)?;
        self.vol.add(off::FILES, 1);
        Ok((ino, digest))
    }

    fn write_data(
        &mut self,
        src: &Path,
        size: u64,
        runs: &[(u64, u64)],
        hook: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<[u8; 32]> {
        use sha2::{Digest, Sha256};
        let bs = self.bs;
        let mut f = File::open(src)?;
        let mut hasher = Sha256::new();
        let mut remaining = size;
        // 1 MiB steps: fine-grained progress and cancel checks
        let per = ((1usize << 20) / bs).max(1) as u64;
        for &(start, cnt) in runs {
            let mut pos = 0;
            while pos < cnt {
                let n = (cnt - pos).min(per);
                let mut buf = vec![0u8; n as usize * bs];
                let mut got = 0;
                while got < buf.len() {
                    let r = f.read(&mut buf[got..])?;
                    if r == 0 {
                        break;
                    }
                    got += r;
                }
                let real = (got as u64).min(remaining) as usize;
                hasher.update(&buf[..real]);
                remaining -= real as u64;
                self.tx.write_data(start + pos, &buf)?;
                pos += n;
                hook(real as u64)?;
            }
        }
        Ok(hasher.finalize().into())
    }

    /// Copy a local file or folder into `dest_path` (a folder) on the volume.
    pub fn put_tree(&mut self, local: &Path, dest_path: &str, progress: &mut dyn FnMut(&Path)) -> Result<()> {
        let parent = self.ensure_dirs(dest_path)?;
        let name = local
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| Error::apfs("source has no name"))?;
        if local.is_file() {
            self.create_file(parent, &name, local, None)?;
            return Ok(());
        }
        let top = self.mkdir(parent, &name, Some(mtime_of(local)?))?;
        let mut stack = vec![(local.to_path_buf(), top)];
        while let Some((src, ino)) = stack.pop() {
            let mut entries: Vec<_> = std::fs::read_dir(&src)?.collect::<std::io::Result<_>>()?;
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                let ft = e.file_type()?;
                let n = e.file_name().to_string_lossy().into_owned();
                if ft.is_dir() {
                    let child = self.mkdir(ino, &n, Some(mtime_of(&e.path())?))?;
                    stack.push((e.path(), child));
                } else if ft.is_file() {
                    self.create_file(ino, &n, &e.path(), None)?;
                    progress(&e.path());
                }
            }
        }
        Ok(())
    }

    /// Drop all buffered metadata and re-read the volume from the device.
    /// (Data blocks already written were unreferenced free blocks, so this is a clean abort.)
    pub fn reopen(self) -> Result<Self> {
        let journal = self.tx.journal_path.clone();
        Fs::open(self.tx.dev, journal)
    }

    /// Flush every layer into the Tx and commit it (journal first). No-op when nothing changed.
    pub fn commit(&mut self) -> Result<()> {
        if self.tx.dirty.is_empty() {
            return Ok(());
        }
        self.vol.set_u64(off::LAST_MOD, self.now);
        let v = &mut self.vol;
        v.fs.flush(&mut self.tx)?;
        v.ext.flush(&mut self.tx)?;
        v.omap.flush(&mut self.tx)?;
        crate::checksum::set_cksum(&mut v.vsb);
        self.tx.write(v.vsb_bno, &v.vsb)?;
        self.space.flush(&mut self.tx)?;
        self.cont.flush(&mut self.tx)?;
        self.tx.dev.flush()?;
        self.tx.commit()?;
        self.space.held.clear();
        Ok(())
    }
}

fn mtime_of(p: &Path) -> Result<u64> {
    Ok(std::fs::metadata(p)?
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64))
}

// -- deletion ---------------------------------------------------------------------------------------
impl<D: BlockDevice> Fs<D> {
    fn scan_keys(&mut self, ino: u64, typ: u64) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let lo: crate::btree::SKey = (ino, typ, 0, Vec::new());
        let hi: crate::btree::SKey = (ino, typ + 1, 0, Vec::new());
        self.vol.fs.scan(&mut self.tx, Some(&lo), Some(&hi))
    }

    /// Remove a plain regular file. Refuses (Unsupported) anything with sharing or hard links.
    pub fn delete_file(&mut self, parent: u64, name: &str, ino: u64) -> Result<()> {
        let info = self.inode(ino)?.ok_or_else(|| Error::apfs(format!("inode {ino} missing")))?;
        if info.is_dir {
            return Err(Error::apfs("delete_file on a directory"));
        }
        if info.nlink != 1 {
            return Err(Error::unsupported("file has hard links"));
        }
        // validate everything before changing anything
        if !self.scan_keys(ino, crate::R_SIBLING)?.is_empty() {
            return Err(Error::unsupported("file has sibling (hard link) records"));
        }
        let xattrs = self.scan_keys(ino, crate::R_XATTR)?;
        for (_, v) in &xattrs {
            if rd::u16(v, 0)? & 1 != 0 {
                return Err(Error::unsupported("file has extended attributes stored in separate data streams"));
            }
        }
        let ds = self.vol.fs.get(&mut self.tx, &hdr(ino, R_DSTREAM_ID))?;
        let extents = self.file_extents(ino)?;
        if let Some(d) = &ds {
            if rd::u32(d, 0)? != 1 {
                return Err(Error::unsupported("file data is shared with a clone"));
            }
        }
        let bs = self.bs as u64;
        let mut phys: Vec<(u64, u64)> = Vec::new();
        for e in &extents {
            if e.phys == 0 {
                continue;
            }
            let hit = self.vol.ext.floor(&mut self.tx, &(e.phys, R_EXTENT, 0, Vec::new()))?;
            let mut ok = false;
            if let Some((k, v)) = hit {
                if rd::u64(&k, 0)? & crate::OBJ_ID_MASK == e.phys {
                    let lenkind = rd::u64(&v, 0)?;
                    ok = (lenkind & 0x0FFF_FFFF_FFFF_FFFF).checked_mul(bs) == Some(e.length) && rd::u32(&v, 16)? == 1;
                }
            }
            if !ok {
                return Err(Error::unsupported("file extents are shared or merged with other files"));
            }
            phys.push((e.phys, e.length / bs));
        }
        // apply
        for &(pblk, cnt) in &phys {
            self.ext_delete(&hdr(pblk, R_EXTENT))?;
            self.space.free_run(&mut self.tx, pblk, cnt)?;
        }
        if !phys.is_empty() {
            crate::volume::count_free(&mut self.vol.vsb, phys.iter().map(|p| p.1).sum());
        }
        for e in &extents {
            let mut k = hdr(ino, R_FILE_EXTENT).to_vec();
            k.extend_from_slice(&e.logical.to_le_bytes());
            self.fs_delete(&k)?;
        }
        if ds.is_some() {
            self.fs_delete(&hdr(ino, R_DSTREAM_ID))?;
        }
        for (k, _) in &xattrs {
            self.fs_delete(k)?;
        }
        self.fs_delete(&hdr(ino, R_INODE))?;
        let dk = self.find_drec_key(parent, name, ino)?;
        self.fs_delete(&dk)?;
        self.touch_parent(parent, -1, info.size)?;
        self.vol.add(off::FILES, -1);
        Ok(())
    }

    pub(crate) fn find_drec_key(&mut self, parent: u64, name: &str, ino: u64) -> Result<Vec<u8>> {
        let (lo, hi): (crate::btree::SKey, crate::btree::SKey) = if self.vol.hashed {
            let h = (rd::u32(&self.drec_key(parent, name)?, 8)? & 0xFFFF_FC00) as u64;
            ((parent, crate::R_DREC, h, Vec::new()), (parent, crate::R_DREC, h + 1024, Vec::new()))
        } else {
            ((parent, crate::R_DREC, 0, Vec::new()), (parent, crate::R_DREC + 1, 0, Vec::new()))
        };
        let want = crate::checksum::fold_name(name, self.vol.case_fold);
        for (k, v) in self.vol.fs.scan(&mut self.tx, Some(&lo), Some(&hi))? {
            let got = String::from_utf8_lossy(rd::name_slice(&k, if self.vol.hashed { 12 } else { 10 })).into_owned();
            if rd::u64(&v, 0)? == ino && crate::checksum::fold_name(&got, self.vol.case_fold) == want {
                return Ok(k);
            }
        }
        Err(Error::apfs(format!("directory entry for {name} not found")))
    }

    /// Remove an empty directory.
    pub fn delete_dir(&mut self, parent: u64, name: &str, ino: u64) -> Result<()> {
        if !self.listdir(ino)?.is_empty() {
            return Err(Error::apfs("directory is not empty"));
        }
        let info = self.inode(ino)?.ok_or_else(|| Error::apfs(format!("inode {ino} missing")))?;
        if info.stats_oid == Some(ino) {
            // a stats origin: its record goes with it
            self.fs_delete(&hdr(ino, R_DIR_STATS))?;
        }
        for (k, _) in self.scan_keys(ino, crate::R_XATTR)? {
            self.fs_delete(&k)?;
        }
        self.fs_delete(&hdr(ino, R_INODE))?;
        let dk = self.find_drec_key(parent, name, ino)?;
        self.fs_delete(&dk)?;
        self.touch_parent(parent, -1, 0)?;
        self.vol.add(off::DIRS, -1);
        Ok(())
    }

    /// Delete a file, or a folder with everything in it.
    pub fn delete_path(&mut self, path: &str) -> Result<()> {
        let (parent, name, ino, is_dir) = self.resolve_any(path)?;
        let Some(parent) = parent else {
            return Err(Error::apfs("cannot delete the root folder"));
        };
        if !is_dir {
            return self.delete_file(parent, &name, ino);
        }
        self.remove_tree(parent, &name, ino)
    }

    fn remove_tree(&mut self, parent: u64, name: &str, ino: u64) -> Result<()> {
        for e in self.listdir(ino)? {
            if e.is_dir {
                self.remove_tree(ino, &e.name, e.ino)?;
            } else {
                self.delete_file(ino, &e.name, e.ino)?;
            }
        }
        self.delete_dir(parent, name, ino)
    }
}
