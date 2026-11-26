use crate::providers::ChunkRef;
use totality_core::{Error, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileManifest {
    pub key: String,
    pub bytes: u64,
    pub sha256: String,
    pub chunks: Vec<Vec<ChunkRef>>,
    pub partial: bool,
    pub warnings: String,
}

pub struct ManifestDb {
    conn: Mutex<Connection>,
}

impl ManifestDb {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)
            .map_err(|e| Error::apfs(format!("swarm db open: {e}")))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS files (
                id            TEXT PRIMARY KEY,
                key           TEXT NOT NULL,
                bytes         INTEGER NOT NULL,
                sha256        TEXT NOT NULL,
                manifest_json TEXT NOT NULL,
                partial       INTEGER NOT NULL DEFAULT 0,
                warnings      TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX IF NOT EXISTS idx_files_key ON files(key);",
        )
        .map_err(|e| Error::apfs(format!("swarm db init: {e}")))?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    pub fn upsert(&self, manifest: &FileManifest) -> Result<()> {
        let json = serde_json::to_string(manifest)
            .map_err(|e| Error::apfs(format!("swarm manifest serialize: {e}")))?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO files (id, key, bytes, sha256, manifest_json, partial, warnings)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
               key=excluded.key, bytes=excluded.bytes, sha256=excluded.sha256,
               manifest_json=excluded.manifest_json, partial=excluded.partial,
               warnings=excluded.warnings",
            params![
                &manifest.key,
                &manifest.key,
                manifest.bytes as i64,
                &manifest.sha256,
                &json,
                manifest.partial as i32,
                &manifest.warnings,
            ],
        )
        .map_err(|e| Error::apfs(format!("swarm db upsert: {e}")))?;
        Ok(())
    }

    pub fn get(&self, key: &str) -> Result<Option<FileManifest>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT manifest_json FROM files WHERE key = ?1 LIMIT 1")
            .map_err(|e| Error::apfs(format!("swarm db prepare: {e}")))?;
        let mut rows = stmt
            .query(params![key])
            .map_err(|e| Error::apfs(format!("swarm db query: {e}")))?;
        if let Some(row) = rows.next().map_err(|e| Error::apfs(e.to_string()))? {
            let json: String = row.get(0).map_err(|e| Error::apfs(e.to_string()))?;
            let m: FileManifest = serde_json::from_str(&json)
                .map_err(|e| Error::apfs(format!("swarm manifest parse: {e}")))?;
            Ok(Some(m))
        } else {
            Ok(None)
        }
    }

    pub fn list_prefix(&self, prefix: &str) -> Result<Vec<FileManifest>> {
        let conn = self.conn.lock().unwrap();
        let pattern = if prefix.is_empty() {
            "%".to_string()
        } else {
            format!("{}/%", prefix.replace('%', "\\%").replace('_', "\\_"))
        };
        let exact = if prefix.is_empty() { None } else { Some(prefix) };

        let sql = if exact.is_some() {
            "SELECT manifest_json FROM files WHERE key = ?1 OR key LIKE ?2 ESCAPE '\\'"
        } else {
            "SELECT manifest_json FROM files WHERE key LIKE ?2 ESCAPE '\\'"
        };

        let mut stmt = conn.prepare(sql)
            .map_err(|e| Error::apfs(format!("swarm db prepare: {e}")))?;

        let rows = if let Some(e) = exact {
            stmt.query(params![e, pattern])
        } else {
            stmt.query(params!["", pattern])
        }
        .map_err(|e| Error::apfs(format!("swarm db query: {e}")))?;

        self.collect_manifests(rows)
    }

    fn collect_manifests<'a>(
        &self,
        mut rows: rusqlite::Rows<'a>,
    ) -> Result<Vec<FileManifest>> {
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(|e| Error::apfs(e.to_string()))? {
            let json: String = row.get(0).map_err(|e| Error::apfs(e.to_string()))?;
            if let Ok(m) = serde_json::from_str::<FileManifest>(&json) {
                out.push(m);
            }
        }
        Ok(out)
    }

    pub fn delete(&self, key: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM files WHERE key = ?1", params![key])
            .map_err(|e| Error::apfs(format!("swarm db delete: {e}")))?;
        Ok(())
    }

    /// Rename all keys under old_prefix to new_prefix (DB only, no network calls).
    pub fn move_prefix(&self, old_prefix: &str, new_prefix: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let old_len = old_prefix.len() as i32;
        let like_pattern = format!(
            "{}/%",
            old_prefix.replace('%', "\\%").replace('_', "\\_")
        );
        // Rename exact match
        conn.execute(
            "UPDATE files SET id = ?1, key = ?1 WHERE key = ?2",
            params![new_prefix, old_prefix],
        )
        .map_err(|e| Error::apfs(format!("swarm db move exact: {e}")))?;
        // Rename all children: new_prefix + substr(old_key, old_len+1)
        conn.execute(
            "UPDATE files SET id = ?1 || substr(key, ?2+1), key = ?1 || substr(key, ?2+1)
             WHERE key LIKE ?3 ESCAPE '\\'",
            params![new_prefix, old_len, like_pattern],
        )
        .map_err(|e| Error::apfs(format!("swarm db move children: {e}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample(key: &str) -> FileManifest {
        use crate::providers::ChunkRef;
        FileManifest {
            key: key.to_string(),
            bytes: 42,
            sha256: "abc".to_string(),
            chunks: vec![vec![ChunkRef::Archive {
                item: "bucket1".to_string(),
                file: "chunk0".to_string(),
            }]],
            partial: false,
            warnings: String::new(),
        }
    }

    #[test]
    fn upsert_and_get() {
        let dir = tempdir().unwrap();
        let db = ManifestDb::open(&dir.path().join("test.db")).unwrap();
        db.upsert(&sample("docs/file.txt")).unwrap();
        let m = db.get("docs/file.txt").unwrap().unwrap();
        assert_eq!(m.key, "docs/file.txt");
        assert_eq!(m.bytes, 42);
    }

    #[test]
    fn list_prefix() {
        let dir = tempdir().unwrap();
        let db = ManifestDb::open(&dir.path().join("test.db")).unwrap();
        db.upsert(&sample("docs/a.txt")).unwrap();
        db.upsert(&sample("docs/b.txt")).unwrap();
        db.upsert(&sample("images/c.png")).unwrap();
        let items = db.list_prefix("docs").unwrap();
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn move_prefix() {
        let dir = tempdir().unwrap();
        let db = ManifestDb::open(&dir.path().join("test.db")).unwrap();
        db.upsert(&sample("old/x.txt")).unwrap();
        db.upsert(&sample("old/sub/y.txt")).unwrap();
        db.move_prefix("old", "new").unwrap();
        assert!(db.get("old/x.txt").unwrap().is_none());
        assert!(db.get("new/x.txt").unwrap().is_some());
        assert!(db.get("new/sub/y.txt").unwrap().is_some());
    }
}
