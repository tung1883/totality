//! Helpers shared by the sync engine and both backends (port of apfs_common.py).
use crate::{Error, Result};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

pub const IGNORE_NAMES: &[&str] = &[
    ".DS_Store",
    "Thumbs.db",
    ".Spotlight-V100",
    ".fseventsd",
    ".Trashes",
    ".totality-trash",
    ".TemporaryItems",
    ".totality-sync-trash",
    "System Volume Information",
    "$RECYCLE.BIN",
    ".DocumentRevisions-V100",
    ".VolumeIcon.icns",
    ".com.apple.timemachine.donotpresent",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// 'f' or 'd'
    pub kind: char,
    pub size: u64,
    /// seconds
    pub mtime: i64,
    /// real on-disk relative path (the map key is NFC-normalised)
    pub name: String,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.kind == 'd'
    }
}

/// NFC-normalised comparison key.
pub fn key(rel: &str) -> String {
    rel.nfc().collect()
}

pub fn ignored(rel: &str) -> bool {
    rel.split('/').any(|p| IGNORE_NAMES.contains(&p) || p.starts_with("._"))
}

pub fn clean_rel(rel: &str) -> Result<String> {
    let r = rel.replace('\\', "/");
    let r = r.trim_matches('/');
    if !r.is_empty() && r.split('/').any(|p| p == ".." || p.is_empty()) {
        return Err(Error::apfs(format!("bad path: {r:?}")));
    }
    Ok(r.to_string())
}

pub fn join(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_string(),
        (_, true) => a.to_string(),
        _ => format!("{a}/{b}"),
    }
}

pub fn dirname(p: &str) -> &str {
    p.rfind('/').map_or("", |i| &p[..i])
}

pub fn basename(p: &str) -> &str {
    p.rfind('/').map_or(p, |i| &p[i + 1..])
}

fn secs(t: std::io::Result<std::time::SystemTime>) -> i64 {
    match t.map(|t| t.duration_since(std::time::UNIX_EPOCH)) {
        Ok(Ok(d)) => d.as_secs() as i64,
        Ok(Err(e)) => -(e.duration().as_secs() as i64),
        Err(_) => 0,
    }
}

/// Recursively list a local folder: NFC key -> Entry (relative paths use `/`).
pub fn local_tree(root: &Path) -> Result<std::collections::BTreeMap<String, Entry>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        for e in std::fs::read_dir(&dir)? {
            let e = e?;
            let rel = format!("{prefix}{}", e.file_name().to_string_lossy());
            if ignored(&rel) {
                continue;
            }
            let md = e.metadata()?;
            let is_dir = md.is_dir();
            out.insert(
                key(&rel),
                Entry { kind: if is_dir { 'd' } else { 'f' }, size: if is_dir { 0 } else { md.len() }, mtime: secs(md.modified()), name: rel.clone() },
            );
            if is_dir {
                stack.push((e.path(), format!("{rel}/")));
            }
        }
    }
    Ok(out)
}

pub fn sha256_file(path: &Path) -> Result<[u8; 32]> {
    let mut h = Sha256::new();
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; 1 << 22];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

pub fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// `Write` sink that only hashes.
pub struct HashSink(pub Sha256);

impl HashSink {
    pub fn new() -> Self {
        HashSink(Sha256::new())
    }
    pub fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

impl Default for HashSink {
    fn default() -> Self {
        Self::new()
    }
}

impl std::io::Write for HashSink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.update(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_and_ignore() {
        assert_eq!(clean_rel("\\a\\b/").unwrap(), "a/b");
        assert!(clean_rel("a/../b").is_err());
        assert!(ignored("x/.DS_Store"));
        assert!(ignored("._foo"));
        assert!(!ignored("normal/file"));
        assert_eq!(key("e\u{301}"), "\u{e9}");
    }
}
