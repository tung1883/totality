pub mod cloud;
pub mod codec;

pub use cloud::{
    CloudPngStoreRemote, GistProvider, IcloudPhotosProvider, ImgurProvider, ManifestDb,
    PhotoProvider, YoutubeProvider,
};

use codec::{decode_frame, encode_object, MAX_CHUNK_BYTES};
use totality_transfer::common::{clean_rel, join, key, Entry};
use totality_transfer::session::{CancelToken, Phase, Progress, ProgressInfo};
use totality_core::{Error, Result};
use totality_sync::Remote;
use serde::{Deserialize, Serialize};
use md5::Md5;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const PREFIX: &str = "pngstore:";

/// Location entry for the sidebar.
#[derive(Debug, Clone)]
pub struct PngAccount {
    pub name: String,
    pub label: String,
    pub path: String,
}

// ── filename helpers ──────────────────────────────────────────────────────────

/// Encode a logical key to a filesystem-safe prefix (max 200 chars).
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
        // Truncate and append a collision-avoiding suffix from SHA256 of the key.
        let h = format!("{:x}", Sha256::digest(k.as_bytes()));
        out.truncate(160);
        out.push('~');
        out.push_str(&h[..16]);
    }
    out
}

fn decode_key(encoded: &str) -> String {
    let mut out = String::with_capacity(encoded.len());
    let mut chars = encoded.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            let a = chars.next().unwrap_or('?');
            let b = chars.next().unwrap_or('?');
            let hex = format!("{a}{b}");
            if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                out.push(byte as char);
            } else {
                out.push('%');
                out.push(a);
                out.push(b);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn chunk_filename(encoded_key: &str, index: u32) -> String {
    format!("{encoded_key}__{index}.png")
}

fn meta_filename(encoded_key: &str) -> String {
    format!("{encoded_key}__.meta")
}

// ── meta sidecar ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MetaRecord {
    size: u64,
    mtime: i64,
    chunk_count: u32,
    sha256: String,
}

fn read_meta(store_dir: &Path, encoded_key: &str) -> Option<MetaRecord> {
    let path = store_dir.join(meta_filename(encoded_key));
    let data = std::fs::read(&path).ok()?;
    serde_json::from_slice(&data).ok()
}

fn write_meta(store_dir: &Path, encoded_key: &str, meta: &MetaRecord) -> Result<()> {
    let path = store_dir.join(meta_filename(encoded_key));
    let data = serde_json::to_vec(meta).map_err(|e| Error::apfs(e.to_string()))?;
    Ok(std::fs::write(path, data)?)
}

// ── PngStoreRemote ────────────────────────────────────────────────────────────

pub struct PngStoreRemote {
    store_dir: PathBuf,
}

impl PngStoreRemote {
    pub fn new(store_dir: PathBuf) -> Self {
        Self { store_dir }
    }

    /// Read a single file's bytes from the store. Used by `read_bytes` in totality-service.
    pub fn read_file(&self, key: &str, max: u64) -> Result<Vec<u8>> {
        let ek = encode_key(key);
        let meta = read_meta(&self.store_dir, &ek)
            .ok_or_else(|| Error::apfs(format!("pngstore: not found: {key}")))?;
        if meta.size > max {
            return Err(Error::unsupported(format!("pngstore: file too large ({} B)", meta.size)));
        }
        self.pull_key(key, &ek, meta.chunk_count)
    }

    /// Rename a key (renames all chunk PNGs + meta on disk). Used by `rename_item`.
    pub fn rename(&self, from_key: &str, to_key: &str) -> Result<()> {
        let from_ek = encode_key(from_key);
        let to_ek = encode_key(to_key);
        let meta = read_meta(&self.store_dir, &from_ek)
            .ok_or_else(|| Error::apfs(format!("pngstore: not found: {from_key}")))?;
        for i in 0..meta.chunk_count {
            let src = self.store_dir.join(chunk_filename(&from_ek, i));
            let dst = self.store_dir.join(chunk_filename(&to_ek, i));
            if src.exists() {
                std::fs::rename(&src, &dst)?;
            }
        }
        std::fs::rename(
            self.store_dir.join(meta_filename(&from_ek)),
            self.store_dir.join(meta_filename(&to_ek)),
        )?;
        Ok(())
    }

