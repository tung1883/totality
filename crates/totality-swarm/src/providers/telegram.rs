//! Telegram: each piece is a document that a bot of yours posts to a chat of yours. Ported from fileswarm.

use super::http::{self, Answer};
use super::pool::BotPool;
use super::{ChunkRef, SwarmProvider};
use reqwest::blocking::multipart::{Form, Part};
use serde_json::{json, Value};
use totality_core::{Error, Result};

pub struct TelegramProvider {
    pool: BotPool,
    chat: i64,
    base: String,
}

fn fail(what: impl std::fmt::Display) -> Error {
    Error::apfs(format!("telegram: {what}"))
}

impl TelegramProvider {
    pub fn new(tokens: Vec<String>, chat: i64) -> Self {
        Self { pool: BotPool::new(tokens), chat, base: "https://api.telegram.org".to_string() }
    }

    /// Talks to another address than Telegram's, for tests.
    pub fn at(mut self, base: &str) -> Self {
        self.base = base.to_string();
        self
    }

    fn call(&self, method: &str, only: Option<usize>, body: &Value) -> Result<Answer> {
        http::send("telegram", &self.pool, only, |client, bot| client.post(format!("{}/bot{}/{method}", self.base, bot.token)).json(body))
    }

    /// The `result` of an answer that says it went well.
    fn result(answer: &Answer) -> Result<Value> {
        let v = answer.json();
        if v["ok"].as_bool() == Some(true) {
            Ok(v["result"].clone())
        } else {
            Err(fail(answer.complaint()))
        }
    }

    fn send_one(&self, name: &str, data: &[u8]) -> Result<ChunkRef> {
        let answer = http::send("telegram", &self.pool, None, |client, bot| {
            let form = Form::new().text("chat_id", self.chat.to_string()).part("document", Part::bytes(data.to_vec()).file_name(name.to_string()));
            client.post(format!("{}/bot{}/sendDocument", self.base, bot.token)).multipart(form)
        })?;
        let result = Self::result(&answer)?;
        let file_id = result["document"]["file_id"].as_str().ok_or_else(|| fail("the answer named no file"))?.to_string();
        let message_id = result["message_id"].as_i64().ok_or_else(|| fail("the answer named no message"))?;
        Ok(ChunkRef::Telegram { file_id, message_id, bot: answer.bot })
    }

    /// The path of a stored file and the bot that can read it, or what Telegram said instead. A file ID only
    /// works for the bot that uploaded it; when the bots were listed in another order since, the others are
    /// asked too.
    fn locate(&self, file_id: &str, bot: usize) -> Result<std::result::Result<(String, usize), String>> {
        let first = self.pool.get(bot).index;
        let mut order = vec![first];
        order.extend((0..self.pool.size()).filter(|i| *i != first));
        let mut said = String::new();
        for index in order {
            let answer = self.call("getFile", Some(index), &json!({ "file_id": file_id }))?;
            match Self::result(&answer) {
                Ok(result) => {
                    let path = result["file_path"].as_str().ok_or_else(|| fail("the answer had no file path"))?;
                    return Ok(Ok((path.to_string(), index)));
                }
                Err(_) => said = answer.complaint(),
            }
        }
        Ok(Err(said))
    }

    fn fetch(&self, file_id: &str, bot: usize) -> Result<Vec<u8>> {
        let (path, index) = self.locate(file_id, bot)?.map_err(fail)?;
        let answer = http::send("telegram", &self.pool, Some(index), |client, bot| client.get(format!("{}/file/bot{}/{path}", self.base, bot.token)))?;
        // an error comes with a body: it must not be taken for the file
        if !answer.status.is_success() {
            return Err(fail(answer.complaint()));
        }
        Ok(answer.body)
    }
}

impl TelegramProvider {
    /// Pins a message so that it can be found again.
    fn pin(&self, ref_: &ChunkRef) -> Result<()> {
        let ChunkRef::Telegram { message_id, bot, .. } = ref_ else { return Err(fail("not a Telegram piece")) };
        let answer = self.call("pinChatMessage", Some(*bot), &json!({ "chat_id": self.chat, "message_id": message_id, "disable_notification": true }))?;
        Self::result(&answer).map(|_| ()).map_err(|e| fail(format!("could not pin (the bot needs permission to pin messages): {e}")))
    }
}

impl SwarmProvider for TelegramProvider {
    fn name(&self) -> &'static str {
        "telegram"
    }

    fn bots(&self) -> usize {
        self.pool.size()
    }

    fn upload(&self, pieces: &[(String, Vec<u8>)]) -> Vec<Result<ChunkRef>> {
        pieces.iter().map(|(name, data)| self.send_one(name, data)).collect()
    }

    fn download(&self, ref_: &ChunkRef) -> Result<Vec<u8>> {
        match ref_ {
            ChunkRef::Telegram { file_id, bot, .. } => self.fetch(file_id, *bot),
            _ => Err(fail("not a Telegram piece")),
        }
    }

    fn delete(&self, refs: &[&ChunkRef]) -> Result<()> {
        for ref_ in refs {
            let ChunkRef::Telegram { message_id, bot, .. } = ref_ else { continue };
            let answer = self.call("deleteMessage", Some(*bot), &json!({ "chat_id": self.chat, "message_id": message_id }))?;
            if answer.json()["ok"].as_bool() != Some(true) {
                let said = answer.complaint().to_lowercase();
                // gone already, or too old for Telegram to allow it: asking again would not help
                if !said.contains("message to delete not found") && !said.contains("message can't be deleted") {
                    return Err(fail(said));
                }
            }
        }
        Ok(())
    }

    fn exists(&self, ref_: &ChunkRef) -> Result<bool> {
        let ChunkRef::Telegram { file_id, bot, .. } = ref_ else { return Err(fail("not a Telegram piece")) };
        match self.locate(file_id, *bot)? {
            Ok(_) => Ok(true),
            Err(said) if said.to_lowercase().contains("not found") => Ok(false),
            Err(said) => Err(fail(said)),
        }
    }

    fn publish_index(&self, name: &str, data: Vec<u8>) -> Result<ChunkRef> {
        let marker = self.upload(&[(name.to_string(), data)]).pop().unwrap_or_else(|| Err(fail("nothing was stored")))?;
        self.pin(&marker)?;
        Ok(marker)
    }

    fn pinned(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let answer = self.call("getChat", None, &json!({ "chat_id": self.chat }))?;
        let result = Self::result(&answer)?;
        let document = &result["pinned_message"]["document"];
        match (document["file_name"].as_str(), document["file_id"].as_str()) {
            (Some(found), Some(file_id)) if found == name => self.fetch(file_id, answer.bot).map(Some),
            _ => Ok(None),
        }
    }
}
