pub mod crypto;
pub mod manifest_db;
pub mod orchestrator;
pub mod providers;

pub use manifest_db::ManifestDb;
pub use orchestrator::SwarmOrchestrator;
pub use providers::archive::ArchiveProvider;
pub use providers::discord::DiscordProvider;
pub use providers::githost::GithostProvider;
pub use providers::telegram::TelegramProvider;

use totality_transfer::common::{clean_rel, join, Entry};
use totality_transfer::session::{CancelToken, Progress};
use totality_core::{Error, Result};
use totality_sync::Remote;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

pub const PREFIX: &str = "swarm:";

pub struct SwarmRemote {
    orchestrator: SwarmOrchestrator,
}

impl SwarmRemote {
    pub fn new(orchestrator: SwarmOrchestrator) -> Self {
        Self { orchestrator }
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

    fn push(
        &mut self,
        local_root: &Path,
        names: &[(String, String)],
        dest: &str,
        progress: &dyn Progress,
        cancel: &CancelToken,
    ) -> Result<()> {
        let dest = clean_rel(dest)?;
        for (local_name, remote_name) in names {
            cancel.check()?;
            let local_path = local_root.join(local_name);
            let remote_key = join(&dest, remote_name);
            self.orchestrator.upload_file(&local_path, &remote_key, progress, cancel)?;
        }
        Ok(())
    }

    fn pull(
        &mut self,
        names: &[String],
        local_root: &Path,
        src_rel: &str,
        rename: &BTreeMap<String, String>,
        progress: &dyn Progress,
        cancel: &CancelToken,
    ) -> Result<()> {
        let src = clean_rel(src_rel)?;
        std::fs::create_dir_all(local_root)?;
        for name in names {
            cancel.check()?;
            let remote_key = join(&src, name);
            let local_name = rename.get(name).unwrap_or(name);
            let local_path = local_root.join(local_name);
            self.orchestrator.download_file(&remote_key, &local_path, progress, cancel)?;
        }
        Ok(())
    }

    fn delete(&mut self, names: &[String], base: &str) -> Result<()> {
        let base = clean_rel(base)?;
        for name in names {
            let remote_key = join(&base, name);
            self.orchestrator.delete_file(&remote_key)?;
        }
        Ok(())
    }

    fn trash(&mut self, names: &[String], base: &str, trash_rel: &str) -> Result<()> {
        let (base, trash) = (clean_rel(base)?, clean_rel(trash_rel)?);
        for name in names {
            let old_key = join(&base, name);
            let new_key = join(&trash, name);
            self.orchestrator.db.move_prefix(&old_key, &new_key)?;
        }
        Ok(())
    }
}

/// Configuration for a single swarm account.
#[derive(Debug, Clone)]
pub struct SwarmAccountConfig {
    pub name: String,
    pub label: String,
    pub db_path: String,
    pub archive_access: Option<String>,
    pub archive_secret: Option<String>,
    pub archive_bucket: Option<String>,
    pub archive_enc_key: Option<String>,
}

/// Build a `SwarmRemote` from account config. `app_dir` is the base dir for relative db paths.
pub fn build_remote(cfg: &SwarmAccountConfig, app_dir: &Path) -> Result<SwarmRemote> {
    let db_path = if Path::new(&cfg.db_path).is_absolute() {
        Path::new(&cfg.db_path).to_path_buf()
    } else {
        app_dir.join(&cfg.db_path)
    };
    let db = ManifestDb::open(&db_path)?;

    let mut providers: Vec<Arc<dyn providers::SwarmProvider>> = Vec::new();

    if let (Some(access), Some(secret), Some(bucket), Some(enc)) = (
        &cfg.archive_access,
        &cfg.archive_secret,
        &cfg.archive_bucket,
        &cfg.archive_enc_key,
    ) {
        providers.push(Arc::new(ArchiveProvider::new(access, secret, bucket, enc)));
    }

    if providers.is_empty() {
        return Err(Error::apfs(format!(
            "swarm account '{}': no providers configured",
            cfg.name
        )));
    }

    Ok(SwarmRemote::new(SwarmOrchestrator::new(db, providers)))
}
