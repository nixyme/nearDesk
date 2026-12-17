//! Folder synchronization engine (task 20, the Syncthing-semantics pillar).
//!
//! ## What "Syncthing semantics" means here, concretely
//!
//! Two machines agree on a *sync pair* — this local folder and that folder on that peer —
//! and each keeps the pair converging to the same content:
//!
//! - **Scan**: walk the folder and stream-hash every file (SHA-256 truncated to 128 bits
//!   per 128 KiB block). Size and mtime are metadata, never proof of unchanged content.
//!   The result is a [`FolderIndex`], and it is also the thing two peers exchange.
//! - **Diff**: comparing my index, your index, and *the index of our last agreement* yields a
//!   [`SyncPlan`]: which blocks to pull from you, which of your files my deletions should
//!   remove, and which paths changed on both sides since the agreement — conflicts.
//! - **Conflicts**: newest mtime wins; equal mtimes fall back to the content hash so every
//!   pair in a mesh names the same winner. The loser is kept as
//!   `name.sync-conflict-<peer>-<ts>` rather than destroyed.
//! - **Deletes**: a file present in the last agreement, absent now, and not re-modified —
//!   propagates. The source's file-system journal is the fast proof; when it cannot
//!   testify, a second healthy scan with the same pair and file identities confirms the
//!   deletion. A file that never was in an agreement is just a new file on one side.
//!   Bulk disappearances stop for explicit approval, and a replica whose root identity
//!   changed while empty is rebuilt from its peers instead of being read as deletions.
//!
//! ## Layering (why this module has no transport in it)
//!
//! S1 is the pure core: everything here runs against local paths and plain data structures,
//! which is what makes the semantics testable without two machines. The wire (index exchange,
//! block requests over the existing file-transfer channel and its nearlink transport) is S2
//! and drives this core; the watcher and scheduling that decide *when* to re-run it are S3.
//!
//! ## The `.sync-partial-*` landing rule
//!
//! Every downloaded file lands as a short `.sync-partial-<digest>` beside its target and is renamed
//! into place only when complete, so a crash mid-sync leaves an obvious garbage file, never a
//! half-written real one — the same discipline the transfer path's `.download` suffix has.

pub(crate) mod access;
pub mod apply;
mod rooted;
pub(crate) use rooted::open_agent_file;
mod blocks;
mod chunks;
mod delta;
pub mod diff;
pub mod ignore;
mod paths;
mod limits;
mod snapshot;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) mod volume;
pub mod scan;
mod vault;
pub mod session;
pub mod progress;
pub mod wire;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub mod wire_client;

pub use apply::{apply_delete, complete, keep_conflict_copy, land, write_block};
pub use diff::{diff, Conflict, Pull, SyncPlan};
pub use ignore::IgnoreRules;
pub use scan::{block_hash, hash_blocks, scan, FileIndexEntry, FolderIndex};

/// How large one sync block is. Deliberately the same 128 KiB the file-transfer path uses:
/// sync pulls ride that machinery in S2, and matching sizes mean a transferred block is a
/// sync block with no re-splitting.
pub const BLOCK_SIZE: usize = 128 * 1024;

/// The names this engine reserves inside a synced folder.
pub const IGNORE_FILE: &str = ".sync-ignore";
pub const PARTIAL_SUFFIX_PREFIX: &str = ".sync-partial-";
pub const CONFLICT_MARKER: &str = ".sync-conflict-";

pub mod workspace;
#[cfg(all(windows, feature = "flutter"))]
pub(crate) mod scheduler;
pub(crate) mod local;
mod definition;
mod pair_agreement;
mod lineage;
mod mutation;
pub(crate) mod staging;
mod lease;
mod names;
mod journal;
mod protection;
mod history;
