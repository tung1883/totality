//! The list of files, kept on the services too, so that another PC can find everything.
//!
//! The list is sealed like any file, stored in pieces, and described by a small sealed index that is pinned
//! in the chat or channel under a fixed name. A new PC needs the same bots, chat and passphrase.

use crate::manifest_db::FileManifest;
use crate::orchestrator::{random_name, SwarmOrchestrator};
use crate::providers::{ChunkRef, SwarmProvider};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use totality_core::{Error, Result};

/// The pinned index is found by this name.
pub const INDEX_NAME: &str = "totality-file-list";
const PUBLISHED: &str = "published";

#[derive(Serialize, Deserialize)]
struct Index {
    pieces: Vec<ChunkRef>,
}

fn broken(e: serde_json::Error) -> Error {
    Error::apfs(format!("swarm file list: {e}"))
}

fn store_one(provider: &Arc<dyn SwarmProvider>, name: String, data: Vec<u8>) -> Result<ChunkRef> {
    provider.upload(&[(name, data)]).pop().unwrap_or_else(|| Err(Error::apfs("swarm: nothing was stored")))
}

impl SwarmOrchestrator {
    /// Puts the current list on every service and then removes the previous copy. Fails only when no
    /// service took it.
    pub fn publish_list(&self) -> Result<()> {
        let json = serde_json::to_vec(&self.db.all()?).map_err(broken)?;
        let before: Vec<ChunkRef> = self.db.meta(PUBLISHED)?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let mut now = Vec::new();
        let mut problems = Vec::new();
        let mut taken = 0;
        for provider in &self.providers {
            let own_before = before.iter().filter(|r| r.provider() == provider.name());
            let stored = (|| {
                let mut own = Vec::new();
                for chunk in json.chunks(self.part_size.max(1024) as usize) {
                    own.push(store_one(provider, random_name(), self.vault.seal(chunk)?)?);
                }
                let index = serde_json::to_vec(&Index { pieces: own.clone() }).map_err(broken)?;
                own.push(provider.publish_index(INDEX_NAME, self.vault.seal(&index)?)?);
                Ok::<_, Error>(own)
            })();
            match stored {
                Ok(refs) => {
                    taken += 1;
                    // a service that keeps the index under a fixed name has overwritten the old one already
                    let old: Vec<&ChunkRef> = own_before.filter(|r| !refs.contains(r)).collect();
                    if let Err(e) = self.delete_refs(&old) {
                        problems.push(e.to_string());
                    }
                    now.extend(refs);
                }
                Err(e) => {
                    problems.push(e.to_string());
                    now.extend(own_before.cloned());
                }
            }
        }
        self.db.set_meta(PUBLISHED, &serde_json::to_string(&now).map_err(broken)?)?;
        if taken == 0 {
            return Err(Error::apfs(format!("swarm: the file list could not be saved to the services: {}", problems.join("; "))));
        }
        Ok(())
    }

    /// Reads the lists the services hold and takes over what is newer. Returns how many files changed here.
    pub fn fetch_list(&self) -> Result<usize> {
        let mut changed = 0;
        let mut found = false;
        let mut problems = Vec::new();
        for provider in &self.providers {
            let read = (|| {
                let Some(sealed) = provider.pinned(INDEX_NAME)? else { return Ok(None) };
                let index: Index = serde_json::from_slice(&self.vault.open(&sealed)?).map_err(broken)?;
                let mut json = Vec::new();
                for piece in &index.pieces {
                    json.extend(self.vault.open(&provider.download(piece)?)?);
                }
                serde_json::from_slice::<Vec<FileManifest>>(&json).map(Some).map_err(broken)
            })();
            match read {
                Ok(Some(files)) => {
                    found = true;
                    changed += self.db.merge(&files)?;
                }
                Ok(None) => {}
                Err(e) => problems.push(e.to_string()),
            }
        }
        if !found {
            let why = if problems.is_empty() { "no file list is pinned there yet".to_string() } else { problems.join("; ") };
            return Err(Error::apfs(format!("swarm: could not read a file list: {why}")));
        }
        Ok(changed)
    }
}
