//! Session-owned routing for index and block replies. The synchronous SyncPeer API
//! must run on a dedicated thread (or spawn_blocking), never an async I/O worker.
#[path = "replies.rs"]
mod replies;
use replies::{Kind, Pending, Replies, Requests};
use base::message_proto::{FileAction, Message, SyncBlock as WireBlock, SyncIndex as WireIndex};
use hbb_common::{anyhow::anyhow, bail, ResultType};
use std::time::{Duration, Instant};
use std::sync::Arc;
use super::progress::TransferProgress;
use super::{scan::FolderIndex, session::SyncPeer, workspace::{Mutation, PendingIndex, WorkspacePeer, STAGE_WINDOW}};

const INDEX_TIMEOUT: Duration = Duration::from_secs(600);
const BLOCK_TIMEOUT: Duration = Duration::from_secs(120);
const MUTATION_TIMEOUT: Duration = Duration::from_secs(30);

enum Reply {
    Index(WireIndex),
    PackedIndex(Vec<u8>),
    Block(WireBlock),
    Mutation(base::message_proto::SyncMutationReply),
}

struct IndexParts {
    total: usize,
    data: Vec<u8>,
}

impl IndexParts {
    fn accept(slot: &mut Option<Box<Self>>, part: WireIndex) -> Option<Reply> {
        use super::wire::{INDEX_LIMIT, INDEX_PART};
        let total = part.zstd_size as usize;
        let offset = part.part_offset as usize;
        if slot.is_none() && total == 0 && offset == 0 && part.zstd_part.is_empty() {
            return Some(Reply::Index(part));
        }
        if total > INDEX_LIMIT || offset >= total || part.zstd_part.len() != INDEX_PART.min(total - offset)
            || slot.as_ref().map_or(offset != 0, |p| p.total != total || p.data.len() != offset)
            || !part.entries.is_empty() || !part.error.is_empty() || !part.protection_v1.is_empty()
            || !part.unreadable_paths.is_empty() || !part.vault_directories.is_empty()
        {
            let mut error = WireIndex::new();
            error.id = part.id;
            error.error = "invalid sync index part".into();
            return Some(Reply::Index(error));
        }
        let parts = slot.get_or_insert_with(|| Box::new(Self { total, data: Vec::new() }));
        parts.data.extend_from_slice(&part.zstd_part);
        (parts.data.len() == total).then(|| Reply::PackedIndex(std::mem::take(&mut parts.data)))
    }
}

/// Owned by one live connection round. Dropping it immediately cancels every waiter.
/// A WireSyncPeer holds only a weak request handle and cannot extend the connection's life.
pub struct SessionReplies { replies: Replies<Reply> }
impl SessionReplies {
    pub fn new() -> Self { Self { replies: Replies::new() } }
    pub fn peer(&self, progress: Arc<TransferProgress>, sink: Box<dyn Fn(Message) + Send + Sync>) -> WireSyncPeer {
        WireSyncPeer { large_index: false, pair_agreement: false, source_changed: false, progress, sink, requests: self.replies.requests(), index_timeout: INDEX_TIMEOUT, block_timeout: BLOCK_TIMEOUT }
    }
    pub fn route_mutation(&self, reply: base::message_proto::SyncMutationReply) -> bool {
        self.replies.deliver(reply.id, Kind::Mutation, Reply::Mutation(reply))
    }
    pub fn route_index(&self, index: WireIndex) -> bool {
        self.replies.deliver_with(index.id, Kind::Index, |slot| IndexParts::accept(slot, index))
    }
    pub fn route_block(&self, block: WireBlock) -> bool {
        self.replies.deliver(block.id, Kind::Block, Reply::Block(block))
    }
}
impl Default for SessionReplies { fn default() -> Self { Self::new() } }
pub fn is_sync_id(id: i32) -> bool { replies::is_sync_id(id) }

