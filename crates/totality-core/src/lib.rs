//! Native (no VM) APFS reader/writer for unencrypted, snapshot-free volumes.
//!
//! Port of the Python reference (`apfs_native.py`, `apfs_vol.py`, `apfs_fs.py`).
//! Metadata is edited in place; all edits go through a [`tx::Tx`] that buffers dirty blocks and
//! journals the old contents before committing.

pub mod btree;
pub mod check;
pub mod common;
pub mod session;
pub mod btree_mut;
pub mod checksum;
pub mod container;
pub mod device;
pub mod error;
pub mod fs;
pub mod fs_rename;
pub mod fs_write;
pub mod node;
pub mod rd;
pub mod space;
pub mod tx;
pub mod view;
pub mod volume;

pub use error::{Error, Result};

// object types
pub const T_NXSB: u32 = 1;
pub const T_BTREE: u32 = 2;
pub const T_BTNODE: u32 = 3;
pub const T_SPACEMAN: u32 = 5;
pub const T_CIB: u32 = 7;
pub const T_OMAP: u32 = 11;
pub const T_CPMAP: u32 = 12;
pub const T_FSTREE: u32 = 14;
pub const T_BLOCKREFTREE: u32 = 15;
pub const OBJ_VIRTUAL: u32 = 0;
pub const OBJ_EPHEMERAL: u32 = 0x8000_0000;
pub const OBJ_PHYSICAL: u32 = 0x4000_0000;

// btree node flags
pub const BT_ROOT: u16 = 1;
pub const BT_LEAF: u16 = 2;
pub const BT_FIXED: u16 = 4;
pub const BTF_KV_NONALIGNED: u32 = 0x40;

// fs record types
pub const R_EXTENT: u64 = 2;
pub const R_INODE: u64 = 3;
pub const R_XATTR: u64 = 4;
pub const R_SIBLING: u64 = 5;
pub const R_DSTREAM_ID: u64 = 6;
pub const R_CRYPTO: u64 = 7;
pub const R_FILE_EXTENT: u64 = 8;
pub const R_DREC: u64 = 9;
pub const R_DIR_STATS: u64 = 10;

pub const ROOT_INO: u64 = 2;
pub const PRIV_INO: u64 = 3;
pub const INODE_NO_RSRC_FORK: u64 = 0x8000;
pub const INODE_MAINTAIN_DIR_STATS: u64 = 0x2;
pub const INCOMPAT_CASE_INSENSITIVE: u64 = 0x1;
pub const INCOMPAT_NORM_INSENSITIVE: u64 = 0x8;
pub const INCOMPAT_SEALED: u64 = 0x20;
pub const FS_UNENCRYPTED: u64 = 1;

pub const OBJ_ID_MASK: u64 = (1 << 60) - 1;
