//! GitHub: pieces are files in a repository of yours. Several go into one commit. Ported from fileswarm.

use super::http::{self, Answer};
use super::pool::BotPool;
use super::{ChunkRef, SwarmProvider};
use base64::Engine;
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use std::sync::Mutex;
use totality_core::{Error, Result};

/// Pieces in one commit.
const TOGETHER: usize = 4;
/// Attempts when somebody else committed in between.
const RACES: u32 = 5;

pub struct GithubProvider {
    pool: BotPool,
    /// `owner/name`
    repo: String,
    folder: String,
    base: String,
    /// one commit at a time: commits to one branch would only race each other
    commits: Mutex<()>,
}

fn fail(what: impl std::fmt::Display) -> Error {
    Error::apfs(format!("github: {what}"))
}

impl GithubProvider {
    pub fn new(tokens: Vec<String>, repo: &str, folder: &str) -> Self {
        Self {
            pool: BotPool::new(tokens),
            repo: repo.to_string(),
            folder: folder.trim_matches('/').to_string(),
            base: "https://api.github.com".to_string(),
            commits: Mutex::new(()),
        }
    }

    /// Talks to another address than GitHub's, for tests.
    pub fn at(mut self, base: &str) -> Self {
        self.base = base.to_string();
        self
    }

    fn call(&self, method: Method, path: &str, raw: bool, body: Option<&Value>) -> Result<Answer> {
        let accept = if raw { "application/vnd.github.raw+json" } else { "application/vnd.github+json" };
        http::send("github", &self.pool, None, |client, bot| {
            let request = client
                .request(method.clone(), format!("{}/repos/{}{path}", self.base, self.repo))
                .header("Authorization", format!("Bearer {}", bot.token))
                .header("Accept", accept)
                .header("X-GitHub-Api-Version", "2022-11-28")
                // GitHub refuses requests without it
                .header("User-Agent", "totality");
            match body {
                Some(b) => request.json(b),
                None => request,
            }
        })
    }

    fn good(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Value> {
        let answer = self.call(method, path, false, body)?;
        if answer.status.is_success() {
            Ok(answer.json())
        } else {
            Err(fail(answer.complaint()))
        }
    }

    fn sha(value: &Value) -> Result<String> {
        value["sha"].as_str().map(String::from).ok_or_else(|| fail("the answer had no sha"))
    }

    /// Commits the tree changes to the default branch and returns the commit. The repository needs at least
    /// one commit already.
    fn commit(&self, entries: &[Value], message: &str) -> Result<String> {
        let _one = self.commits.lock().unwrap_or_else(|e| e.into_inner());
        let repository = self.good(Method::GET, "", None)?;
        let branch = repository["default_branch"].as_str().unwrap_or("main").to_string();
        let mut said = String::new();
        for attempt in 0..RACES {
            let head = self.good(Method::GET, &format!("/git/ref/heads/{branch}"), None)?;
            let parent = Self::sha(&head["object"])?;
            let tree = Self::sha(&self.good(Method::GET, &format!("/git/commits/{parent}"), None)?["tree"])?;
            let next = Self::sha(&self.good(Method::POST, "/git/trees", Some(&json!({ "base_tree": tree, "tree": entries })))?)?;
            let commit = Self::sha(&self.good(Method::POST, "/git/commits", Some(&json!({ "message": message, "tree": next, "parents": [parent] })))?)?;
            let moved = self.call(Method::PATCH, &format!("/git/refs/heads/{branch}"), false, Some(&json!({ "sha": commit })))?;
            if moved.status.is_success() {
                return Ok(commit);
            }
            said = moved.complaint();
            // somebody else moved the branch: build on the new head
            if !matches!(moved.status, StatusCode::UNPROCESSABLE_ENTITY | StatusCode::CONFLICT) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(300 << attempt));
        }
        Err(fail(said))
    }

    fn store(&self, named: &[(String, &[u8])]) -> Result<String> {
        let mut entries = Vec::new();
        for (path, data) in named {
            let content = base64::engine::general_purpose::STANDARD.encode(data);
            let blob = self.good(Method::POST, "/git/blobs", Some(&json!({ "content": content, "encoding": "base64" })))?;
            entries.push(json!({ "path": path, "mode": "100644", "type": "blob", "sha": Self::sha(&blob)? }));
        }
        self.commit(&entries, "store pieces")
    }

    /// The bytes at `path`, or `None` when there is nothing.
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>> {
        let answer = self.call(Method::GET, &format!("/contents/{path}"), true, None)?;
        match answer.status {
            StatusCode::NOT_FOUND => Ok(None),
            s if s.is_success() => Ok(Some(answer.body)),
            _ => Err(fail(answer.complaint())),
        }
    }

    fn there(&self, path: &str) -> Result<bool> {
        let answer = self.call(Method::GET, &format!("/contents/{path}"), false, None)?;
        match answer.status {
            StatusCode::NOT_FOUND => Ok(false),
            s if s.is_success() => Ok(true),
            _ => Err(fail(answer.complaint())),
        }
    }
}

impl SwarmProvider for GithubProvider {
    fn name(&self) -> &'static str {
        "github"
    }

    fn bots(&self) -> usize {
        self.pool.size()
    }

    fn batch(&self) -> usize {
        TOGETHER
    }

    fn public(&self) -> bool {
        true
    }

    fn upload(&self, pieces: &[(String, Vec<u8>)]) -> Vec<Result<ChunkRef>> {
        let named: Vec<(String, &[u8])> = pieces.iter().map(|(name, data)| (format!("{}/{name}", self.folder), data.as_slice())).collect();
        match self.store(&named) {
            Ok(_) => named.into_iter().map(|(path, _)| Ok(ChunkRef::Github { path })).collect(),
            Err(e) => {
                let why = e.to_string();
                named.iter().map(|_| Err(fail(&why))).collect()
            }
        }
    }

    fn download(&self, ref_: &ChunkRef) -> Result<Vec<u8>> {
        let ChunkRef::Github { path } = ref_ else { return Err(fail("not a GitHub piece")) };
        self.read(path)?.ok_or_else(|| fail("the file is no longer in the repository"))
    }

    fn delete(&self, refs: &[&ChunkRef]) -> Result<()> {
        let mut entries = Vec::new();
        for ref_ in refs {
            let ChunkRef::Github { path } = ref_ else { continue };
            // removing a path that is not there makes the whole commit fail
            if self.there(path)? {
                entries.push(json!({ "path": path, "mode": "100644", "type": "blob", "sha": Value::Null }));
            }
        }
        if !entries.is_empty() {
            self.commit(&entries, "remove pieces")?;
        }
        Ok(())
    }

    fn exists(&self, ref_: &ChunkRef) -> Result<bool> {
        let ChunkRef::Github { path } = ref_ else { return Err(fail("not a GitHub piece")) };
        self.there(path)
    }

    fn publish_index(&self, name: &str, data: Vec<u8>) -> Result<ChunkRef> {
        let path = format!("{}/{name}", self.folder);
        self.store(&[(path.clone(), data.as_slice())])?;
        Ok(ChunkRef::Github { path })
    }

    fn pinned(&self, name: &str) -> Result<Option<Vec<u8>>> {
        self.read(&format!("{}/{name}", self.folder))
    }
}