    fn pull_key(&self, key: &str, encoded_key: &str, chunk_count: u32) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for i in 0..chunk_count {
            let path = self.store_dir.join(chunk_filename(encoded_key, i));
            let png = std::fs::read(&path)
                .map_err(|e| Error::apfs(format!("pngstore: missing chunk {i} of {key}: {e}")))?;
            let (_, payload) = decode_frame(&png)?;
            out.extend_from_slice(&payload);
        }
        Ok(out)
    }

    fn delete_key_files(&self, encoded_key: &str) -> Result<()> {
        // Remove all __N.png and __.meta files for this key.
        let dir = std::fs::read_dir(&self.store_dir)?;
        let prefix = format!("{encoded_key}__");
        for entry in dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    /// All keys whose encoded prefix matches the given `rel` prefix.
    fn scan_keys(&self, rel: &str) -> Result<BTreeMap<String, (MetaRecord, String)>> {
        std::fs::create_dir_all(&self.store_dir)?;
        let mut keys = BTreeMap::new();
        let dir = std::fs::read_dir(&self.store_dir)?;
        for entry in dir.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with("__.meta") {
                continue;
            }
            let ek = &name[..name.len() - 7]; // strip "__.meta"
            let logical_key = decode_key(ek);
            if !rel.is_empty() {
                let prefix = format!("{rel}/");
                if logical_key != rel && !logical_key.starts_with(&prefix) {
                    continue;
                }
            }
            let data = std::fs::read(entry.path())?;
            if let Ok(meta) = serde_json::from_slice::<MetaRecord>(&data) {
                keys.insert(logical_key, (meta, ek.to_string()));
            }
        }
        Ok(keys)
    }
}

impl Remote for PngStoreRemote {
    fn tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        let rel = clean_rel(rel)?;
        let all_keys = self.scan_keys(&rel)?;
        let prefix = if rel.is_empty() { String::new() } else { format!("{rel}/") };
        let mut res = BTreeMap::new();

        for (logical_key, (meta, _)) in &all_keys {
            // Strip the rel prefix so entry names are relative to rel.
            let rel_path = if prefix.is_empty() {
                logical_key.as_str()
            } else {
                match logical_key.strip_prefix(&prefix) {
                    Some(r) => r,
                    None => continue,
                }
            };
            // Add a virtual dir entry for every intermediate path segment.
            let parts: Vec<&str> = rel_path.split('/').collect();
            for i in 1..parts.len() {
                let dir_rel = parts[..i].join("/");
                res.entry(key(&dir_rel)).or_insert_with(|| Entry { kind: 'd', size: 0, mtime: 0, name: dir_rel.clone() });
            }
            res.insert(key(rel_path), Entry {
                kind: 'f',
                size: meta.size,
                mtime: meta.mtime,
                name: rel_path.to_string(),
            });
        }
        Ok(res)
    }

    fn mkdir(&mut self, _rel: &str) -> Result<()> {
        Ok(()) // virtual dirs — no-op
    }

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
                .map(|t| t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64))
                .unwrap_or(0);
            let size = data.len() as u64;

            let sha = format!("{:x}", Sha256::digest(&data));
            let etag = format!("{:x}", Md5::digest(&data));

            let chunks: Vec<&[u8]> = data.chunks(MAX_CHUNK_BYTES).collect();
            let chunk_count = chunks.len() as u32;
            let ek = encode_key(&remote_key);

            // Remove existing files for this key.
            self.delete_key_files(&ek)?;
            std::fs::create_dir_all(&self.store_dir)?;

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
                std::fs::write(self.store_dir.join(chunk_filename(&ek, i as u32)), &png)?;
                progress.update(&ProgressInfo {
                    phase: Phase::Copying,
                    bytes_done: (data[..i * MAX_CHUNK_BYTES + chunk.len()]).len() as u64,
                    bytes_total: size,
                    files_done,
                    files_total: total_files,
                    current: remote_name,
                });
            }

            write_meta(&self.store_dir, &ek, &MetaRecord { size, mtime, chunk_count, sha256: sha })?;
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

            let ek = encode_key(&remote_key);
            let meta = read_meta(&self.store_dir, &ek)
                .ok_or_else(|| Error::apfs(format!("pngstore: not found: {remote_key}")))?;

            let data = self.pull_key(&remote_key, &ek, meta.chunk_count)?;
            std::fs::write(&local_path, &data)?;
            progress.update(&ProgressInfo {
                phase: Phase::Copying,
                bytes_done: data.len() as u64,
                bytes_total: meta.size,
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
            let ek = encode_key(&remote_key);
            self.delete_key_files(&ek)?;
        }
        Ok(())
    }

    fn trash(&mut self, names: &[String], base: &str, trash_rel: &str) -> Result<()> {
        let (base, trash) = (clean_rel(base)?, clean_rel(trash_rel)?);
        let trash_dir = self.trash_dir(&trash);
        for name in names {
            move_key_files(&self.store_dir, &trash_dir, &encode_key(&join(&base, name)))?;
        }
        Ok(())
    }
}

