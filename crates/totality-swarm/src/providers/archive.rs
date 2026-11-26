use super::{ChunkRef, SwarmProvider};
use crate::crypto;
use totality_core::{Error, Result};
use reqwest::blocking::Client;

pub struct ArchiveProvider {
    access_key: String,
    secret_key: String,
    bucket: String,
    encryption_key: [u8; 32],
    client: Client,
}

impl ArchiveProvider {
    pub fn new(
        access_key: &str,
        secret_key: &str,
        bucket: &str,
        encryption_passphrase: &str,
    ) -> Self {
        Self {
            access_key: access_key.to_string(),
            secret_key: secret_key.to_string(),
            bucket: bucket.to_string(),
            encryption_key: crypto::normalize_key(encryption_passphrase),
            client: Client::new(),
        }
    }

    fn auth_header(&self) -> String {
        format!("LOW {}:{}", self.access_key, self.secret_key)
    }

    fn base_url(&self) -> String {
        format!("https://s3.us.archive.org/{}", self.bucket)
    }
}

impl SwarmProvider for ArchiveProvider {
    fn name(&self) -> &'static str { "archive" }

    fn upload_chunk(&self, data: &[u8], chunk_name: &str) -> Result<ChunkRef> {
        let ciphertext = crypto::encrypt(&self.encryption_key, data)?;
        let url = format!("{}/{}", self.base_url(), chunk_name);
        let resp = self
            .client
            .put(&url)
            .header("Authorization", self.auth_header())
            .header("x-archive-auto-make-bucket", "1")
            .header("x-archive-meta-noindex", "true")
            .header("Content-Type", "application/octet-stream")
            .body(ciphertext)
            .send()
            .map_err(|e| Error::apfs(format!("archive upload: {e}")))?;
        if !resp.status().is_success() {
            return Err(Error::apfs(format!(
                "archive upload: HTTP {} for {chunk_name}",
                resp.status()
            )));
        }
        Ok(ChunkRef::Archive {
            item: self.bucket.clone(),
            file: chunk_name.to_string(),
        })
    }

    fn download_chunk(&self, ref_: &ChunkRef) -> Result<Vec<u8>> {
        let (item, file) = match ref_ {
            ChunkRef::Archive { item, file } => (item, file),
            _ => return Err(Error::apfs("archive download: wrong ChunkRef variant")),
        };
        let url = format!("https://s3.us.archive.org/{item}/{file}");
        let resp = self
            .client
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .map_err(|e| Error::apfs(format!("archive download: {e}")))?;
        if !resp.status().is_success() {
            return Err(Error::apfs(format!(
                "archive download: HTTP {} for {file}",
                resp.status()
            )));
        }
        let bytes = resp.bytes()
            .map_err(|e| Error::apfs(format!("archive download read: {e}")))?;
        crypto::decrypt(&self.encryption_key, &bytes)
    }

    fn delete_chunk(&self, ref_: &ChunkRef) -> Result<()> {
        let (item, file) = match ref_ {
            ChunkRef::Archive { item, file } => (item, file),
            _ => return Err(Error::apfs("archive delete: wrong ChunkRef variant")),
        };
        let url = format!("https://s3.us.archive.org/{item}/{file}");
        let resp = self
            .client
            .delete(&url)
            .header("Authorization", self.auth_header())
            .send()
            .map_err(|e| Error::apfs(format!("archive delete: {e}")))?;
        if !resp.status().is_success() {
            return Err(Error::apfs(format!(
                "archive delete: HTTP {} for {file}",
                resp.status()
            )));
        }
        Ok(())
    }
}
