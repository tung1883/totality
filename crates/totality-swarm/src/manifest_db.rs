//! The list of stored files, on this PC. A copy goes to the services, see [`crate::catalog`].

use crate::providers::ChunkRef;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use totality_core::{Error, Result};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Part {
    pub size: u64,
    /// where the piece is kept; at most one copy for each service
    pub copies: Vec<ChunkRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileManifest {
    pub key: String,
    pub bytes: u64,
    pub sha256: String,
    pub part_size: u64,
    pub parts: Vec<Part>,
    /// some piece has no copy anywhere yet
    pub partial: bool,
    /// `false` for files taken over from fileswarm, which stored them as they were
    pub sealed: bool,
    /// when this entry last changed, in milliseconds; the newer of two entries wins
    #[serde(default)]
    pub updated: i64,
    /// a removed file stays as a mark, so that removing it also reaches other PCs
    #[serde(default)]
    pub deleted: bool,
}

pub struct ManifestDb {
    conn: Mutex<Connection>,
}

fn db_error(e: impl std::fmt::Display) -> Error {
    Error::apfs(format!("swarm file list: {e}"))
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl ManifestDb {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(db_error)?;
        conn.busy_timeout(std::time::Duration::from_secs(10)).map_err(db_error)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS entries (key TEXT PRIMARY KEY, json TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )
        .map_err(db_error)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write(conn: &Connection, m: &FileManifest) -> Result<()> {
        let json = serde_json::to_string(m).map_err(db_error)?;
        conn.execute("INSERT INTO entries (key, json) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET json = excluded.json", params![m.key, json])
            .map_err(db_error)?;
        Ok(())
    }

    fn read(conn: &Connection, key: &str) -> Result<Option<FileManifest>> {
        let json: Option<String> = conn.query_row("SELECT json FROM entries WHERE key = ?1", params![key], |r| r.get(0)).optional().map_err(db_error)?;
        json.map(|j| serde_json::from_str(&j).map_err(db_error)).transpose()
    }

    /// Saves an entry as changed now.
    pub fn put(&self, m: &FileManifest) -> Result<()> {
        let conn = self.conn();
        let mut m = m.clone();
        let before = Self::read(&conn, &m.key)?.map_or(0, |old| old.updated);
        m.updated = now_ms().max(before + 1);
        Self::write(&conn, &m)
    }

    /// A stored file; `None` also for a removed one.
    pub fn get(&self, key: &str) -> Result<Option<FileManifest>> {
        Ok(Self::read(&self.conn(), key)?.filter(|m| !m.deleted))
    }

    /// Every entry, the marks of removed files included.
    pub fn all(&self) -> Result<Vec<FileManifest>> {
        let conn = self.conn();
        let mut statement = conn.prepare("SELECT json FROM entries ORDER BY key").map_err(db_error)?;
        let rows = statement.query_map([], |r| r.get::<_, String>(0)).map_err(db_error)?;
        let mut out = Vec::new();
        for json in rows {
            out.push(serde_json::from_str(&json.map_err(db_error)?).map_err(db_error)?);
        }
        Ok(out)
    }

    /// The files at `prefix` and below it.
    pub fn list_prefix(&self, prefix: &str) -> Result<Vec<FileManifest>> {
        let below = format!("{prefix}/");
        Ok(self.all()?.into_iter().filter(|m| !m.deleted && (prefix.is_empty() || m.key == prefix || m.key.starts_with(&below))).collect())
    }

    pub fn remove(&self, key: &str) -> Result<()> {
        if let Some(mut m) = self.get(key)? {
            m.deleted = true;
            m.parts.clear();
            self.put(&m)?;
        }
        Ok(())
    }

    /// Renames a file, or everything below a folder.
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        let moved = self.list_prefix(from)?;
        if moved.is_empty() {
            return Err(Error::apfs(format!("swarm: not found: {from}")));
        }
        for m in &moved {
            let key = format!("{to}{}", &m.key[from.len()..]);
            if self.get(&key)?.is_some() {
                return Err(Error::apfs(format!("swarm: {key} already exists")));
            }
        }
        for m in moved {
            let mut next = m.clone();
            next.key = format!("{to}{}", &m.key[from.len()..]);
            self.put(&next)?;
            self.remove(&m.key)?;
        }
        Ok(())
    }

    /// Takes over entries from another PC: for each file the newer entry wins. Returns how many changed here.
    pub fn merge(&self, theirs: &[FileManifest]) -> Result<usize> {
        let conn = self.conn();
        let mut changed = 0;
        for m in theirs {
            if Self::read(&conn, &m.key)?.is_none_or(|mine| m.updated > mine.updated) {
                Self::write(&conn, m)?;
                changed += 1;
            }
        }
        Ok(changed)
    }

    pub fn meta(&self, name: &str) -> Result<Option<String>> {
        self.conn().query_row("SELECT value FROM meta WHERE name = ?1", params![name], |r| r.get(0)).optional().map_err(db_error)
    }

    pub fn set_meta(&self, name: &str, value: &str) -> Result<()> {
        self.conn()
            .execute("INSERT INTO meta (name, value) VALUES (?1, ?2) ON CONFLICT(name) DO UPDATE SET value = excluded.value", params![name, value])
            .map_err(db_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(key: &str) -> FileManifest {
        FileManifest { key: key.into(), bytes: 1, sha256: "x".into(), part_size: 8, parts: vec![], partial: false, sealed: true, updated: 0, deleted: false }
    }

    fn open() -> (tempfile::TempDir, ManifestDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = ManifestDb::open(&dir.path().join("m.db")).unwrap();
        (dir, db)
    }

    #[test]
    fn folders_list_and_rename() {
        let (_d, db) = open();
        for key in ["a_b/x", "a_b/sub/y", "axb/z", "other"] {
            db.put(&file(key)).unwrap();
        }
        // `_` is not a wildcard
        assert_eq!(db.list_prefix("a_b").unwrap().len(), 2);
        db.rename("a_b", "new").unwrap();
        assert!(db.get("a_b/x").unwrap().is_none() && db.get("new/sub/y").unwrap().is_some());
        assert!(db.rename("missing", "m").is_err() && db.rename("other", "axb/z").is_err());
    }

    #[test]
    fn the_newer_entry_wins_and_removal_travels() {
        let (_a, here) = open();
        let (_b, there) = open();
        here.put(&file("f")).unwrap();
        assert_eq!(there.merge(&here.all().unwrap()).unwrap(), 1);
        there.remove("f").unwrap();
        assert_eq!(here.merge(&there.all().unwrap()).unwrap(), 1);
        assert!(here.get("f").unwrap().is_none());
        assert_eq!(there.merge(&here.all().unwrap()).unwrap(), 0);
    }
}
