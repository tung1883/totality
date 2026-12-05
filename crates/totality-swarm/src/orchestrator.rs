use crate::manifest_db::{FileManifest, ManifestDb};
use crate::providers::ChunkRef;
use crate::providers::SwarmProvider;
use totality_transfer::common::{key, Entry};
use totality_transfer::session::{CancelToken, Phase, Progress, ProgressInfo};
use totality_core::{Error, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

pub const DEFAULT_CHUNK_SIZE: usize = 8 * 1024 * 1024; // 8 MiB

pub struct SwarmOrchestrator {
    pub db: ManifestDb,
    providers: Vec<Arc<dyn SwarmProvider>>,
    chunk_size: usize,
}

impl SwarmOrchestrator {
    pub fn new(db: ManifestDb, providers: Vec<Arc<dyn SwarmProvider>>) -> Self {
        Self { db, providers, chunk_size: DEFAULT_CHUNK_SIZE }
    }

    pub fn upload_file(
        &self,
        local_path: &Path,
        remote_key: &str,
        progress: &dyn Progress,
        cancel: &CancelToken,
    ) -> Result<()> {
        let data = std::fs::read(local_path)?;
        let size = data.len() as u64;
        let sha256 = format!("{:x}", Sha256::digest(&data));

        let chunks: Vec<&[u8]> = data.chunks(self.chunk_size).collect();
        let total_chunks = chunks.len();

        let mut partial_manifest = FileManifest {
            key: remote_key.to_string(),
            bytes: size,
            sha256: sha256.clone(),
            chunks: vec![vec![]; total_chunks],
            partial: true,
            warnings: String::new(),
        };
        self.db.upsert(&partial_manifest)?;

        for (chunk_idx, chunk_data) in chunks.iter().enumerate() {
            cancel.check()?;
            let chunk_name = format!(
                "{}__{chunk_idx}",
                remote_key.replace('/', "_").replace('\\', "_")
            );
            let mut refs = Vec::new();
            let mut warnings = Vec::new();

            for provider in &self.providers {
                match provider.upload_chunk(chunk_data, &chunk_name) {
                    Ok(r) => refs.push(r),
                    Err(e) => warnings.push(format!("{}: {e}", provider.name())),
                }
            }

            if refs.is_empty() {
                return Err(Error::apfs(format!(
                    "swarm: all providers failed for chunk {chunk_idx}: {}",
                    warnings.join("; ")
                )));
            }

            partial_manifest.chunks[chunk_idx] = refs;
            if !warnings.is_empty() {
                partial_manifest.warnings = warnings.join("; ");
            }

            progress.update(&ProgressInfo {
                phase: Phase::Copying,
                bytes_done: (chunk_idx + 1) as u64 * self.chunk_size as u64,
                bytes_total: size,
                files_done: 0,
                files_total: 1,
                current: remote_key,
            });
        }

        partial_manifest.partial = false;
        self.db.upsert(&partial_manifest)?;
        Ok(())
    }

    pub fn download_file(
        &self,
        remote_key: &str,
        dest: &Path,
        progress: &dyn Progress,
        cancel: &CancelToken,
    ) -> Result<()> {
        let manifest = self.db.get(remote_key)?
            .ok_or_else(|| Error::apfs(format!("swarm: not found: {remote_key}")))?;

        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let mut out = Vec::with_capacity(manifest.bytes as usize);

        for (chunk_idx, chunk_refs) in manifest.chunks.iter().enumerate() {
            cancel.check()?;
            let mut last_err = Error::apfs("swarm: no providers for chunk");
            let mut success = false;

            for chunk_ref in chunk_refs {
                let provider_name = match chunk_ref {
                    ChunkRef::Archive { .. } => "archive",
                    ChunkRef::Githost { .. } => "githost",
                    ChunkRef::Discord { .. } => "discord",
                    ChunkRef::Telegram { .. } => "telegram",
                };
                let provider = self.providers.iter().find(|p| p.name() == provider_name);
                if let Some(p) = provider {
                    match p.download_chunk(chunk_ref) {
                        Ok(data) => {
                            out.extend_from_slice(&data);
                            success = true;
                            break;
                        }
                        Err(e) => last_err = e,
                    }
                }
            }

            if !success {
                return Err(last_err);
            }

            progress.update(&ProgressInfo {
                phase: Phase::Copying,
                bytes_done: out.len() as u64,
                bytes_total: manifest.bytes,
                files_done: 0,
                files_total: 1,
                current: remote_key,
            });

            let _ = chunk_idx;
        }

        std::fs::write(dest, &out)?;
        Ok(())
    }

    pub fn delete_file(&self, remote_key: &str) -> Result<()> {
        if let Some(manifest) = self.db.get(remote_key)? {
            for chunk_refs in &manifest.chunks {
                for chunk_ref in chunk_refs {
                    let provider_name = match chunk_ref {
                        ChunkRef::Archive { .. } => "archive",
                        ChunkRef::Githost { .. } => "githost",
                        ChunkRef::Discord { .. } => "discord",
                        ChunkRef::Telegram { .. } => "telegram",
                    };
                    if let Some(p) = self.providers.iter().find(|p| p.name() == provider_name) {
                        let _ = p.delete_chunk(chunk_ref);
                    }
                }
            }
            self.db.delete(remote_key)?;
        }
        Ok(())
    }

    pub fn list_all(&self, prefix: &str) -> Result<BTreeMap<String, Entry>> {
        let manifests = self.db.list_prefix(prefix)?;
        let p = if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}/")
        };
        let mut res = BTreeMap::new();
        let mut seen_dirs: BTreeSet<String> = BTreeSet::new();

        for m in &manifests {
            let rel_path = if p.is_empty() {
                m.key.as_str()
            } else {
                match m.key.strip_prefix(&p) {
                    Some(r) => r,
                    None => continue,
                }
            };
            let parts: Vec<&str> = rel_path.split('/').collect();
            for i in 1..parts.len() {
                let dir_rel = parts[..i].join("/");
                if seen_dirs.insert(dir_rel.clone()) {
                    res.insert(
                        key(&dir_rel),
                        Entry { kind: 'd', size: 0, mtime: 0, name: dir_rel },
                    );
                }
            }
            res.insert(
                key(rel_path),
                Entry { kind: 'f', size: m.bytes, mtime: 0, name: rel_path.to_string() },
            );
        }
        Ok(res)
    }
}
