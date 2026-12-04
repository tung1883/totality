pub mod gist;
pub mod imgur;
pub mod icloud;
pub mod manifest;
pub mod youtube;

pub use gist::GistProvider;
pub use imgur::ImgurProvider;
pub use icloud::IcloudPhotosProvider;
pub use manifest::ManifestDb;
pub use youtube::YoutubeProvider;

use crate::codec::{decode_frame, encode_object, MAX_CHUNK_BYTES};
use totality_transfer::common::{clean_rel, join, key, Entry};
use totality_transfer::session::{CancelToken, Phase, Progress, ProgressInfo};
use totality_core::{Error, Result};
use totality_sync::Remote;
use manifest::FileRecord;
use md5::Md5;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Abstraction over a cloud photo service used as a data carrier.
/// Each "photo" = one PNG chunk of arbitrary file data.
pub trait PhotoProvider: Send + Sync {
    fn name(&self) -> &'static str;
    /// Upload `png_bytes` with the given name. Returns an opaque photo ID.
    fn upload(&self, png_bytes: &[u8], photo_name: &str) -> Result<String>;
    /// Download and return the raw PNG bytes for a photo ID.
    fn download(&self, id: &str) -> Result<Vec<u8>>;
    /// Delete the photo. Best-effort — errors are logged, not propagated.
    fn delete(&self, id: &str) -> Result<()>;
}

/// A `Remote` backed by a cloud `PhotoProvider` with an SQLite manifest DB.
pub struct CloudPngStoreRemote {
    db: ManifestDb,
    provider: Box<dyn PhotoProvider>,
}

impl CloudPngStoreRemote {
    pub fn new(db: ManifestDb, provider: Box<dyn PhotoProvider>) -> Self {
        Self { db, provider }
    }

    fn encode_key(k: &str) -> String {
        let mut out = String::with_capacity(k.len() + 8);
        for ch in k.chars() {
            match ch {
                '%' => out.push_str("%25"),
                '/' => out.push_str("%2F"),
                '\\' => out.push_str("%5C"),
                c => out.push(c),
            }
        }
        if out.len() > 180 {
            let h = format!("{:x}", Sha256::digest(k.as_bytes()));
            out.truncate(160);
            out.push('~');
            out.push_str(&h[..16]);
        }
        out
    }
}

impl Remote for CloudPngStoreRemote {
    fn tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        let rel = clean_rel(rel)?;
        let records = self.db.list_prefix(&rel)?;
        let prefix = if rel.is_empty() { String::new() } else { format!("{rel}/") };
        let mut res = BTreeMap::new();

