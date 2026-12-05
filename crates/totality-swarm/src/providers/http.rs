//! One client for all requests, and the rule for asking again.

use super::pool::{Bot, BotPool};
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::header::HeaderMap;
use reqwest::StatusCode;
use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;
use totality_core::{Error, Result};

const ATTEMPTS: u32 = 5;
/// A service that asks for longer than this is not waited for.
const LONGEST_WAIT: f64 = 120.0;

pub fn client() -> Client {
    static SHARED: OnceLock<Client> = OnceLock::new();
    // without a time limit a connection that stalls would hang a transfer for good
    SHARED
        .get_or_init(|| Client::builder().connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(180)).build().unwrap_or_default())
        .clone()
}

pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    /// the bot that was used
    pub bot: usize,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    /// What the service said was wrong.
    pub fn complaint(&self) -> String {
        let v = self.json();
        let said = v["description"].as_str().or_else(|| v["message"].as_str()).unwrap_or("");
        format!("HTTP {} {said}", self.status.as_u16()).trim_end().to_string()
    }
}

fn header_number(headers: &HeaderMap, name: &str) -> Option<f64> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}

/// Whether the answer means "too many requests". GitHub also says it with 403, which otherwise means that
/// the token may not do this.
fn slow_down(answer: &Answer) -> bool {
    if answer.status == StatusCode::TOO_MANY_REQUESTS {
        return true;
    }
    answer.status == StatusCode::FORBIDDEN
        && (header_number(&answer.headers, "x-ratelimit-remaining") == Some(0.0)
            || answer.headers.contains_key("retry-after")
            || answer.complaint().to_lowercase().contains("rate limit"))
}

/// How long such an answer asks to wait, in seconds.
fn asked_wait(answer: &Answer) -> f64 {
    let v = answer.json();
    if let Some(wait) = v["parameters"]["retry_after"].as_f64().or_else(|| v["retry_after"].as_f64()) {
        return wait;
    }
    if let Some(wait) = header_number(&answer.headers, "retry-after") {
        return wait;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    header_number(&answer.headers, "x-ratelimit-reset").map_or(1.0, |at| (at - now).max(1.0))
}

/// Sends what `make` builds, with the pool's next bot or with `only`. A "too many requests" answer, a server
/// error and a broken connection are tried again; every other answer is returned. Errors never contain the
/// address, which can hold a bot's token.
pub fn send(service: &str, pool: &BotPool, only: Option<usize>, make: impl Fn(&Client, &Bot) -> RequestBuilder) -> Result<Answer> {
    let client = client();
    let mut last = String::new();
    for attempt in 0..ATTEMPTS {
        let bot = match only {
            Some(index) => pool.get(index),
            None => pool.next(),
        };
        let pause = Duration::from_millis(200 << attempt);
        let response = make(&client, bot).send().and_then(|r| {
            let (status, headers) = (r.status(), r.headers().clone());
            Ok((status, headers, r.bytes()?.to_vec()))
        });
        match response {
            Ok((status, headers, body)) => {
                let answer = Answer { status, headers, body, bot: bot.index };
                if slow_down(&answer) {
                    let wait = asked_wait(&answer).max(0.0);
                    if wait > LONGEST_WAIT {
                        return Err(Error::apfs(format!("{service}: asked to wait {wait:.0} s, try again later")));
                    }
                    let wait_for = Duration::from_secs_f64(wait + 0.2);
                    pool.slow_down(bot.index, wait_for);
                    // another bot can carry on at once, the same one has to wait
                    if only.is_some() {
                        std::thread::sleep(wait_for);
                    }
                    last = format!("too many requests, asked to wait {wait:.0} s");
                } else if status.is_server_error() {
                    last = answer.complaint();
                    std::thread::sleep(pause);
                } else {
                    return Ok(answer);
                }
            }
            Err(e) => {
                last = e.without_url().to_string();
                std::thread::sleep(pause);
            }
        }
    }
    Err(Error::apfs(format!("{service}: {last}")))
}
