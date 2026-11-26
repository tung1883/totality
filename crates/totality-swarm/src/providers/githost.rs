use super::{ChunkRef, SwarmProvider};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use totality_core::{Error, Result};
use reqwest::blocking::Client;
use serde_json::Value;

pub struct GithostProvider {
    token: String,
    owner: String,
    repo: String,
    folder: String,
    client: Client,
}

impl GithostProvider {
    pub fn new(token: &str, owner: &str, repo: &str, folder: &str) -> Self {
        Self {
            token: token.to_string(),
            owner: owner.to_string(),
            repo: repo.to_string(),
            folder: folder.to_string(),
            client: Client::new(),
        }
    }

    fn api_url(&self, filename: &str) -> String {
        format!(
            "https://api.github.com/repos/{}/{}/contents/{}/{}",
            self.owner, self.repo, self.folder, filename
        )
    }

    fn auth_header(&self) -> String {
        format!("Bearer {}", self.token)
    }
}

impl SwarmProvider for GithostProvider {
    fn name(&self) -> &'static str { "githost" }

    fn upload_chunk(&self, data: &[u8], chunk_name: &str) -> Result<ChunkRef> {
        let content = STANDARD.encode(data);
        let url = self.api_url(chunk_name);

        let resp = self
            .client
            .put(&url)
            .header("Authorization", self.auth_header())
            .header("User-Agent", "totality-swarm/1.0")
            .header("Accept", "application/vnd.github+json")
            .json(&serde_json::json!({
                "message": "add chunk",
                "content": content
            }))
            .send()
            .map_err(|e| Error::apfs(format!("githost upload: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            return Err(Error::apfs(format!("githost upload: HTTP {status}: {body}")));
        }

        let json: Value = resp
            .json()
            .map_err(|e| Error::apfs(format!("githost upload json: {e}")))?;

        let sha = json["content"]["sha"]
            .as_str()
            .ok_or_else(|| Error::apfs("githost upload: no sha"))?
            .to_string();
        let cdn_url = json["content"]["download_url"]
            .as_str()
            .unwrap_or("")
            .to_string();

        Ok(ChunkRef::Githost {
            path: format!("{}/{}", self.folder, chunk_name),
            commit_sha: sha,
            cdn_url,
        })
    }

    fn download_chunk(&self, ref_: &ChunkRef) -> Result<Vec<u8>> {
        let path = match ref_ {
            ChunkRef::Githost { path, .. } => path,
            _ => return Err(Error::apfs("githost download: wrong ChunkRef variant")),
        };

        let filename = path.rsplit('/').next().unwrap_or(path.as_str());
        let url = self.api_url(filename);

        let resp = self
            .client
            .get(&url)
            .header("Authorization", self.auth_header())
            .header("User-Agent", "totality-swarm/1.0")
            .header("Accept", "application/vnd.github+json")
            .send()
            .map_err(|e| Error::apfs(format!("githost download: {e}")))?;

        let json: Value = resp
            .json()
            .map_err(|e| Error::apfs(format!("githost download json: {e}")))?;

        let content_b64 = json["content"]
            .as_str()
            .ok_or_else(|| Error::apfs("githost download: no content"))?
            .replace('\n', "")
            .replace('\r', "");

        STANDARD
            .decode(&content_b64)
            .map_err(|e| Error::apfs(format!("githost download base64: {e}")))
    }

    fn delete_chunk(&self, ref_: &ChunkRef) -> Result<()> {
        let (path, commit_sha) = match ref_ {
            ChunkRef::Githost { path, commit_sha, .. } => (path, commit_sha),
            _ => return Err(Error::apfs("githost delete: wrong ChunkRef variant")),
        };

        let filename = path.rsplit('/').next().unwrap_or(path.as_str());
        let url = self.api_url(filename);

        let resp = self
            .client
            .delete(&url)
            .header("Authorization", self.auth_header())
            .header("User-Agent", "totality-swarm/1.0")
            .header("Accept", "application/vnd.github+json")
            .json(&serde_json::json!({
                "message": "del",
                "sha": commit_sha
            }))
            .send()
            .map_err(|e| Error::apfs(format!("githost delete: {e}")))?;

        if !resp.status().is_success() {
            return Err(Error::apfs(format!("githost delete: HTTP {}", resp.status())));
        }

        Ok(())
    }
}