pub struct WireSyncPeer {
    pair_agreement: bool,
    large_index: bool,
    source_changed: bool,
    progress: Arc<TransferProgress>,
    sink: Box<dyn Fn(Message) + Send + Sync>,
    requests: Requests<Reply>,
    index_timeout: Duration,
    block_timeout: Duration,
}
impl WireSyncPeer {
    fn request(&self, kind: Kind, action: impl FnOnce(i32) -> FileAction) -> ResultType<Pending<Reply>> {
        let pending = self.requests.register(kind).map_err(|e| anyhow!(e))?;
        let mut message = Message::new();
        message.set_file_action(action(pending.id()));
        (self.sink)(message);
        Ok(pending)
    }

    fn request_mutation(&self, command: &Mutation, data: &[u8]) -> ResultType<Pending<Reply>> {
        self.request_json(serde_json::to_string(command)?, data)
    }

    fn request_json(&self, command: String, data: &[u8]) -> ResultType<Pending<Reply>> {
        self.request(Kind::Mutation, |id| {
            let mut req = base::message_proto::SyncMutationRequest::new();
            req.id = id; req.command = command; req.data = data.to_vec().into();
            let mut action = FileAction::new(); action.set_sync_mutation_request(req); action
        })
    }

    #[cfg(windows)]
    pub(crate) fn host_update_request(&mut self, command: serde_json::Value, data: &[u8]) -> ResultType<Vec<u8>> {
        use crate::auto_update::contact_source;
        let json = serde_json::to_string(&command)?;
        if contact_source::command(&json).is_none() || data.len() > contact_source::data_limit(&command) {
            bail!("invalid contact update request");
        }
        let manifest = command["op"] == "host_update_manifest_v1";
        let reply = Self::mutation_reply(self.request_json(json, data)?, self.block_timeout)?;
        let limit = if manifest { neardesk_update::MAX_MANIFEST_BYTES as usize } else { contact_source::BLOCK_SIZE };
        if reply.data.len() > limit {
            bail!("oversized contact update response");
        }
        Ok(reply.data.to_vec())
    }

    #[cfg(windows)]
    pub(crate) fn host_update_manifest(&mut self) -> ResultType<Vec<u8>> {
        self.host_update_request(serde_json::json!({"op":"host_update_manifest_v1"}), &[])
    }

    #[cfg(windows)]
    pub(crate) fn host_update_object(&mut self, release: &str, object: &str, offset: u64) -> ResultType<Vec<u8>> {
        self.host_update_request(serde_json::json!({
            "op":"host_update_object_v1", "release":release, "object":object, "offset":offset
        }), &[])
    }

    fn request_block(&self, root: &str, path: &str, block_id: usize) -> ResultType<Pending<Reply>> {
        let block_id = u32::try_from(block_id).map_err(|_| anyhow!("sync block id exceeds u32"))?;
        self.request(Kind::Block, |id| {
            let mut req = base::message_proto::SyncBlockRequest::new();
            req.id = id; req.root = root.to_owned(); req.path = path.to_owned(); req.block_id = block_id;
            let mut action = FileAction::new(); action.set_sync_block_request(req); action
        })
    }

    fn mutation_reply(pending: Pending<Reply>, timeout: Duration) -> ResultType<base::message_proto::SyncMutationReply> {
        match pending.wait(timeout).map_err(|e| anyhow!(e))? {
            Reply::Mutation(reply) if reply.error.is_empty() => Ok(reply),
            Reply::Mutation(reply) => bail!("peer sync operation failed: {}",reply.error),
            _ => bail!("unexpected sync mutation reply"),
        }
    }

    fn block_reply(&mut self, pending: Pending<Reply>, timeout: Duration) -> ResultType<Vec<u8>> {
        match pending.wait(timeout).map_err(|e| anyhow!(e))? {
            Reply::Block(block) if !block.error.is_empty() => bail!("peer sync block read failed: {}", block.error),
            Reply::Block(block) if block.data.len() > super::BLOCK_SIZE => bail!("sync block exceeds the block size"),
            Reply::Block(block) => {
                self.source_changed |= block.source_changed;
                self.progress.download(block.data.len());
                Ok(block.data.to_vec())
            }
            _ => bail!("unexpected sync block reply"),
        }
    }

