//! Discord: pieces are attachments that a bot of yours posts to a channel of yours. Ported from fileswarm.

use super::http::{self, Answer};
use super::pool::BotPool;
use super::{ChunkRef, SwarmProvider};
use reqwest::blocking::multipart::{Form, Part};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use totality_core::{Error, Result};

/// Attachments in one message, when the server accepts that much.
const TOGETHER: usize = 3;

pub struct DiscordProvider {
    pool: BotPool,
    channel: String,
    base: String,
    /// set when the server refused a message with several pieces as too large
    one_by_one: AtomicBool,
}

fn fail(what: impl std::fmt::Display) -> Error {
    Error::apfs(format!("discord: {what}"))
}

fn holds(message: &Value, name: &str) -> bool {
    message["attachments"].as_array().into_iter().flatten().any(|a| a["filename"].as_str() == Some(name))
}

impl DiscordProvider {
    pub fn new(tokens: Vec<String>, channel: &str) -> Self {
        Self { pool: BotPool::new(tokens), channel: channel.to_string(), base: "https://discord.com/api/v10".to_string(), one_by_one: AtomicBool::new(false) }
    }

    /// Talks to another address than Discord's, for tests.
    pub fn at(mut self, base: &str) -> Self {
        self.base = base.to_string();
        self
    }

    fn url(&self, rest: &str) -> String {
        format!("{}/channels/{}/{rest}", self.base, self.channel)
    }

    fn request(&self, method: Method, rest: &str, only: Option<usize>) -> Result<Answer> {
        http::send("discord", &self.pool, only, |client, bot| client.request(method.clone(), self.url(rest)).header("Authorization", format!("Bot {}", bot.token)))
    }

    fn post(&self, pieces: &[(String, Vec<u8>)]) -> Result<Answer> {
        http::send("discord", &self.pool, None, |client, bot| {
            let mut form = Form::new();
            for (i, (name, data)) in pieces.iter().enumerate() {
                form = form.part(format!("files[{i}]"), Part::bytes(data.clone()).file_name(name.clone()));
            }
            client.post(self.url("messages")).header("Authorization", format!("Bot {}", bot.token)).multipart(form)
        })
    }

    fn send_together(&self, pieces: &[(String, Vec<u8>)]) -> Vec<Result<ChunkRef>> {
        if pieces.len() > 1 && self.one_by_one.load(Ordering::SeqCst) {
            return pieces.iter().flat_map(|p| self.send_together(std::slice::from_ref(p))).collect();
        }
        let all = |why: String| pieces.iter().map(|_| Err(fail(&why))).collect();
        let answer = match self.post(pieces) {
            Ok(a) => a,
            Err(e) => return all(e.to_string()),
        };
        if answer.status == StatusCode::PAYLOAD_TOO_LARGE && pieces.len() > 1 {
            self.one_by_one.store(true, Ordering::SeqCst);
            return self.send_together(pieces);
        }
        if !answer.status.is_success() {
            return all(answer.complaint());
        }
        let message = answer.json();
        let Some(id) = message["id"].as_str() else { return all("the answer named no message".to_string()) };
        pieces
            .iter()
            .map(|(name, _)| {
                if holds(&message, name) {
                    Ok(ChunkRef::Discord { message_id: id.to_string(), name: name.clone(), bot: answer.bot })
                } else {
                    Err(fail("a piece is missing from the message"))
                }
            })
            .collect()
    }

    /// The message, or `None` when Discord says there is none.
    fn message(&self, id: &str, bot: usize) -> Result<Option<Value>> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(fail("not a message number"));
        }
        let answer = self.request(Method::GET, &format!("messages/{id}"), Some(bot))?;
        match answer.status {
            StatusCode::NOT_FOUND => Ok(None),
            s if s.is_success() => Ok(Some(answer.json())),
            _ => Err(fail(answer.complaint())),
        }
    }

    /// Fetches the attachment `name` of `message`. The address in a message is signed and expires, so it is
    /// always taken fresh.
    fn attachment(&self, message: &Value, name: &str) -> Result<Vec<u8>> {
        let url = message["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["filename"].as_str() == Some(name))
            .and_then(|a| a["url"].as_str())
            .ok_or_else(|| fail("the message no longer holds the piece"))?;
        // the address carries its own permission: the bot's token is not sent to it
        let answer = http::send("discord", &self.pool, Some(0), |client, _| client.get(url))?;
        if !answer.status.is_success() {
            return Err(fail(answer.complaint()));
        }
        Ok(answer.body)
    }
}

impl DiscordProvider {
    /// Pins a message so that it can be found again.
    fn pin(&self, ref_: &ChunkRef) -> Result<()> {
        let ChunkRef::Discord { message_id, bot, .. } = ref_ else { return Err(fail("not a Discord piece")) };
        let answer = self.request(Method::PUT, &format!("pins/{message_id}"), Some(*bot))?;
        if answer.status.is_success() {
            Ok(())
        } else {
            Err(fail(format!("could not pin (the bot needs permission to manage messages): {}", answer.complaint())))
        }
    }
}

impl SwarmProvider for DiscordProvider {
    fn name(&self) -> &'static str {
        "discord"
    }

    fn bots(&self) -> usize {
        self.pool.size()
    }

    fn batch(&self) -> usize {
        TOGETHER
    }

    fn upload(&self, pieces: &[(String, Vec<u8>)]) -> Vec<Result<ChunkRef>> {
        pieces.chunks(TOGETHER).flat_map(|group| self.send_together(group)).collect()
    }

    fn download(&self, ref_: &ChunkRef) -> Result<Vec<u8>> {
        let ChunkRef::Discord { message_id, name, bot } = ref_ else { return Err(fail("not a Discord piece")) };
        let message = self.message(message_id, *bot)?.ok_or_else(|| fail("the message was deleted"))?;
        self.attachment(&message, name)
    }

    fn delete(&self, refs: &[&ChunkRef]) -> Result<()> {
        // several pieces share a message: each message is deleted once
        let mut messages = BTreeMap::new();
        for ref_ in refs {
            if let ChunkRef::Discord { message_id, bot, .. } = ref_ {
                messages.insert(message_id.as_str(), *bot);
            }
        }
        for (id, bot) in messages {
            let answer = self.request(Method::DELETE, &format!("messages/{id}"), Some(bot))?;
            if !answer.status.is_success() && answer.status != StatusCode::NOT_FOUND {
                return Err(fail(answer.complaint()));
            }
        }
        Ok(())
    }

    fn exists(&self, ref_: &ChunkRef) -> Result<bool> {
        let ChunkRef::Discord { message_id, name, bot } = ref_ else { return Err(fail("not a Discord piece")) };
        Ok(self.message(message_id, *bot)?.is_some_and(|m| holds(&m, name)))
    }

    fn publish_index(&self, name: &str, data: Vec<u8>) -> Result<ChunkRef> {
        let marker = self.upload(&[(name.to_string(), data)]).pop().unwrap_or_else(|| Err(fail("nothing was stored")))?;
        self.pin(&marker)?;
        Ok(marker)
    }

    fn pinned(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let answer = self.request(Method::GET, "pins", None)?;
        if !answer.status.is_success() {
            return Err(fail(answer.complaint()));
        }
        // message numbers grow with time
        let newest = answer
            .json()
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| holds(m, name))
            .max_by_key(|m| m["id"].as_str().and_then(|s| s.parse::<u64>().ok()))
            .cloned();
        newest.map(|m| self.attachment(&m, name)).transpose()
    }
}
