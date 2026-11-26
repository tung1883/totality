use super::PhotoProvider;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use totality_core::{Error, Result};
use reqwest::blocking::Client;
use serde_json::Value;

pub struct ImgurProvider {
    client_id: String,
    access_token: Option<String>,
    client: Client,
}

impl ImgurProvider {
    pub fn new(client_id: &str, access_token: Option<String>) -> Self {
        Self {
            client_id: client_id.to_string(),
            access_token,
            client: Client::new(),
        }
    }

    fn auth_header(&self) -> String {
        if let Some(token) = &self.access_token {
            format!("Bearer {token}")
        } else {
            format!("Client-ID {}", self.client_id)
        }
    }
}

impl PhotoProvider for ImgurProvider {
    fn name(&self) -> &'static str { "imgur" }

    fn upload(&self, png_bytes: &[u8], photo_name: &str) -> Result<String> {
        let image_b64 = STANDARD.encode(png_bytes);

        let form = [
            ("image", image_b64.as_str()),
            ("type", "base64"),
            ("name", photo_name),
        ];

        let resp = self
            .client
            .post("https://api.imgur.com/3/upload")
            .header("Authorization", self.auth_header())
            .form(&form)
            .send()
            .map_err(|e| Error::apfs(format!("imgur upload: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            return Err(Error::apfs(format!("imgur upload: HTTP {status}: {body}")));
        }

        let json: Value = resp
            .json()
            .map_err(|e| Error::apfs(format!("imgur upload json: {e}")))?;

        let id = json["data"]["id"]
            .as_str()
            .ok_or_else(|| Error::apfs("imgur upload: no id in response"))?
            .to_string();

        // For anonymous uploads, store deletehash alongside id so we can delete later.
        // Authenticated uploads don't expire, so deletehash is optional.
        if self.access_token.is_none() {
            if let Some(dh) = json["data"]["deletehash"].as_str() {
                return Ok(format!("{id}:{dh}"));
            }
        }

        Ok(id)
    }

    fn download(&self, id: &str) -> Result<Vec<u8>> {
        // id may be "{id}:{deletehash}" for anonymous uploads
        let bare_id = id.split(':').next().unwrap_or(id);
        let url = format!("https://i.imgur.com/{bare_id}.png");

        let bytes = self
            .client
            .get(&url)
            .send()
            .map_err(|e| Error::apfs(format!("imgur download: {e}")))?
            .bytes()
            .map_err(|e| Error::apfs(format!("imgur download read: {e}")))?;

        Ok(bytes.to_vec())
    }

    fn delete(&self, id: &str) -> Result<()> {
        // For anonymous: id = "{id}:{deletehash}", use the deletehash
        // For authenticated: id = "{id}", use it directly
        let delete_target = if self.access_token.is_none() {
            id.split(':').nth(1).unwrap_or(id)
        } else {
            id.split(':').next().unwrap_or(id)
        };

        let url = format!("https://api.imgur.com/3/image/{delete_target}");

        let resp = self
            .client
            .delete(&url)
            .header("Authorization", self.auth_header())
            .send()
            .map_err(|e| Error::apfs(format!("imgur delete: {e}")))?;

        if !resp.status().is_success() {
            return Err(Error::apfs(format!("imgur delete: HTTP {}", resp.status())));
        }

        Ok(())
    }
}