    fn request_index(&mut self, root: &str) -> ResultType<PendingIndex> {
        let deadline = Instant::now() + self.index_timeout;
        self.source_changed = false;
        let pending = self.request(Kind::Index, |id| {
            let mut req = base::message_proto::SyncIndexRequest::new();
            req.id = id;
            req.path = root.to_owned();
            req.accepts_unreadable_paths = true;
            req.accepts_index_parts = true;
            req.accepts_unreadable_subtrees = true;
            req.accepts_streamed_index = true;
            let mut action = FileAction::new();
            action.set_sync_index_request(req);
            action
        })?;
        Ok(Box::new(move || {
            let timeout = deadline.saturating_duration_since(Instant::now());
            let id = pending.id();
            match pending.wait(timeout).map_err(|e| anyhow!(e))? {
                Reply::Index(index) => super::wire::decode_index(std::borrow::Cow::Owned(index)),
                Reply::PackedIndex(data) => super::wire::unpack_index(id, &data),
                _ => bail!("unexpected sync index reply"),
            }
        }))
    }
}

impl WorkspacePeer for WireSyncPeer {
    fn transfer_progress(&self) -> Option<&TransferProgress> { Some(&self.progress) }
    fn connected(&self) -> bool { self.requests.is_open() }
    fn source_changed(&self) -> bool { self.source_changed }
    fn supports_pair_agreement(&self) -> bool { self.pair_agreement }
    fn supports_large_index(&self) -> bool { self.large_index }
    fn has_pair_agreement(&mut self, query: &Mutation) -> ResultType<bool> {
        let response = Self::mutation_reply(self.request_mutation(query, &[])?, self.index_timeout)?;
        match response.data.as_ref() {
            [1] => Ok(true),
            [0] => Ok(false),
            _ => bail!("invalid sync agreement response"),
        }
    }

    fn begin_folder_index(&mut self, root: &str) -> ResultType<Option<PendingIndex>> {
        self.request_index(root).map(Some)
    }

    fn mutate(&mut self, command: &Mutation, data: &[u8]) -> ResultType<()> {
        let timeout = if matches!(command, Mutation::ArchiveVault { .. } | Mutation::Commit { .. } | Mutation::ProtectedDelete { .. } | Mutation::PairAgreement { .. }) { self.index_timeout } else { MUTATION_TIMEOUT };
        Self::mutation_reply(self.request_mutation(command, data)?, timeout).map(drop)
    }

    fn try_lease(
        &mut self,
        key: &str,
        holder: &str,
        ttl: Duration,
        release: bool,
    ) -> ResultType<bool> {
        let command = Mutation::SyncPairLease {
            key: key.to_owned(),
            holder: holder.to_owned(),
            ttl_ms: ttl.as_millis() as u64,
            release,
        };
        let reply = Self::mutation_reply(self.request_mutation(&command, &[])?, MUTATION_TIMEOUT)?;
        if reply.data.len() > 1024 {
            bail!("oversized sync lease response");
        }
        let value: serde_json::Value = serde_json::from_slice(&reply.data)?;
        Ok(value
            .get("granted")
            .and_then(|item| item.as_bool())
            .unwrap_or(false))
    }

    fn witnesses(&mut self, command: &Mutation) -> ResultType<Vec<Option<super::protection::Tombstone>>> {
        let reply = Self::mutation_reply(self.request_mutation(command, &[])?, self.index_timeout)?;
        if reply.data.len() > 8 * 1024 * 1024 { bail!("oversized sync evidence response"); }
        Ok(serde_json::from_slice(&reply.data)?)
    }

    fn probe_block_reuse(&mut self) -> ResultType<bool> {
        let reply = Self::mutation_reply(self.request_mutation(&Mutation::Probe, &[])?, MUTATION_TIMEOUT)?;
        self.large_index = reply.streamed_index;
        self.pair_agreement = reply.data.as_ref() == super::pair_agreement::CAPABILITY;
        Ok(reply.block_reuse_v1)
    }

