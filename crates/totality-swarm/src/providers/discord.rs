use super::{ChunkRef, SwarmProvider};
use totality_core::{Error, Result};
use reqwest::blocking::Client;
use serde_json::Value;

pub struct DiscordProvider {
    bot_token: String,
    channel_id: String,
    client: Client,
}

impl DiscordProvider {
    pub fn new(bot_token: &str, channel_id: &str) -> Self {
        Self {
            bot_token: bot_token.to_string(),
            channel_id: channel_id.to_string(),
            client: Client::new(),
        }
    }

    fn auth_header(&self) -> String {
        format!("Bot {}", self.bot_token)
    }
}

impl SwarmProvider for DiscordProvider {
    fn name(&self) -> &'static str { "discord" }

    fn upload_chunk(&self, data: &[u8], chunk_name: &str) -> Result<ChunkRef> {
        let url = format!(
            "https://discord.com/api/v10/channels/{}/messages",
            self.channel_id
        );

        let form = reqwest::blocking::multipart::Form::new().part(
            "files[0]",
            reqwest::blocking::multipart::Part::bytes(data.to_vec())
                .file_name(chunk_name.to_string())
                .mime_str("application/octet-stream")
                .map_err(|e| Error::apfs(format!("discord: mime: {e}")))?,
        );

        let resp = self
            .client
            .post(&url)
            .header("Authorization", self.auth_header())
            .multipart(form)
            .send()
            .map_err(|e| Error::apfs(format!("discord upload: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            return Err(Error::apfs(format!("discord upload: HTTP {status}: {body}")));
        }

        let json: Value = resp
            .json()
            .map_err(|e| Error::apfs(format!("discord upload json: {e}")))?;

        let message_id = json["id"]
            .as_str()
            .ok_or_else(|| Error::apfs("discord upload: no message id"))?
            .to_string();
        let attachment_id = json["attachments"][0]["id"]
            .as_str()
            .ok_or_else(|| Error::apfs("discord upload: no attachment id"))?
            .to_string();

        let attachment_url = format!(
            "https://cdn.discordapp.com/attachments/{}/{}/{}",
            self.channel_id, attachment_id, chunk_name
        );

        Ok(ChunkRef::Discord { attachment_url, message_id, bot_index: 0 })
    }

    fn download_chunk(&self, ref_: &ChunkRef) -> Result<Vec<u8>> {
        let message_id = match ref_ {
            ChunkRef::Discord { message_id, .. } => message_id,
            _ => return Err(Error::apfs("discord download: wrong ChunkRef variant")),
        };

        // Re-fetch message to get a fresh CDN URL (Discord CDN URLs expire)
        let msg_url = format!(
            "https://discord.com/api/v10/channels/{}/messages/{}",
            self.channel_id, message_id
        );
        let msg_resp = self
            .client
            .get(&msg_url)
            .header("Authorization", self.auth_header())
            .send()
            .map_err(|e| Error::apfs(format!("discord fetch message: {e}")))?;

        let json: Value = msg_resp
            .json()
            .map_err(|e| Error::apfs(format!("discord fetch message json: {e}")))?;

        let fresh_url = json["attachments"][0]["url"]
            .as_str()
            .ok_or_else(|| Error::apfs("discord download: no attachment url in message"))?
            .to_string();

        let bytes = self
            .client
            .get(&fresh_url)
            .send()
            .map_err(|e| Error::apfs(format!("discord download: {e}")))?
            .bytes()
            .map_err(|e| Error::apfs(format!("discord download read: {e}")))?;

        Ok(bytes.to_vec())
    }

    fn delete_chunk(&self, ref_: &ChunkRef) -> Result<()> {
        let message_id = match ref_ {
            ChunkRef::Discord { message_id, .. } => message_id,
            _ => return Err(Error::apfs("discord delete: wrong ChunkRef variant")),
        };

        let url = format!(
            "https://discord.com/api/v10/channels/{}/messages/{}",
            self.channel_id, message_id
        );
        let resp = self
            .client
            .delete(&url)
            .header("Authorization", self.auth_header())
            .send()
            .map_err(|e| Error::apfs(format!("discord delete: {e}")))?;

        if !resp.status().is_success() {
            return Err(Error::apfs(format!("discord delete: HTTP {}", resp.status())));
        }

        Ok(())
    }
}
