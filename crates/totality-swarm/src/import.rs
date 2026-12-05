//! Takes over the files fileswarm stored on Telegram and Discord. Nothing is moved or uploaded: Totality
//! learns where the pieces are. fileswarm stored them as they were, so they stay unencrypted.

use crate::manifest_db::{FileManifest, Part};
use crate::orchestrator::SwarmOrchestrator;
use crate::providers::ChunkRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::Path;
use totality_core::{Error, Result};

/// The folder imported files appear in.
pub const FOLDER: &str = "fileswarm";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Imported {
    pub added: usize,
    /// already listed
    pub known: usize,
    /// with a piece that is on neither Telegram nor Discord, or a record that cannot be read
    pub skipped: usize,
}

fn copy_of(copy: &Value) -> Option<ChunkRef> {
    if copy["status"].as_str() != Some("done") {
        return None;
    }
    let r = &copy["ref"];
    let bot = r["bot_index"].as_u64().unwrap_or(0) as usize;
    match copy["provider"].as_str()? {
        "telegram" => Some(ChunkRef::Telegram { file_id: r["file_id"].as_str()?.to_string(), message_id: r["message_id"].as_i64().unwrap_or(0), bot }),
        "discord" => {
            // the attachment's name is the last part of the stored address
            let name = r["attachment_url"].as_str()?.split('?').next()?.rsplit('/').next()?.to_string();
            Some(ChunkRef::Discord { message_id: r["message_id"].as_str()?.to_string(), name, bot })
        }
        _ => None,
    }
}

fn manifest_of(name: &str, bytes: i64, sha256: &str, json: &str) -> Option<FileManifest> {
    let v: Value = serde_json::from_str(json).ok()?;
    let part_size = v["chunk_size"].as_u64()?;
    let bytes = u64::try_from(bytes).ok()?;
    let mut parts = Vec::new();
    for part in v["parts"].as_array()? {
        let size = part["size"].as_u64()?;
        // an empty piece is stored nowhere
        if size == 0 {
            continue;
        }
        let copies: Vec<ChunkRef> = part["copies"].as_array()?.iter().filter_map(copy_of).collect();
        if copies.is_empty() {
            return None;
        }
        parts.push(Part { size, copies });
    }
    if parts.iter().try_fold(0u64, |sum, p| sum.checked_add(p.size))? != bytes {
        return None;
    }
    let clean = name.split(['/', '\\']).filter(|s| !matches!(*s, "" | "." | "..")).collect::<Vec<_>>().join("/");
    if clean.is_empty() {
        return None;
    }
    Some(FileManifest { key: format!("{FOLDER}/{clean}"), bytes, sha256: sha256.to_string(), part_size, parts, partial: false, sealed: false, updated: 0, deleted: false })
}

impl SwarmOrchestrator {
    /// Reads fileswarm's `store.db`, which is not changed.
    pub fn import_fileswarm(&self, store: &Path) -> Result<Imported> {
        let broken = |e: rusqlite::Error| Error::apfs(format!("swarm: this does not look like fileswarm's store.db: {e}"));
        let source = Connection::open_with_flags(store, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(broken)?;
        let has_deleted = source.prepare("SELECT deleted_at FROM files LIMIT 1").is_ok();
        let filter = if has_deleted { " WHERE deleted_at IS NULL" } else { "" };
        let sql = format!("SELECT file_name, bytes, sha256, manifest FROM files{filter}");
        let mut statement = source.prepare(&sql).map_err(broken)?;
        let rows = statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))).map_err(broken)?;
        let mut report = Imported::default();
        for row in rows {
            let (name, bytes, sha256, json) = row.map_err(broken)?;
            let Some(mut manifest) = manifest_of(&name, bytes, &sha256, &json) else {
                report.skipped += 1;
                continue;
            };
            // files of the same name are kept apart
            let wanted = manifest.key.clone();
            let mut n = 1;
            loop {
                match self.db.get(&manifest.key)? {
                    None => {
                        self.db.put(&manifest)?;
                        report.added += 1;
                        break;
                    }
                    Some(old) if old.sha256 == manifest.sha256 => {
                        report.known += 1;
                        break;
                    }
                    Some(_) => {
                        n += 1;
                        manifest.key = format!("{wanted} ({n})");
                    }
                }
            }
        }
        Ok(report)
    }
}
