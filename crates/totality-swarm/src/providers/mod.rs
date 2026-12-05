//! The places pieces are kept. Each stores opaque bytes and gives back what is needed to find them again.

pub mod archive;
pub mod discord;
pub mod github;
pub mod http;
pub mod pool;
pub mod telegram;

pub use archive::ArchiveProvider;
pub use discord::DiscordProvider;
pub use github::GithubProvider;
pub use telegram::TelegramProvider;

use serde::{Deserialize, Serialize};
use totality_core::Result;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "lowercase")]
pub enum ChunkRef {
    Telegram { file_id: String, message_id: i64, bot: usize },
    /// several pieces can share one message: `name` says which attachment
    Discord { message_id: String, name: String, bot: usize },
    Github { path: String },
    Archive { item: String, name: String },
}

impl ChunkRef {
    pub fn provider(&self) -> &'static str {
        match self {
            ChunkRef::Telegram { .. } => "telegram",
            ChunkRef::Discord { .. } => "discord",
            ChunkRef::Github { .. } => "github",
            ChunkRef::Archive { .. } => "archive",
        }
    }
}

pub trait SwarmProvider: Send + Sync {
    fn name(&self) -> &'static str;
    /// How many requests can usefully run at once: one for each bot.
    fn bots(&self) -> usize;
    /// How many pieces one request may carry.
    fn batch(&self) -> usize {
        1
    }
    /// Stores pieces; one result for each, in order.
    fn upload(&self, pieces: &[(String, Vec<u8>)]) -> Vec<Result<ChunkRef>>;
    fn download(&self, ref_: &ChunkRef) -> Result<Vec<u8>>;
    /// Removes pieces. Pieces that are already gone are not an error.
    fn delete(&self, refs: &[&ChunkRef]) -> Result<()>;
    /// `false` only when the service says the piece is gone.
    fn exists(&self, ref_: &ChunkRef) -> Result<bool>;
    /// Others can see what is stored there: it must never be given anything unsealed.
    fn public(&self) -> bool {
        false
    }
    /// Stores a piece so that [`SwarmProvider::pinned`] finds it by `name` with nothing but the service.
    fn publish_index(&self, name: &str, data: Vec<u8>) -> Result<ChunkRef>;
    /// The newest piece published under this name.
    fn pinned(&self, name: &str) -> Result<Option<Vec<u8>>>;
}
