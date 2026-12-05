//! Files kept in pieces on Telegram, Discord, GitHub and Archive.org, encrypted, through accounts of your own.

pub mod catalog;
pub mod crypto;
pub mod import;
pub mod manifest_db;
pub mod orchestrator;
pub mod providers;

pub use import::Imported;
pub use manifest_db::ManifestDb;
pub use orchestrator::{Repair, SwarmOrchestrator};
pub use providers::{ArchiveProvider, DiscordProvider, GithubProvider, SwarmProvider, TelegramProvider};

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use totality_core::{Error, Result};
use totality_sync::Remote;
use totality_transfer::common::{clean_rel, join, Entry};
use totality_transfer::session::{CancelToken, Progress};

pub const PREFIX: &str = "swarm:";

pub struct SwarmRemote {
    pub orchestrator: SwarmOrchestrator,
}

impl SwarmRemote {
    pub fn new(orchestrator: SwarmOrchestrator) -> Self {
        Self { orchestrator }
    }

    /// After a change the list is saved to the services too. Its failure is reported; the change stays.
    fn then_publish(&self, result: Result<()>) -> Result<()> {
        let published = self.orchestrator.publish_list();
        result.and(published)
    }

    pub fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.orchestrator.db.rename(&clean_rel(from)?, &clean_rel(to)?)?;
        self.orchestrator.publish_list()
    }
}

impl Remote for SwarmRemote {
    fn tree(&mut self, rel: &str) -> Result<BTreeMap<String, Entry>> {
        let rel = clean_rel(rel)?;
        self.orchestrator.list_all(&rel)
    }

    fn mkdir(&mut self, _rel: &str) -> Result<()> {
        Ok(())
    }

    fn push(&mut self, local_root: &Path, names: &[(String, String)], dest: &str, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        let dest = clean_rel(dest)?;
        let result = names.iter().try_for_each(|(local, remote)| {
            cancel.check()?;
            self.orchestrator.upload_file(&local_root.join(local), &join(&dest, remote), progress, cancel)
        });
        self.then_publish(result)
    }

    fn pull(&mut self, names: &[String], local_root: &Path, src_rel: &str, rename: &BTreeMap<String, String>, progress: &dyn Progress, cancel: &CancelToken) -> Result<()> {
        let src = clean_rel(src_rel)?;
        std::fs::create_dir_all(local_root)?;
        for name in names {
            cancel.check()?;
            let local = rename.get(name).unwrap_or(name);
            self.orchestrator.download_file(&join(&src, name), &local_root.join(local), progress, cancel)?;
        }
        Ok(())
    }

    fn delete(&mut self, names: &[String], base: &str) -> Result<()> {
        let base = clean_rel(base)?;
        let result = names.iter().try_for_each(|name| {
            let target = join(&base, name);
            self.orchestrator.db.list_prefix(&target)?.iter().try_for_each(|m| self.orchestrator.delete_file(&m.key))
        });
        self.then_publish(result)
    }

    fn trash(&mut self, names: &[String], base: &str, trash_rel: &str) -> Result<()> {
        let (base, trash) = (clean_rel(base)?, clean_rel(trash_rel)?);
        let result = names.iter().try_for_each(|name| self.orchestrator.db.rename(&join(&base, name), &join(&trash, name)));
        self.then_publish(result)
    }
}

/// Configuration of one swarm account. A service is used when it has at least one bot token.
#[derive(Debug, Clone, Default)]
pub struct SwarmAccountConfig {
    pub name: String,
    pub label: String,
    pub db_path: String,
    pub telegram_tokens: Vec<String>,
    pub telegram_chat: i64,
    pub discord_tokens: Vec<String>,
    pub discord_channel: String,
    pub github_tokens: Vec<String>,
    /// `owner/name`
    pub github_repo: String,
    pub archive_access: String,
    pub archive_secret: String,
    pub archive_item: String,
    pub passphrase: String,
}

/// Build a `SwarmRemote` from account config. `app_dir` is the base dir for relative db paths.
pub fn build_remote(cfg: &SwarmAccountConfig, app_dir: &Path) -> Result<SwarmRemote> {
    let wrong = |what: &str| Error::apfs(format!("swarm account '{}': {what}", cfg.name));
    let mut providers: Vec<Arc<dyn SwarmProvider>> = Vec::new();
    if !cfg.telegram_tokens.is_empty() {
        providers.push(Arc::new(TelegramProvider::new(cfg.telegram_tokens.clone(), cfg.telegram_chat)));
    }
    if !cfg.discord_tokens.is_empty() {
        providers.push(Arc::new(DiscordProvider::new(cfg.discord_tokens.clone(), &cfg.discord_channel)));
    }
    if !cfg.github_tokens.is_empty() {
        providers.push(Arc::new(GithubProvider::new(cfg.github_tokens.clone(), &cfg.github_repo, "totality")));
    }
    if !cfg.archive_access.is_empty() {
        providers.push(Arc::new(ArchiveProvider::new(&cfg.archive_access, &cfg.archive_secret, &cfg.archive_item)));
    }
    if providers.is_empty() {
        return Err(wrong("no service is set up, add the account again"));
    }
    if cfg.passphrase.is_empty() {
        return Err(wrong("an encryption passphrase is missing, add the account again"));
    }
    let db = ManifestDb::open(&app_dir.join(&cfg.db_path))?;
    Ok(SwarmRemote::new(SwarmOrchestrator::new(db, providers, &cfg.passphrase)))
}