impl PngStoreRemote {
    fn trash_dir(&self, trash_rel: &str) -> PathBuf {
        self.store_dir.join(".totality-trash").join(trash_rel)
    }

    /// Bring the item `key` (its full path in the store) back from the trash folder it went to.
    pub fn restore(&self, key: &str, trash_rel: &str) -> Result<()> {
        let (ek, from) = (encode_key(&clean_rel(key)?), self.trash_dir(&clean_rel(trash_rel)?));
        if !key_files(&self.store_dir, &ek)?.is_empty() {
            return Err(Error::apfs("an item with that name is there again; move or rename it first"));
        }
        if move_key_files(&from, &self.store_dir, &ek)? == 0 {
            return Err(Error::apfs("it is no longer in the trash"));
        }
        let _ = std::fs::remove_dir(from); // only when empty
        Ok(())
    }

    /// Delete the item `key` from the trash folder it went to, for good.
    pub fn erase(&self, key: &str, trash_rel: &str) -> Result<()> {
        let (ek, from) = (encode_key(&clean_rel(key)?), self.trash_dir(&clean_rel(trash_rel)?));
        for f in key_files(&from, &ek)? {
            std::fs::remove_file(from.join(f))?;
        }
        let _ = std::fs::remove_dir(from);
        Ok(())
    }
}

/// The files in `dir` that hold the item with this encoded key: its own chunks, and for a folder those of everything in it.
fn key_files(dir: &Path, encoded_key: &str) -> Result<Vec<String>> {
    if encoded_key.is_empty() {
        return Err(Error::apfs("no item named"));
    }
    let (own, below) = (format!("{encoded_key}__"), format!("{encoded_key}%2F"));
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for entry in rd {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.starts_with(&own) || name.starts_with(&below) {
            out.push(name);
        }
    }
    Ok(out)
}

fn move_key_files(from: &Path, to: &Path, encoded_key: &str) -> Result<usize> {
    let files = key_files(from, encoded_key)?;
    std::fs::create_dir_all(to)?;
    for f in &files {
        std::fs::rename(from.join(f), to.join(f))?;
    }
    Ok(files.len())
}

/// One level listing — used by the service's `list_dir` handler.
/// Returns entries whose names are immediate children relative to `rel`.
pub fn listdir(store_dir: &Path, rel: &str) -> Result<Vec<Entry>> {
    let rel = clean_rel(rel)?;
    let store = PngStoreRemote::new(store_dir.to_path_buf());
    let all_keys = store.scan_keys(&rel)?;
    let prefix = if rel.is_empty() { String::new() } else { format!("{rel}/") };

    let mut seen_dirs: BTreeSet<String> = BTreeSet::new();
    let mut entries: Vec<Entry> = Vec::new();

    for (logical_key, (meta, _)) in &all_keys {
        let rest = if prefix.is_empty() {
            logical_key.as_str()
        } else {
            match logical_key.strip_prefix(&prefix) {
                Some(r) => r,
                None => continue,
            }
        };
        match rest.split_once('/') {
            Some((dir, _)) => {
                if seen_dirs.insert(dir.to_string()) {
                    entries.push(Entry { kind: 'd', size: 0, mtime: 0, name: dir.to_string() });
                }
            }
            None => {
                entries.push(Entry { kind: 'f', size: meta.size, mtime: meta.mtime, name: rest.to_string() });
            }
        }
    }
    Ok(entries)
}

// ── Cloud provider factory ────────────────────────────────────────────────────

