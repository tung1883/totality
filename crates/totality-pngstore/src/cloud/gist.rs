use super::PhotoProvider;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use totality_core::{Error, Result};
use reqwest::blocking::Client;
use serde_json::Value;

pub struct GistProvider {
    token: String,
    client: Client,
}

impl GistProvider {
    pub fn new(token: &str) -> Self {
        Self {
            token: token.to_string(),
            client: Client::new(),
        }
    }

    fn auth_header(&self) -> String {
        format!("Bearer {}", self.token)
    }
}

impl PhotoProvider for GistProvider {
    fn name(&self) -> &'static str { "gist" }

    fn upload(&self, png_bytes: &[u8], _photo_name: &str) -> Result<String> {
        let content = STANDARD.encode(png_bytes);

        let resp = self
            .client
            .post("https://api.github.com/gists")
            .header("Authorization", self.auth_header())
            .header("User-Agent", "totality-pngstore/1.0")
            .header("Accept", "application/vnd.github+json")
            .json(&serde_json::json!({
                "public": false,
                "files": {
                    "data.b64": { "content": content }
                }
            }))
            .send()
            .map_err(|e| Error::apfs(format!("gist upload: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            return Err(Error::apfs(format!("gist upload: HTTP {status}: {body}")));
        }

        let json: Value = resp
            .json()
            .map_err(|e| Error::apfs(format!("gist upload json: {e}")))?;

        let id = json["id"]
            .as_str()
            .ok_or_else(|| Error::apfs("gist upload: no id in response"))?
            .to_string();

        Ok(id)
    }

    fn download(&self, id: &str) -> Result<Vec<u8>> {
        let url = format!("https://api.github.com/gists/{id}");

        let resp = self
            .client
            .get(&url)
            .header("Authorization", self.auth_header())
            .header("User-Agent", "totality-pngstore/1.0")
            .header("Accept", "application/vnd.github+json")
            .send()
            .map_err(|e| Error::apfs(format!("gist download: {e}")))?;

        let json: Value = resp
            .json()
            .map_err(|e| Error::apfs(format!("gist download json: {e}")))?;

        let content = json["files"]["data.b64"]["content"]
            .as_str()
            .ok_or_else(|| Error::apfs("gist download: missing data.b64 file content"))?;

        STANDARD
            .decode(content)
            .map_err(|e| Error::apfs(format!("gist download base64: {e}")))
    }

    fn delete(&self, id: &str) -> Result<()> {
        let url = format!("https://api.github.com/gists/{id}");

        let resp = self
            .client
            .delete(&url)
            .header("Authorization", self.auth_header())
            .header("User-Agent", "totality-pngstore/1.0")
            .header("Accept", "application/vnd.github+json")
            .send()
            .map_err(|e| Error::apfs(format!("gist delete: {e}")))?;

        if !resp.status().is_success() {
            return Err(Error::apfs(format!("gist delete: HTTP {}", resp.status())));
        }

        Ok(())
    }
}