        for rec in &records {
            let rel_path: &str = if prefix.is_empty() {
                &rec.key
            } else {
                match rec.key.strip_prefix(&prefix) {
                    Some(r) => r,
                    None => {
                        if rec.key == rel { &rec.key } else { continue }
                    }
                }
            };

            let parts: Vec<&str> = rel_path.split('/').collect();
            for i in 1..parts.len() {
                let dir_rel = parts[..i].join("/");
                res.entry(key(&dir_rel))
                    .or_insert_with(|| Entry { kind: 'd', size: 0, mtime: 0, name: dir_rel.clone() });
            }
            res.insert(
                key(rel_path),
                Entry {
                    kind: 'f',
                    size: rec.size as u64,
                    mtime: rec.mtime,
                    name: rel_path.to_string(),
                },
            );
        }
        Ok(res)
    }

    fn mkdir(&mut self, _rel: &str) -> Result<()> { Ok(()) }

    fn push(
        &mut self,
        local_root: &Path,
        names: &[(String, String)],
        dest: &str,
        progress: &dyn Progress,
        cancel: &CancelToken,
    ) -> Result<()> {
        let dest = clean_rel(dest)?;
        let total_files = names.len() as u32;
        let mut files_done = 0u32;

        for (local_name, remote_name) in names {
            cancel.check()?;
            let local_path = local_root.join(local_name);
            let remote_key = join(&dest, remote_name);

            let data = std::fs::read(&local_path)?;
            let mtime = local_path
                .metadata()
                .and_then(|m| m.modified())
                .map(|t| {
                    t.duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs() as i64)
                })
                .unwrap_or(0);
            let size = data.len() as u64;
            let sha = format!("{:x}", Sha256::digest(&data));
            let etag = format!("{:x}", Md5::digest(&data));

            let chunks: Vec<&[u8]> = data.chunks(MAX_CHUNK_BYTES).collect();
            let chunk_count = chunks.len() as u32;
            let ek = Self::encode_key(&remote_key);

            // Mark partial before uploading so crashes leave a detectable state
            self.db.upsert_file(&FileRecord {
                key: remote_key.clone(),
                size: size as i64,
                mtime,
                sha256: sha.clone(),
                chunk_count: chunk_count as i64,
                partial: true,
            })?;

            for (i, chunk) in chunks.iter().enumerate() {
                cancel.check()?;
                let png = encode_object(
                    &remote_key,
                    chunk,
                    i as u32,
                    chunk_count,
                    size,
                    mtime,
                    &sha,
                    "application/octet-stream",
                    &etag,
                )?;
                let photo_name = format!("{ek}__{i}.png");
                let photo_id = self.provider.upload(&png, &photo_name)?;
                self.db.add_chunk(&remote_key, i as i64, &photo_id)?;

                let bytes_done = i * MAX_CHUNK_BYTES + chunk.len();
                progress.update(&ProgressInfo {
                    phase: Phase::Copying,
                    bytes_done: bytes_done as u64,
                    bytes_total: size,
                    files_done,
                    files_total: total_files,
                    current: remote_name,
                });
            }

            self.db.upsert_file(&FileRecord {
                key: remote_key,
                size: size as i64,
                mtime,
                sha256: sha,
                chunk_count: chunk_count as i64,
                partial: false,
            })?;

            files_done += 1;
        }
        Ok(())
    }

    fn pull(
        &mut self,
        names: &[String],
        local_root: &Path,
        src_rel: &str,
        rename: &BTreeMap<String, String>,
        progress: &dyn Progress,
        cancel: &CancelToken,
    ) -> Result<()> {
        let src = clean_rel(src_rel)?;
        std::fs::create_dir_all(local_root)?;
        let total = names.len() as u32;

        for (i, name) in names.iter().enumerate() {
            cancel.check()?;
            let remote_key = join(&src, name);
            let local_name = rename.get(name).unwrap_or(name);
            let local_path = local_root.join(local_name);

            if let Some(p) = local_path.parent() {
                std::fs::create_dir_all(p)?;
            }

            let rec = self
                .db
                .get_file(&remote_key)?
                .ok_or_else(|| Error::apfs(format!("cloud pngstore: not found: {remote_key}")))?;

            let photo_ids = self.db.get_chunks(&remote_key)?;

            let mut file_data = Vec::new();
            for photo_id in &photo_ids {
                cancel.check()?;
                let png = self.provider.download(photo_id)?;
                let (_, payload) = decode_frame(&png)?;
                file_data.extend_from_slice(&payload);
            }

            std::fs::write(&local_path, &file_data)?;
            progress.update(&ProgressInfo {
                phase: Phase::Copying,
                bytes_done: file_data.len() as u64,
                bytes_total: rec.size as u64,
                files_done: i as u32,
                files_total: total,
                current: name,
            });
        }
        Ok(())
    }

    fn delete(&mut self, names: &[String], base: &str) -> Result<()> {
        let base = clean_rel(base)?;
        for name in names {
            let remote_key = join(&base, name);
            let photo_ids = self.db.get_chunks(&remote_key).unwrap_or_default();
            for photo_id in photo_ids {
                let _ = self.provider.delete(&photo_id);
            }
            self.db.delete_file(&remote_key)?;
        }
        Ok(())
    }

    fn trash(&mut self, names: &[String], base: &str, trash_rel: &str) -> Result<()> {
        let (base, trash) = (clean_rel(base)?, clean_rel(trash_rel)?);
        for name in names {
            let old_key = join(&base, name);
            let new_key = join(&trash, name);
            self.db.move_prefix(&old_key, &new_key)?;
        }
        Ok(())
    }
}

pub fn cloud_listdir(db: &ManifestDb, rel: &str) -> Result<Vec<Entry>> {
    let rel = clean_rel(rel)?;
    let records = db.list_prefix(&rel)?;
    let prefix = if rel.is_empty() { String::new() } else { format!("{rel}/") };

    let mut seen_dirs: BTreeSet<String> = BTreeSet::new();
    let mut entries: Vec<Entry> = Vec::new();

    for rec in &records {
        let rest: &str = if prefix.is_empty() {
            &rec.key
        } else {
            match rec.key.strip_prefix(&prefix) {
                Some(r) => r,
                None => continue,
            }
        };

        match rest.split_once('/') {
            Some((dir, _)) => {
                if seen_dirs.insert(dir.to_string()) {
                    entries.push(Entry {
                        kind: 'd',
                        size: 0,
                        mtime: 0,
                        name: dir.to_string(),
                    });
                }
            }
            None => {
                entries.push(Entry {
                    kind: 'f',
                    size: rec.size as u64,
                    mtime: rec.mtime,
                    name: rest.to_string(),
                });
            }
        }
    }
    Ok(entries)
}