/// Configuration for a cloud-backed PngStore account.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PngCloudConfig {
    pub name: String,
    pub label: String,
    /// One of: "imgur", "gist", "icloud", "youtube"
    pub provider_kind: String,
    pub db_path: String,

    // Imgur
    pub imgur_client_id: Option<String>,
    pub imgur_access_token: Option<String>,

    // GitHub Gist
    pub gist_token: Option<String>,

    // iCloud Photos
    pub icloud_apple_id: Option<String>,
    pub icloud_password: Option<String>,
    pub icloud_session_path: Option<String>,

    // YouTube
    pub youtube_client_id: Option<String>,
    pub youtube_client_secret: Option<String>,
    pub youtube_refresh_token: Option<String>,
}

/// Build a `CloudPngStoreRemote` (implements `Remote`) from account config.
/// `app_dir` is the base directory for relative `db_path` values.
pub fn build_cloud_remote(
    cfg: &PngCloudConfig,
    app_dir: &std::path::Path,
) -> totality_core::Result<CloudPngStoreRemote> {
    use totality_core::Error;

    let db_path = if std::path::Path::new(&cfg.db_path).is_absolute() {
        std::path::PathBuf::from(&cfg.db_path)
    } else {
        app_dir.join(&cfg.db_path)
    };
    let db = ManifestDb::open(&db_path)?;

    let provider: Box<dyn PhotoProvider> = match cfg.provider_kind.as_str() {
        "imgur" => {
            let client_id = cfg.imgur_client_id.as_deref()
                .ok_or_else(|| Error::apfs("imgur: missing client_id"))?;
            Box::new(ImgurProvider::new(client_id, cfg.imgur_access_token.clone()))
        }
        "gist" => {
            let token = cfg.gist_token.as_deref()
                .ok_or_else(|| Error::apfs("gist: missing token"))?;
            Box::new(GistProvider::new(token))
        }
        "icloud" => {
            let apple_id = cfg.icloud_apple_id.as_deref()
                .ok_or_else(|| Error::apfs("icloud: missing apple_id"))?;
            let password = cfg.icloud_password.as_deref()
                .ok_or_else(|| Error::apfs("icloud: missing password"))?;
            let session_path = cfg.icloud_session_path.as_deref()
                .unwrap_or("icloud_session.json");
            let session_abs = if std::path::Path::new(session_path).is_absolute() {
                session_path.to_string()
            } else {
                app_dir.join(session_path).to_string_lossy().into_owned()
            };
            Box::new(IcloudPhotosProvider::new(apple_id, password, &session_abs))
        }
        "youtube" => {
            let client_id = cfg.youtube_client_id.as_deref()
                .ok_or_else(|| Error::apfs("youtube: missing client_id"))?;
            let client_secret = cfg.youtube_client_secret.as_deref()
                .ok_or_else(|| Error::apfs("youtube: missing client_secret"))?;
            let refresh_token = cfg.youtube_refresh_token.as_deref()
                .ok_or_else(|| Error::apfs("youtube: missing refresh_token"))?;
            Box::new(YoutubeProvider::new(client_id, client_secret, refresh_token))
        }
        other => return Err(Error::apfs(format!("unknown cloud provider kind: {other}"))),
    };

    Ok(CloudPngStoreRemote::new(db, provider))
}

#[cfg(test)]
mod trash_tests {
    use super::*;

    #[test]
    fn files_and_folders_go_to_the_trash_and_come_back() {
        let dir = std::env::temp_dir().join(format!("totality-png-trash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let put = |key: &str| std::fs::write(dir.join(format!("{}__0.png", encode_key(key))), key).unwrap();
        let has = |key: &str| dir.join(format!("{}__0.png", encode_key(key))).exists();
        for k in ["a/file", "a/folder/x", "a/folder/y/z", "a/folder2/keep", "a/file2"] {
            put(k);
        }
        let mut store = PngStoreRemote::new(dir.clone());
        store.trash(&["file".into(), "folder".into()], "a", ".totality-trash/s1").unwrap();
        assert!(!has("a/file") && !has("a/folder/x") && !has("a/folder/y/z"));
        assert!(has("a/folder2/keep") && has("a/file2"), "names that only start the same stay");
        put("a/file");
        assert!(store.restore("a/file", ".totality-trash/s1").is_err(), "never over a newer item");
        std::fs::remove_file(dir.join(format!("{}__0.png", encode_key("a/file")))).unwrap();
        store.restore("a/folder", ".totality-trash/s1").unwrap();
        assert!(has("a/folder/x") && has("a/folder/y/z") && !has("a/file"));
        store.erase("a/file", ".totality-trash/s1").unwrap();
        assert!(store.restore("a/file", ".totality-trash/s1").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
