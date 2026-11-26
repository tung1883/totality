pub mod archive;
pub mod discord;
pub mod githost;
pub mod telegram;

pub use archive::ArchiveProvider;
pub use discord::DiscordProvider;
pub use githost::GithostProvider;
pub use telegram::TelegramProvider;

use totality_core::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "provider")]
pub enum ChunkRef {
    Archive { item: String, file: String },
    Githost { path: String, commit_sha: String, cdn_url: String },
    Discord { attachment_url: String, message_id: String, bot_index: usize },
    Telegram { file_id: String, message_id: i64, bot_index: usize },
}

pub trait SwarmProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn upload_chunk(&self, data: &[u8], chunk_name: &str) -> Result<ChunkRef>;
    fn download_chunk(&self, ref_: &ChunkRef) -> Result<Vec<u8>>;
    fn delete_chunk(&self, ref_: &ChunkRef) -> Result<()>;
}
