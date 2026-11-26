use super::{ChunkRef, SwarmProvider};
use totality_core::{Error, Result};
use reqwest::blocking::Client;
use serde_json::Value;

pub struct TelegramProvider {
    bot_token: String,
    chat_id: i64,
    client: Client,
}

impl TelegramProvider {
    pub fn new(bot_token: &str, chat_id: i64) -> Self {
        Self {
            bot_token: bot_token.to_string(),
            chat_id,
            client: Client::new(),
        }
    }

    fn api_url(&self, method: &str) -> String {
        format!("https://api.telegram.org/bot{}/{}", self.bot_token, method)
    }

    fn file_url(&self, file_path: &str) -> String {
        format!("https://api.telegram.org/file/bot{}/{}", self.bot_token, file_path)
    }
}

impl SwarmProvider for TelegramProvider {
    fn name(&self) -> &'static str { "telegram" }

    fn upload_chunk(&self, data: &[u8], chunk_name: &str) -> Result<ChunkRef> {
        let form = reqwest::blocking::multipart::Form::new()
            .text("chat_id", self.chat_id.to_string())
            .part(
                "document",
                reqwest::blocking::multipart::Part::bytes(data.to_vec())
                    .file_name(chunk_name.to_string())
                    .mime_str("application/octet-stream")
                    .map_err(|e| Error::apfs(format!("telegram: mime: {e}")))?,
            );

        let resp = self
            .client
            .post(self.api_url("sendDocument"))
            .multipart(form)
            .send()
            .map_err(|e| Error::apfs(format!("telegram upload: {e}")))?;

        if !resp.status().is_success() {
            return Err(Error::apfs(format!("telegram upload: HTTP {}", resp.status())));
        }

        let json: Value = resp
            .json()
            .map_err(|e| Error::apfs(format!("telegram upload json: {e}")))?;

        let result = &json["result"];
        let message_id = result["message_id"]
            .as_i64()
            .ok_or_else(|| Error::apfs("telegram upload: no message_id"))?;
        let file_id = result["document"]["file_id"]
            .as_str()
            .ok_or_else(|| Error::apfs("telegram upload: no file_id"))?
            .to_string();

        Ok(ChunkRef::Telegram { file_id, message_id, bot_index: 0 })
    }

    fn download_chunk(&self, ref_: &ChunkRef) -> Result<Vec<u8>> {
        let file_id = match ref_ {
            ChunkRef::Telegram { file_id, .. } => file_id,
            _ => return Err(Error::apfs("telegram download: wrong ChunkRef variant")),
        };

        let resp = self
            .client
            .post(self.api_url("getFile"))
            .json(&serde_json::json!({ "file_id": file_id }))
            .send()
            .map_err(|e| Error::apfs(format!("telegram getFile: {e}")))?;

        let json: Value = resp
            .json()
            .map_err(|e| Error::apfs(format!("telegram getFile json: {e}")))?;

        let file_path = json["result"]["file_path"]
            .as_str()
            .ok_or_else(|| Error::apfs("telegram getFile: no file_path"))?
            .to_string();

        let url = self.file_url(&file_path);
        let bytes = self
            .client
            .get(&url)
            .send()
            .map_err(|e| Error::apfs(format!("telegram download: {e}")))?
            .bytes()
            .map_err(|e| Error::apfs(format!("telegram download read: {e}")))?;

        Ok(bytes.to_vec())
    }

    fn delete_chunk(&self, ref_: &ChunkRef) -> Result<()> {
        let message_id = match ref_ {
            ChunkRef::Telegram { message_id, .. } => *message_id,
            _ => return Err(Error::apfs("telegram delete: wrong ChunkRef variant")),
        };

        let resp = self
            .client
            .post(self.api_url("deleteMessage"))
            .json(&serde_json::json!({
                "chat_id": self.chat_id,
                "message_id": message_id
            }))
            .send()
            .map_err(|e| Error::apfs(format!("telegram delete: {e}")))?;

        if !resp.status().is_success() {
            return Err(Error::apfs(format!("telegram delete: HTTP {}", resp.status())));
        }

        Ok(())
    }
}
