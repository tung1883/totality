//! Archive.org: pieces are files in an item of yours, through its S3-like interface. Every item there is
//! public, so only sealed pieces are ever given to it.

use super::http::{self, Answer};
use super::pool::BotPool;
use super::{ChunkRef, SwarmProvider};
use reqwest::{Method, StatusCode};
use totality_core::{Error, Result};

/// Uploads at the same time.
const AT_ONCE: usize = 2;

pub struct ArchiveProvider {
    /// the same key, once for each upload at the same time
    pool: BotPool,
    item: String,
    base: String,
}

fn fail(what: impl std::fmt::Display) -> Error {
    Error::apfs(format!("archive.org: {what}"))
}

impl ArchiveProvider {
    pub fn new(access: &str, secret: &str, item: &str) -> Self {
        Self { pool: BotPool::new(vec![format!("{access}:{secret}"); AT_ONCE]), item: item.to_string(), base: "https://s3.us.archive.org".to_string() }
    }

    /// Talks to another address than Archive.org's, for tests.
    pub fn at(mut self, base: &str) -> Self {
        self.base = base.to_string();
        self
    }

    fn call(&self, method: Method, item: &str, name: &str, data: Option<&[u8]>) -> Result<Answer> {
        http::send("archive.org", &self.pool, None, |client, key| {
            let request = client.request(method.clone(), format!("{}/{item}/{name}", self.base)).header("Authorization", format!("LOW {}", key.token));
            match data {
                Some(d) => request
                    .header("x-archive-auto-make-bucket", "1")
                    .header("x-archive-meta-noindex", "true")
                    .header("Content-Type", "application/octet-stream")
                    .body(d.to_vec()),
                None => request,
            }
        })
    }

    fn put(&self, name: &str, data: &[u8]) -> Result<ChunkRef> {
        let answer = self.call(Method::PUT, &self.item, name, Some(data))?;
        if answer.status.is_success() {
            Ok(ChunkRef::Archive { item: self.item.clone(), name: name.to_string() })
        } else {
            Err(fail(answer.complaint()))
        }
    }

    fn read(&self, item: &str, name: &str) -> Result<Option<Vec<u8>>> {
        let answer = self.call(Method::GET, item, name, None)?;
        match answer.status {
            StatusCode::NOT_FOUND => Ok(None),
            s if s.is_success() => Ok(Some(answer.body)),
            _ => Err(fail(answer.complaint())),
        }
    }
}

impl SwarmProvider for ArchiveProvider {
    fn name(&self) -> &'static str {
        "archive"
    }

    fn bots(&self) -> usize {
        self.pool.size()
    }

    fn public(&self) -> bool {
        true
    }

    fn upload(&self, pieces: &[(String, Vec<u8>)]) -> Vec<Result<ChunkRef>> {
        pieces.iter().map(|(name, data)| self.put(name, data)).collect()
    }

    fn download(&self, ref_: &ChunkRef) -> Result<Vec<u8>> {
        let ChunkRef::Archive { item, name } = ref_ else { return Err(fail("not an Archive.org piece")) };
        self.read(item, name)?.ok_or_else(|| fail("the file is no longer in the item"))
    }

    fn delete(&self, refs: &[&ChunkRef]) -> Result<()> {
        for ref_ in refs {
            let ChunkRef::Archive { item, name } = ref_ else { continue };
            let answer = self.call(Method::DELETE, item, name, None)?;
            if !answer.status.is_success() && answer.status != StatusCode::NOT_FOUND {
                return Err(fail(answer.complaint()));
            }
        }
        Ok(())
    }

    fn exists(&self, ref_: &ChunkRef) -> Result<bool> {
        let ChunkRef::Archive { item, name } = ref_ else { return Err(fail("not an Archive.org piece")) };
        let answer = self.call(Method::HEAD, item, name, None)?;
        match answer.status {
            StatusCode::NOT_FOUND => Ok(false),
            s if s.is_success() => Ok(true),
            _ => Err(fail(answer.complaint())),
        }
    }

    fn publish_index(&self, name: &str, data: Vec<u8>) -> Result<ChunkRef> {
        self.put(name, &data)
    }

    fn pinned(&self, name: &str) -> Result<Option<Vec<u8>>> {
        self.read(&self.item, name)
    }
}
