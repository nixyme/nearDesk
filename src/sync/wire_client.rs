//! The live-network half of the sync peer (task 20 S2).
//!
//! io_loop routes sync-id traffic here: the index exchange is complete end to end
//! (request over FileAction, answer over FileResponse, converted back to a
//! [`FolderIndex`]); block streaming over file-transfer jobs is the remaining piece and
//! [`WireSyncPeer::read_block`] says so honestly until it lands.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};

use base::message_proto::{FileAction, Message, SyncIndex as WireIndex};
use hbb_common::{bail, log, tokio, ResultType};
use lazy_static::lazy_static;

use super::scan::FolderIndex;
use super::session::SyncPeer;

/// Sync traffic never shares ids with UI file-transfer jobs: a dedicated high range
/// keeps io_loop's job-table lookups from ever colliding with ours.
const SYNC_ID_BASE: i32 = 9_000_000;

fn next_id() -> i32 {
    static SEQ: AtomicI32 = AtomicI32::new(0);
    SYNC_ID_BASE + SEQ.fetch_add(1, Ordering::SeqCst)
}

pub fn is_sync_id(id: i32) -> bool {
    (SYNC_ID_BASE..SYNC_ID_BASE + 1_000_000).contains(&id)
}

type Inbox = tokio::sync::mpsc::UnboundedSender<WireIndex>;

lazy_static! {
    static ref PENDING: Mutex<HashMap<i32, Inbox>> = Mutex::new(HashMap::new());
}

/// The sender half io_loop needs to push answered indexes in. Returns false when nobody
/// is waiting (a stray or very late answer — dropped with a log line, never a panic).
pub fn route_index(index: WireIndex) -> bool {
    let inbox = PENDING.lock().unwrap().remove(&index.id);
    match inbox {
        Some(tx) => tx.send(index).is_ok(),
        None => {
            log::warn!("sync index for unknown id {} dropped", index.id);
            false
        }
    }
}

/// The live peer: sends FileActions over the session's message sink and waits for the
/// routed answers. `peer` is the post-box the client session owns (`Data::SyncSink`-style
/// injection keeps this testable without a socket).
pub struct WireSyncPeer {
    pub sink: Box<dyn Fn(Message) + Send + Sync>,
}

impl WireSyncPeer {
    pub fn new(sink: Box<dyn Fn(Message) + Send + Sync>) -> Self {
        Self { sink }
    }

    fn send_file_action(&self, action: FileAction) {
        let mut msg = Message::new();
        msg.set_file_action(action);
        (self.sink)(msg);
    }
}

impl SyncPeer for WireSyncPeer {
    fn folder_index(&mut self, remote_root: &str) -> ResultType<FolderIndex> {
        let id = next_id();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        PENDING.lock().unwrap().insert(id, tx);
        let mut action = FileAction::new();
        let mut req = base::message_proto::SyncIndexRequest::new();
        req.id = id;
        req.path = remote_root.to_string();
        action.set_sync_index_request(req);
        self.send_file_action(action);

        // The session round-trip is seconds-scale (a first scan of a big folder walks
        // the disk); block on a dedicated thread so SyncPeer's sync signature holds
        // inside the async client without deadlocking the runtime.
        let answered = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let idx = rx.blocking_recv();
            let _ = answered.0.send(idx);
            PENDING.lock().unwrap().remove(&id);
        });
        // A missing answer in ten minutes is a dead session, not a slow folder.
        match answered
            .1
            .recv_timeout(std::time::Duration::from_secs(600))
        {
            Ok(Some(wire)) => super::wire::from_wire(&wire),
            Ok(None) => bail!("session closed before the sync index arrived"),
            Err(_) => {
                PENDING.lock().unwrap().remove(&id);
                bail!("timed out waiting for the sync index of {remote_root}")
            }
        }
    }

    fn read_block(
        &mut self,
        _remote_root: &str,
        _path: &str,
        _block_id: usize,
    ) -> ResultType<Vec<u8>> {
        // Block streaming rides the file-transfer job machinery (send / digest /
        // send_confirm tail-pull) — wired in the next S2 increment; until then sync
        // rounds against a live peer stop after the index exchange rather than
        // pretending to fetch.
        bail!("sync block streaming is not wired to the network yet")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_range_is_recognized_and_routed() {
        assert!(is_sync_id(SYNC_ID_BASE));
        assert!(!is_sync_id(42));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        PENDING.lock().unwrap().insert(SYNC_ID_BASE + 5, tx);
        let mut wire = WireIndex::new();
        wire.id = SYNC_ID_BASE + 5;
        wire.entries.push({
            let mut e = base::message_proto::SyncIndexEntry::new();
            e.path = "a.txt".into();
            e.size = 3;
            e.mtime = 7;
            e.blocks = vec!["deadbeefdeadbeefdeadbeefdeadbeef".into()];
            e
        });
        assert!(route_index(wire));
        let got = rx.blocking_recv().unwrap();
        let index = crate::sync::wire::from_wire(&got).unwrap();
        assert_eq!(index.files.len(), 1);
        assert_eq!(index.files["a.txt"].size, 3);
        // Unknown ids are dropped, not fatal.
        let mut stray = WireIndex::new();
        stray.id = SYNC_ID_BASE + 99;
        assert!(!route_index(stray));
    }
}
