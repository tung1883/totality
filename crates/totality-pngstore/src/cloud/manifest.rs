use totality_core::{Error, Result};
use rusqlite::{params, Connection};
use std::path::Path;

pub struct FileRecord {
    pub key: String,
    pub size: i64,
    pub mtime: i64,
    pub sha256: String,
    pub chunk_count: i64,
    pub partial: bool,
}

pub struct ManifestDb {
    conn: Connection,
}

impl ManifestDb {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let conn = Connection::open(path)
            .map_err(|e| Error::apfs(format!("manifest db open: {e}")))?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS files (
                key         TEXT PRIMARY KEY,
                size        INTEGER NOT NULL,
                mtime       INTEGER NOT NULL,
                sha256      TEXT NOT NULL,
                chunk_count INTEGER NOT NULL,
                partial     INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS chunks (
                key         TEXT NOT NULL,
                chunk_index INTEGER NOT NULL,
                photo_id    TEXT NOT NULL,
                PRIMARY KEY (key, chunk_index)
            );
            CREATE INDEX IF NOT EXISTS idx_chunks_key ON chunks (key);
            "#,
        )
        .map_err(|e| Error::apfs(format!("manifest db init: {e}")))?;
        Ok(Self { conn })
    }

    pub fn upsert_file(&self, rec: &FileRecord) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO files (key, size, mtime, sha256, chunk_count, partial)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    rec.key,
                    rec.size,
                    rec.mtime,
                    rec.sha256,
                    rec.chunk_count,
                    rec.partial as i64
                ],
            )
            .map_err(|e| Error::apfs(format!("manifest upsert: {e}")))?;
        Ok(())
    }

    pub fn get_file(&self, key: &str) -> Result<Option<FileRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT key, size, mtime, sha256, chunk_count, partial FROM files WHERE key = ?1",
            )
            .map_err(|e| Error::apfs(format!("manifest get prepare: {e}")))?;

        let mut rows = stmt
            .query(params![key])
            .map_err(|e| Error::apfs(format!("manifest get query: {e}")))?;

        match rows
            .next()
            .map_err(|e| Error::apfs(format!("manifest get row: {e}")))?
        {
            Some(row) => Ok(Some(FileRecord {
                key: row.get(0).map_err(|e| Error::apfs(e.to_string()))?,
                size: row.get(1).map_err(|e| Error::apfs(e.to_string()))?,
                mtime: row.get(2).map_err(|e| Error::apfs(e.to_string()))?,
                sha256: row.get(3).map_err(|e| Error::apfs(e.to_string()))?,
                chunk_count: row.get(4).map_err(|e| Error::apfs(e.to_string()))?,
                partial: row.get::<_, i64>(5).map_err(|e| Error::apfs(e.to_string()))? != 0,
            })),
            None => Ok(None),
        }
    }

    pub fn list_prefix(&self, prefix: &str) -> Result<Vec<FileRecord>> {
        let (exact, pattern) = if prefix.is_empty() {
            (String::new(), String::from("%"))
        } else {
            (prefix.to_string(), format!("{prefix}/%"))
        };

        let mut stmt = self
            .conn
            .prepare(
                "SELECT key, size, mtime, sha256, chunk_count, partial FROM files
                 WHERE (?1 = '' OR key = ?1 OR key LIKE ?2)",
            )
            .map_err(|e| Error::apfs(format!("manifest list prepare: {e}")))?;

        let rows = stmt
            .query_map(params![exact, pattern], |row| {
                Ok(FileRecord {
                    key: row.get(0)?,
                    size: row.get(1)?,
                    mtime: row.get(2)?,
                    sha256: row.get(3)?,
                    chunk_count: row.get(4)?,
                    partial: row.get::<_, i64>(5)? != 0,
                })
            })
            .map_err(|e| Error::apfs(format!("manifest list query: {e}")))?;

        let mut result = Vec::new();
        for row in rows {
            result.push(row.map_err(|e| Error::apfs(format!("manifest list row: {e}")))?);
        }
        Ok(result)
    }

    pub fn delete_file(&self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM chunks WHERE key = ?1", params![key])
            .map_err(|e| Error::apfs(format!("manifest delete chunks: {e}")))?;
        self.conn
            .execute("DELETE FROM files WHERE key = ?1", params![key])
            .map_err(|e| Error::apfs(format!("manifest delete file: {e}")))?;
        Ok(())
    }

    pub fn move_prefix(&self, from: &str, to: &str) -> Result<()> {
        let from_prefix = format!("{from}/");
        let mut stmt = self
            .conn
            .prepare("SELECT key FROM files WHERE key = ?1 OR key LIKE ?2")
            .map_err(|e| Error::apfs(format!("manifest move list: {e}")))?;

        let keys: Vec<String> = stmt
            .query_map(params![from, format!("{from_prefix}%")], |row| row.get(0))
            .map_err(|e| Error::apfs(format!("manifest move query: {e}")))?
            .filter_map(|r| r.ok())
            .collect();

        for old_key in keys {
            let new_key = if old_key == from {
                to.to_string()
            } else {
                format!("{to}/{}", &old_key[from_prefix.len()..])
            };
            self.conn
                .execute(
                    "UPDATE chunks SET key = ?1 WHERE key = ?2",
                    params![new_key, old_key],
                )
                .map_err(|e| Error::apfs(format!("manifest move chunks: {e}")))?;
            self.conn
                .execute(
                    "UPDATE files SET key = ?1 WHERE key = ?2",
                    params![new_key, old_key],
                )
                .map_err(|e| Error::apfs(format!("manifest move file: {e}")))?;
        }
        Ok(())
    }

    pub fn add_chunk(&self, key: &str, chunk_index: i64, photo_id: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO chunks (key, chunk_index, photo_id) VALUES (?1, ?2, ?3)",
                params![key, chunk_index, photo_id],
            )
            .map_err(|e| Error::apfs(format!("manifest add_chunk: {e}")))?;
        Ok(())
    }

    pub fn get_chunks(&self, key: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT photo_id FROM chunks WHERE key = ?1 ORDER BY chunk_index",
            )
            .map_err(|e| Error::apfs(format!("manifest get_chunks prepare: {e}")))?;

        let rows = stmt
            .query_map(params![key], |row| row.get(0))
            .map_err(|e| Error::apfs(format!("manifest get_chunks query: {e}")))?;

        let mut result = Vec::new();
        for row in rows {
            result.push(row.map_err(|e| Error::apfs(format!("manifest get_chunks row: {e}")))?);
        }
        Ok(result)
    }
}