    fn delta_reply(&mut self, command: &Mutation) -> ResultType<Vec<u8>> {
        let (timeout, max) = match command {
            Mutation::PairHistory { .. } => (self.index_timeout, 8 * 1024 * 1024),
            Mutation::ChunkSignatures { size, .. } => (self.index_timeout, super::chunks::signature_limit(*size)),
            Mutation::CopyBlocks { copies, .. } => (self.block_timeout, copies.len()),
            _ => bail!("unexpected sync delta request"),
        };
        let reply = Self::mutation_reply(self.request_mutation(command, &[])?, timeout)?;
        if !reply.block_reuse_v1 || reply.data.len() > max {
            bail!("invalid sync delta response");
        }
        Ok(reply.data.to_vec())
    }

    fn read_stage_blocks(&mut self, root: &str, path: &str, blocks: &[usize]) -> ResultType<Vec<Vec<u8>>> {
        if blocks.len() > STAGE_WINDOW { bail!("too many sync blocks in flight"); }
        let deadline = Instant::now() + self.block_timeout;
        let pending = blocks.iter().map(|&id| self.request_block(root, path, id)).collect::<ResultType<Vec<_>>>()?;
        pending.into_iter().map(|p| self.block_reply(p, deadline.saturating_duration_since(Instant::now()))).collect()
    }

    fn write_stage_blocks(&mut self, writes: &[(Mutation, Vec<u8>)]) -> ResultType<()> {
        if writes.len() > STAGE_WINDOW || writes.iter().any(|(command, _)| !matches!(command, Mutation::Write { .. })) {
            bail!("only a bounded window of partial file writes may be queued");
        }
        let deadline = Instant::now() + MUTATION_TIMEOUT;
        let mut pending = Vec::with_capacity(writes.len());
        let mut result = Ok(());
        for (command, data) in writes {
            match self.request_mutation(command, data) {
                Ok(p) => pending.push((p, data.len())),
                Err(error) => { result = Err(error); break; }
            }
        }
        // Drain all submitted writes before returning, even after an error. Only the
        // caller can publish a file, after every acknowledgement and content hash.
        for (p, bytes) in pending {
            let reply = Self::mutation_reply(p, deadline.saturating_duration_since(Instant::now())).map(drop);
            if reply.is_ok() { self.progress.upload(bytes); }
            if result.is_ok() { result = reply; }
        }
        result
    }
}
impl SyncPeer for WireSyncPeer {
    fn folder_index(&mut self, remote_root: &str) -> ResultType<FolderIndex> {
        let receive = self.request_index(remote_root)?;
        receive()
    }
    fn read_block(&mut self, remote_root: &str, path: &str, block_id: usize) -> ResultType<Vec<u8>> {
        self.block_reply(self.request_block(remote_root, path, block_id)?, self.block_timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    #[test]
    fn large_folder_index_round_trips_in_bounded_frames() {
        use crate::sync::{wire, FileIndexEntry, BLOCK_SIZE};
        use hbb_common::protobuf::Message as _;
        let mut folder = FolderIndex::default();
        // The digest list alone exceeds direct NearLink's 8 MiB frame ceiling.
        folder.files.insert("archive".into(), FileIndexEntry {
            size: 300_000 * BLOCK_SIZE as u64,
            mtime: 1,
            blocks: (0..300_000u32).map(|n| crate::sync::block_hash(&n.to_le_bytes())).collect(),
        });
        let folder = Arc::new(folder);
        let source = folder.clone();
        let session = Arc::new(SessionReplies::new());
        let router = session.clone();
        let mut peer = session.peer(Default::default(), Box::new(move |message| {
            let Some(base::message_proto::message::Union::FileAction(action)) = message.union else { panic!() };
            let Some(base::message_proto::file_action::Union::SyncIndexRequest(req)) = action.union else { panic!() };
            let old = wire::index_frames(req.id, &source, false, false).unwrap();
            assert_eq!(old.len(), 1);
            assert!(old[0].compute_size() > 8 << 20);
            drop(old);
            let frames = wire::index_frames(req.id, &source, req.accepts_index_parts, req.accepts_streamed_index).unwrap();
            assert!(frames.len() > 1);
            for frame in frames {
                let bytes = frame.write_to_bytes().unwrap();
                assert!(bytes.len() <= wire::INDEX_PART + 64);
                assert!(router.route_index(WireIndex::parse_from_bytes(&bytes).unwrap()));
            }
        }));
        assert_eq!(peer.folder_index("/test").unwrap(), *folder);
    }

    #[test]
    fn reordered_incomplete_and_unrequested_index_parts_cannot_complete_a_scan() {
        use crate::sync::wire::{INDEX_LIMIT, INDEX_PART};
        let session = SessionReplies::new();
        let requests = session.replies.requests();
        let first = |id| {
            let mut part = WireIndex::new();
            part.id = id;
            part.zstd_size = (INDEX_PART + 1) as u32;
            part.zstd_part = vec![1; INDEX_PART].into();
            part
        };
        for case in 0..5 {
            let pending = requests.register(Kind::Index).unwrap();
            let id = pending.id();
            let mut part = first(id);
            match case {
                0 => part.zstd_size = INDEX_LIMIT as u32 + 1,
                1 => { part.part_offset = INDEX_PART as u32; part.zstd_part = vec![1].into(); }
                2 => { assert!(session.route_index(first(id))); } // duplicate
                3 => {
                    assert!(session.route_index(first(id)));
                    part = WireIndex::new();
                    part.id = id;
                }
                _ => {
                    assert!(session.route_index(first(id)));
                    assert!(pending.wait(Duration::ZERO).is_err());
                    assert!(!session.route_index(part));
                    continue;
                }
            }
            assert!(session.route_index(part));
            let Ok(Reply::Index(error)) = pending.wait(Duration::ZERO) else { panic!() };
            assert!(!error.error.is_empty());
        }
    }

    #[test]
    fn index_request_overlaps_local_work_and_a_dropped_scan_rejects_late_replies() {
        let session = SessionReplies::new();
        let (sent, requests) = std::sync::mpsc::channel();
        let mut peer = session.peer(Default::default(), Box::new(move |message| {
            let Some(base::message_proto::message::Union::FileAction(action)) = message.union else { panic!("expected file action") };
            let Some(base::message_proto::file_action::Union::SyncIndexRequest(req)) = action.union else { panic!("expected index request") };
            sent.send(req.id).unwrap();
        }));
        peer.index_timeout = Duration::ZERO;
        let abandoned = peer.request_index("/remote").unwrap();
        let mut late = WireIndex::new();
        late.id = requests.try_recv().unwrap();
        drop(abandoned);

        let receive = peer.request_index("/remote").unwrap();
        let mut ready = WireIndex::new();
        ready.id = requests.try_recv().unwrap();
        assert_ne!(late.id, ready.id);
        assert!(!session.route_index(late));
        assert!(session.route_index(ready));
        assert!(receive().unwrap().files.is_empty());
    }

    #[test]
    fn staged_reads_are_in_flight_together_and_return_in_requested_order() {
        let replies = Arc::new(SessionReplies::new());
        let target = replies.clone();
        let waiting = std::sync::Mutex::new(Vec::new());
        let mut peer = replies.peer(Default::default(), Box::new(move |message| {
            let Some(base::message_proto::message::Union::FileAction(action)) = message.union else { panic!("expected file action") };
            let Some(base::message_proto::file_action::Union::SyncBlockRequest(req)) = action.union else { panic!("expected block") };
            let mut waiting = waiting.lock().unwrap();
            waiting.push((req.id, req.block_id));
            if waiting.len() == 3 {
                for (id, block_id) in waiting.drain(..).rev() {
                    let mut reply = WireBlock::new();
                    reply.id = id;
                    reply.source_changed = block_id == 1;
                    reply.data = vec![block_id as u8].into();
                    assert!(target.route_block(reply));
                }
            }
        }));
        peer.block_timeout = Duration::from_millis(150);
        assert_eq!(peer.read_stage_blocks("/test", "data", &[4, 1, 7]).unwrap(), vec![vec![4], vec![1], vec![7]]);
        assert_eq!(peer.progress.totals(), (0, 3));
        assert!(peer.source_changed());
        assert!(peer.read_stage_blocks("/test", "data", &[0; STAGE_WINDOW + 1]).is_err());
    }

    #[test]
    fn staged_write_errors_are_propagated_and_final_operations_are_never_queued() {
        let replies = Arc::new(SessionReplies::new());
        let target = replies.clone();
        let seen = Arc::new(AtomicUsize::new(0));
        let count = seen.clone();
        let mut peer = replies.peer(Default::default(), Box::new(move |message| {
            let Some(base::message_proto::message::Union::FileAction(action)) = message.union else { panic!("expected file action") };
            let Some(base::message_proto::file_action::Union::SyncMutationRequest(req)) = action.union else { panic!("expected write") };
            let mut ack = base::message_proto::SyncMutationReply::new();
            ack.id = req.id;
            if count.fetch_add(1, Ordering::SeqCst) == 1 { ack.error = "stage unavailable".into(); }
            assert!(target.route_mutation(ack));
        }));
        let writes = (0..3).map(|block| (Mutation::Write {
            root: "/test".into(), path: "data".into(), tag: "test".into(),
            stage: None, block, size: 3 * super::super::BLOCK_SIZE as u64,
        }, vec![block as u8])).collect::<Vec<_>>();
        assert!(peer.write_stage_blocks(&writes).unwrap_err().to_string().contains("stage unavailable"));
        assert_eq!(peer.progress.totals(), (2, 0));
        assert!(peer.write_stage_blocks(&[(Mutation::Probe, vec![])]).is_err());
        assert_eq!(seen.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn index_and_block_round_trips_use_the_connection_owned_mailbox() {
        let replies = Arc::new(SessionReplies::new());
        let target = replies.clone();
        let mut peer = replies.peer(Default::default(), Box::new(move |message| {
            let Some(base::message_proto::message::Union::FileAction(action)) = message.union else { panic!("expected file action") };
            match action.union.unwrap() {
                base::message_proto::file_action::Union::SyncIndexRequest(req) => {
                    assert_eq!(req.path, "/remote");
                    let mut index = WireIndex::new(); index.id = req.id;
                    assert!(target.route_index(index));
                }
                base::message_proto::file_action::Union::SyncBlockRequest(req) => {
                    let mut block = WireBlock::new(); block.id = req.id;
                    block.data = format!("{}#{}",req.path,req.block_id).into_bytes().into();
                    assert!(target.route_block(block));
                }
                _ => panic!("unexpected request"),
            }
        }));
        assert!(peer.folder_index("/remote").unwrap().files.is_empty());
        assert_eq!(peer.read_block("/remote","a/b.bin",7).unwrap(), b"a/b.bin#7");
    }
    #[test]
    fn closed_connections_fail_before_sending_and_timed_out_calls_are_not_replayed() {
        let replies = SessionReplies::new(); let count = Arc::new(AtomicUsize::new(0));
        let sent = count.clone(); let mut peer = replies.peer(Default::default(), Box::new(move |_| { sent.fetch_add(1,Ordering::SeqCst); }));
        peer.block_timeout = Duration::ZERO;
        assert!(peer.read_block("/remote","x",0).unwrap_err().to_string().contains("timed out"));
        assert_eq!(count.load(Ordering::SeqCst),1);
        drop(replies);
        assert!(peer.read_block("/remote","x",0).unwrap_err().to_string().contains("closed"));
        assert_eq!(count.load(Ordering::SeqCst),1);
    }
    #[test]
    fn remote_errors_and_oversized_blocks_cannot_be_accepted_as_data() {
        for oversized in [false, true] {
            let replies = Arc::new(SessionReplies::new()); let target = replies.clone();
            let mut peer = replies.peer(Default::default(), Box::new(move |message| {
                let Some(base::message_proto::message::Union::FileAction(action)) = message.union else { panic!() };
                let Some(base::message_proto::file_action::Union::SyncBlockRequest(req)) = action.union else { panic!() };
                let mut block = WireBlock::new(); block.id = req.id;
                if oversized { block.data = vec![0; super::super::BLOCK_SIZE + 1].into(); }
                else { block.error = "file changed since scan".into(); }
                assert!(target.route_block(block));
            }));
            let error = peer.read_block("/remote","x",0).unwrap_err().to_string();
            assert_eq!(peer.progress.totals(), (0, 0));
            assert!(error.contains(if oversized { "exceeds" } else { "file changed" }));
        }
    }
}
