//! File workspace orchestration. Only this new path pushes; the legacy pull API is unchanged.
pub use super::{definition::WorkspaceSender, mutation::Mutation};
use super::{
    protection::{self, Binding, Candidate, Claim, Tombstone},
    delta::{Catalog, Catalogs},
    ignore::IgnoreRules,
    lease,
    scan::{self, FileIndexEntry, FolderIndex},
    session::SyncPeer,
};
use hbb_common::{
    anyhow::{anyhow, Context},
    bail, config::Config, log, tokio, ResultType,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

#[path = "directories.rs"]
mod directories;
#[path = "safety_plan.rs"]
mod safety_plan;
#[path = "source_watch.rs"]
mod source_watch;
use source_watch::SourceWatch;

#[derive(Default)]
pub(crate) struct Responder {
    pub staging: super::staging::Staging,
    source: Mutex<Option<(String, SourceWatch)>>,
}

pub type PendingIndex = Box<dyn FnOnce() -> ResultType<FolderIndex>>;

pub trait WorkspacePeer: SyncPeer {
    fn connected(&self) -> bool;
    fn source_changed(&self) -> bool { false }
    fn supports_pair_agreement(&self) -> bool { false }
    fn supports_large_index(&self) -> bool { true }
    fn has_pair_agreement(&mut self, _query: &Mutation) -> ResultType<bool> { Ok(false) }
    fn transfer_progress(&self) -> Option<&super::progress::TransferProgress> { None }
    fn mutate(&mut self, command: &Mutation, data: &[u8]) -> ResultType<()>;

    /// Claims the pair's coordination lease on the authority. Test peers need no
    /// coordination; the network peer overrides this with the wire request.
    fn try_lease(
        &mut self,
        _key: &str,
        _holder: &str,
        _ttl: Duration,
        _release: bool,
    ) -> ResultType<bool> {
        Ok(true)
    }

    /// The pending reply must leave the connection available for cancellation checks
    /// during the local scan. Synchronous peers can simply validate the root here.
    fn begin_folder_index(&mut self, _root: &str) -> ResultType<Option<PendingIndex>> {
        Ok(None)
    }

    fn witnesses(&mut self, command: &Mutation) -> ResultType<Vec<Option<Tombstone>>>;

    fn probe_block_reuse(&mut self) -> ResultType<bool> {
        self.mutate(&Mutation::Probe, &[])?;
        Ok(false)
    }

    fn delta_reply(&mut self, _command: &Mutation) -> ResultType<Vec<u8>> {
        bail!("peer does not support sync block reuse")
    }

    fn read_stage_blocks(&mut self, root: &str, path: &str, blocks: &[usize]) -> ResultType<Vec<Vec<u8>>> {
        blocks.iter().map(|&id| self.read_block(root, path, id)).collect()
    }

    fn write_stage_blocks(&mut self, writes: &[(Mutation, Vec<u8>)]) -> ResultType<()> {
        for (write, data) in writes {
            self.mutate(write, data)?;
        }
        Ok(())
    }
}

// Eight normal protocol blocks keep at most 1 MiB of a file in flight per round.
pub(super) const STAGE_WINDOW: usize = 8;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Both,
    Send,
    Receive,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    #[serde(default)]
    pub(super) pair_id: String,
    #[serde(default)]
    pub(super) folder_id: String,
    #[serde(default)]
    operation: String,
    #[serde(default)]
    definition: String,
    pub(super) local_root: String,
    #[serde(default)]
    pub(super) remote_root: String,
    #[serde(default = "both")]
    pub(super) mode: Mode,
    #[serde(default)]
    pub(super) deletions: bool,
}
fn both() -> Mode {
    Mode::Both
}

#[derive(Default, Debug, Serialize)]
struct Report {
    #[serde(skip)]
    staging: super::staging::Staging,
    #[serde(skip)]
    lease: Option<lease::Pair>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    landed_partials: Vec<(bool, String, String)>,
    history: Option<PathBuf>,
    held: usize,
    recheck: bool,
    review: Option<String>,
    /// A per-target warning that does not fail the round (for example a peer too old
    /// to verify deletions). Shown next to the counts, not as an error.
    notice: Option<String>,
    sample: Vec<String>,
    sent: usize,
    received: usize,
    deleted: usize,
    conflicts: usize,
    bytes: u64,
    elapsed_ms: u64,
    skipped: bool,
    defined: bool,
    error: Option<String>,
}

pub fn receive(command: &str, data: &[u8], sender: Option<&WorkspaceSender>) -> Result<Vec<u8>, String> {
    super::mutation::receive(command, data, sender).map_err(|e| format!("{e:#}"))
}

pub(crate) fn receive_staged(command: &str, data: &[u8], sender: Option<&WorkspaceSender>, staging: &super::staging::Staging) -> Result<Vec<u8>, String> {
    super::mutation::receive_staged(command, data, sender, staging).map_err(|e| format!("{e:#}"))
}

pub(super) fn inbox_directory() -> std::path::PathBuf {
    let configured =
        crate::ui_interface::get_option(base::config::keys::OPTION_QUICK_RECEIVE_DIRECTORY);
    if !configured.is_empty() && Path::new(&configured).is_absolute() {
        return PathBuf::from(configured);
    }
    base::fs::inbox_dir()
}

pub fn upload_overwrite_detection(version: i64, destination: &str) -> bool {
    // The receiver deduplicates quick drops. A digest negotiation would otherwise
    // pause the hidden sender on an overwrite dialog before any block is sent.
    !destination.starts_with(base::fs::QUICK_INBOX) && base::fs::can_enable_overwrite_detection(version)
}

pub fn resolve_inbox(path: &str) -> ResultType<String> {
    let rest = path
        .strip_prefix(base::fs::QUICK_INBOX)
        .ok_or_else(|| anyhow!("invalid inbox marker"))?;
    let name = rest
        .strip_prefix('/')
        .or_else(|| rest.strip_prefix('\\'))
        .ok_or_else(|| anyhow!("invalid inbox separator"))?;
    if name.contains(['/', '\\']) {
        bail!("invalid inbox filename");
    }
    super::paths::validate(name)?;
    let inbox = inbox_directory();
    fs::create_dir_all(&inbox)?;
    Ok(super::apply::safe_join(&inbox, name)?
        .to_string_lossy()
        .into_owned())
}

pub(crate) async fn index_responses(
    id: i32,
    root: String,
    accepts_unreadable_paths: bool,
    accepts_index_parts: bool,
    accepts_unreadable_subtrees: bool,
    accepts_streamed_index: bool,
    session: Arc<Responder>,
) -> Vec<base::message_proto::Message> {
    let result: ResultType<_> = async {
        let root = tokio::task::spawn_blocking(move || peer_root(&root).map(|_| root)).await??;
        // Windows signals pending directory notifications when their issuing thread
        // exits. Arm on the connection runtime, which outlives idle scan workers.
        let watch = SourceWatch::start(Path::new(&root));
        tokio::task::spawn_blocking(move || -> ResultType<_> {
            let index = super::wire::scan_wire_index(&root)?;
            // A leaf-only client could propagate deletions beneath an inaccessible directory.
            if index.skipped_directory && !accepts_unreadable_subtrees {
                bail!("部分子目录无法读取，请恢复读取权限或更新发起同步的电脑后重试");
            }
            if !accepts_unreadable_paths && !index.unreadable.is_empty() {
                bail!("同步目录内有文件暂时无法读取，解锁文件或更新发起端后重试");
            }
            let frames = super::wire::index_frames(id, &index, accepts_index_parts, accepts_streamed_index)?;
            *session.source.lock().unwrap() = Some((root.clone(), watch));
            Ok((root, index, frames))
        }).await?
    }.await;
    let frames = match result {
        Ok((root, index, frames)) => {
            super::pair_agreement::remember_scan(root, index);
            frames
        }
        Err(error) => {
            let mut index = super::wire::to_wire(id, &Default::default());
            index.error = format!("{error:#}");
            vec![index]
        }
    };
    frames.into_iter().map(|index| {
        let mut response = base::message_proto::FileResponse::new();
        response.set_sync_index(index);
        let mut message = base::message_proto::Message::new();
        message.set_file_response(response);
        message
    }).collect()
}

pub(crate) async fn block_response(
    id: i32,
    root: String,
    path: String,
    block: u32,
    session: Arc<Responder>,
) -> base::message_proto::Message {
    let result = tokio::task::spawn_blocking(move || -> ResultType<_> {
        peer_root(&root)?;
        let data = super::wire::read_wire_block(&root, &path, block as usize)?;
        let changed = session.source.lock().unwrap().as_ref()
            .is_some_and(|(watched, watch)| watched == &root && watch.changed());
        Ok((data, changed))
    })
    .await
    .map_err(|e| anyhow!("{e}"))
    .and_then(|r| r);
    let mut reply = base::message_proto::SyncBlock::new();
    reply.id = id;
    match result {
        Ok((data, changed)) => {
            reply.data = data.into();
            reply.source_changed = changed;
        }
        Err(error) => reply.error = format!("{error:#}"),
    }
    let mut response = base::message_proto::FileResponse::new();
    response.set_sync_block(reply);
    let mut message = base::message_proto::Message::new();
    message.set_file_response(response);
    message
}

fn peer_root(root: &str) -> ResultType<()> {
    if !Path::new(root).is_absolute() {
        bail!("sync root must be absolute");
    }
    super::history::allowed_root(Path::new(root))?;
    #[cfg(target_os = "android")]
    if !crate::common::is_peer_path_allowed(root, false) {
        bail!("Permission denied");
    }
    Ok(())
}

pub fn response(id: i32, outcome: Result<Vec<u8>, String>) -> base::message_proto::Message {
    let mut reply = base::message_proto::SyncMutationReply::new();
    reply.id = id;
    reply.block_reuse_v1 = true;
    reply.streamed_index = true;
    match outcome {
        Ok(data) => reply.data = data.into(),
        Err(error) => reply.error = error,
    }
    let mut response = base::message_proto::FileResponse::new();
    response.set_sync_mutation_reply(reply);
    let mut message = base::message_proto::Message::new();
    message.set_file_response(response);
    message
}

pub fn execute(json: &str, peer_id: &str, peer: &mut dyn WorkspacePeer) -> String {
    let mut report = Report::default();
    let started = std::time::Instant::now();
    let result = (|| -> ResultType<()> {
        if json.len() > 32768 {
            bail!("workspace request too large");
        }
        let request: Request = serde_json::from_str(json)?;
        if request.operation == "define" {
            if request.definition.is_empty() || request.definition.len() > 64 * 1024 {
                bail!("invalid sync folder record");
            }
            peer.mutate(
                &Mutation::SyncFolderRecord {
                    record: request.definition.clone(),
                },
                &[],
            )?;
            report.defined = true;
            return Ok(());
        }
        if request.operation == "inbox_directories" {
            let root = Path::new(&request.local_root);
            let top = root
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| anyhow!("invalid folder name"))?;
            let mut directories = Vec::new();
            collect_directories(root, root, &mut directories)?;
            peer.mutate(
                &Mutation::InboxDirectories {
                    top: top.into(),
                    directories,
                },
                &[],
            )?;
            return Ok(());
        }
        if !request.operation.is_empty() && !request.operation.strip_prefix("approve:").is_some_and(|s| s.len()==64 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
            bail!("unknown workspace operation");
        }
        let root = Path::new(&request.local_root).canonicalize()?;
        let state_base = Config::path("workspace-sync");
        let state = pair_state(&state_base, peer_id, &root, &request.remote_root, request.mode)?;
        fs::create_dir_all(&state)?;
        #[cfg(windows)]
        let _lease = neardesk_update::Lease::acquire(&state.join("round.lock"))
            .map_err(|e| {
                anyhow!("acquire folder-sync lock (another round may still be finishing): {e}")
            })?;
        migrate_agreement(&state_base, &state, peer_id, &root, &request)?;
        // Cross-host coordination: only one end of a pair runs a round. The authority is
        // the lower device id; both ends compute the same key. Without a folder id (older
        // callers), there is no coordination.
        let self_id = Config::get_id();
        if !self_id.is_empty() && !peer_id.is_empty() && !request.folder_id.is_empty() {
            report.lease = lease::Pair::claim(&request.folder_id, self_id, peer_id, peer)?;
            if report.lease.is_none() {
                report.skipped = true;
                return Ok(());
            }
        }
        let outcome = run(&request, &state, peer, &mut report);
        report.history = super::history::available(&root);
        report.elapsed_ms = started.elapsed().as_millis() as u64;
        // Counts only: file names stay out of the log (privacy principle).
        match &outcome {
            Ok(()) => log::info!(
                "sync round peer={peer_id} mode={:?} sent={} received={} deleted={} conflicts={} held={} bytes={} skipped={} elapsed_ms={}",
                request.mode, report.sent, report.received, report.deleted,
                report.conflicts, report.held, report.bytes, report.skipped,
                report.elapsed_ms
            ),
            Err(error) => log::warn!(
                "sync round peer={peer_id} mode={:?} failed after {} ms: {error:#}",
                request.mode, report.elapsed_ms
            ),
        }
        if let Some(pair) = report.lease.take() {
            if let Err(error) = pair.release(peer) {
                log::warn!("release sync pair lease: {error:#}");
            }
        }
        outcome
    })();
    if let Err(e) = result {
        report.error = Some(format!("{e:#}"));
    }
    serde_json::json!(report).to_string()
}

// ===...=== replicated folder records ==================================

const MAX_FOLDER_RECORDS: usize = 1024 * 1024;
const MAX_FOLDER_RECORD: usize = 64 * 1024;

fn folder_record_path() -> PathBuf {
    Config::path("workspace-sync").join("folders.json")
}

/// Read through the file, not the process-cached local options: the connection manager
/// writes records on the remote machine and the Flutter client polls this same file.
pub fn read_sync_folders() -> String {
    read_folder_records(&folder_record_path()).unwrap_or_else(|error| {
        log::warn!("read sync folder records: {error:#}");
        // The Flutter client uses an empty reply to import pre-migration settings.
        serde_json::json!({ "error": format!("{error:#}") }).to_string()
    })
}

fn read_folder_records(path: &Path) -> ResultType<String> {
    let raw = read_raw_folder_records(path)?;
    if super::definition::repair_stored_peer_ids(&raw)?.is_none() { return Ok(raw); }
    // Another process may have edited this folder since the read. Re-read and
    // repair under the same lease as incoming definitions before publishing it.
    update_folder_records(path, |current| Ok(current.to_owned()))?;
    read_raw_folder_records(path)
}

fn read_raw_folder_records(path: &Path) -> ResultType<String> {
    use std::io::{ErrorKind, Read};
    let file = match fs::File::open(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(String::new()),
        file => file?,
    };
    let mut text = String::new();
    file.take(MAX_FOLDER_RECORDS as u64 + 1).read_to_string(&mut text)?;
    if text.len() > MAX_FOLDER_RECORDS {
        bail!("sync folder records exceed their size limit");
    }
    if text.trim().is_empty() {
        bail!("sync folder records are empty");
    }
    Ok(text)
}

/// Decide whether closing the last window should leave its scheduler running.
pub fn has_active_folders(local_id: &str) -> bool {
    configured_scheduler(local_id).unwrap_or(true)
}

pub(super) fn configured_scheduler(local_id: &str) -> ResultType<bool> {
    folder_store_scheduler_state(read_folder_records(&folder_record_path()), local_id, || {
        let first = crate::get_local_option("workspace-sync-folders-v1");
        if first.is_empty() { crate::get_local_option("workspace-folder-pairs-v1") } else { first }
    })
}

#[cfg(test)]
fn folder_store_needs_scheduler(current: ResultType<String>, local_id: &str, legacy: impl FnOnce() -> String) -> bool {
    folder_store_scheduler_state(current, local_id, legacy).unwrap_or(true)
}

fn folder_store_scheduler_state(current: ResultType<String>, local_id: &str, legacy: impl FnOnce() -> String) -> ResultType<bool> {
    let raw = current?;
    let migrated = raw.is_empty();
    let raw = if migrated { legacy() } else { raw };
    if raw.is_empty() { return Ok(false); }
    let records: Vec<serde_json::Value> = serde_json::from_str(&raw)?;
    for record in &records {
        let paused = record["paused"].as_bool() == Some(true);
        if migrated {
            if !paused { return Ok(true); }
            continue;
        }
        let (Some(owner), Some(participants)) = (record["owner"].as_str(), record["participants"].as_array())
            else { bail!("Invalid folder sync membership"); };
        if local_id.is_empty() { bail!("Waiting for local device ID"); }
        let owned = owner == local_id;
        if owned && record["pending_removals"].as_array().is_some_and(|peers| !peers.is_empty()) {
            return Ok(true);
        }
        if record["deleted"].as_bool() == Some(true) {
            // The first tombstone format has no receipts. Only its owner replays it.
            if owned && record.get("pending_removals").is_none()
                && participants.iter().any(|p| p["peer"].as_str() != Some(owner)) { return Ok(true); }
            continue;
        }
        if !paused && (owned || participants.iter().any(|p| p["peer"].as_str() == Some(local_id))) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn import_legacy_sync_folders(value: &str) -> ResultType<()> {
    import_folder_records(&folder_record_path(), value)
}

fn import_folder_records(path: &Path, value: &str) -> ResultType<()> {
    if value.len() > MAX_FOLDER_RECORDS { bail!("sync folder records exceed their size limit"); }
    update_folder_records(path, |current| {
        if !current.is_empty() { return Ok(current.to_owned()); }
        let _: Vec<serde_json::Value> = serde_json::from_str(value)?;
        Ok(super::definition::repair_stored_peer_ids(value)?.unwrap_or_else(|| value.to_owned()))
    })
}

pub fn write_sync_folders(value: &str) -> ResultType<()> {
    if value.len() > MAX_FOLDER_RECORDS {
        bail!("sync folder records exceed their size limit");
    }
    update_folder_records(&folder_record_path(), |current| merge_folder_records(current, value))
}

pub fn write_sync_folder_edit(id: &str, expected: u64, value: &str) -> ResultType<()> {
    if value.len() > MAX_FOLDER_RECORDS {
        bail!("sync folder records exceed their size limit");
    }
    update_folder_records(&folder_record_path(), |current| {
        merge_folder_edit(current, value, id, expected)
    })
}

fn merge_folder_edit(current: &str, value: &str, id: &str, expected: u64) -> ResultType<String> {
    let mut proposed: Vec<serde_json::Value> = serde_json::from_str(value)?;
    let edited = proposed.iter().position(|r| r["id"].as_str() == Some(id))
        .ok_or_else(|| anyhow!("missing edited sync folder"))?;
    // The first native write imports the full legacy preference list.
    if current.is_empty() && expected <= 1 {
        return Ok(value.to_owned());
    }
    let mut records: Vec<serde_json::Value> = serde_json::from_str(current)?;
    let existing = records.iter().position(|r| r["id"].as_str() == Some(id));
    let revision = existing.and_then(|i| records[i]["revision"].as_u64()).unwrap_or(0);
    if revision != expected {
        bail!("同步文件夹设置已更新，请重新打开后修改");
    }
    // Acknowledge or edit only the chosen folder. Sibling records may have changed
    // independently after the client read them, even at the same public revision.
    let updated = proposed.swap_remove(edited);
    match existing {
        Some(i) if updated["revision"].as_u64() == Some(expected) => {
            // A delivery receipt can only shrink the outbox at this revision.
            let confirmed = updated["pending_removals"].as_array();
            let record = records[i].as_object_mut().ok_or_else(|| anyhow!("invalid folder record"))?;
            let remaining = match record.get("pending_removals").and_then(|value| value.as_array()) {
                Some(old) => old.iter().filter(|peer| confirmed.is_some_and(|items| items.contains(peer)))
                    .cloned().collect::<Vec<_>>(),
                None => confirmed.cloned().unwrap_or_default(),
            };
            if !remaining.is_empty() || record.get("deleted").and_then(|value| value.as_bool()) == Some(true) {
                record.insert("pending_removals".into(), remaining.into());
            } else {
                record.remove("pending_removals");
            }
        }
        Some(i) => records[i] = updated,
        None => records.push(updated),
    }
    Ok(serde_json::to_string(&records)?)
}

pub(super) fn lock_record(path: &Path) -> ResultType<neardesk_update::Lease> {
    let lock_path = path.with_extension("lock");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match neardesk_update::Lease::acquire(&lock_path) {
            Ok(lease) => return Ok(lease),
            Err(error) if std::time::Instant::now() < deadline
                && error.downcast_ref::<std::io::Error>().is_some_and(|e|
                    e.kind() == std::io::ErrorKind::WouldBlock ||
                    (cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)))) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => bail!("acquire sync record lock: {error}"),
        }
    }
}

fn update_folder_records(path: &Path, merge: impl FnOnce(&str) -> ResultType<String>) -> ResultType<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // The UI and connection manager are separate processes. Keep the same lease
    // across the read, revision merge and atomic rename (including its temp file).
    let _lease = lock_record(path)?;
    let raw = read_raw_folder_records(path)?;
    let repaired = super::definition::repair_stored_peer_ids(&raw)?;
    let merged = merge(repaired.as_deref().unwrap_or(&raw))?;
    if merged == raw { return Ok(()); }
    if merged.len() > MAX_FOLDER_RECORDS {
        bail!("sync folder records exceed their size limit");
    }
    neardesk_update::atomic_write(path, merged.as_bytes()).map_err(|error| anyhow!("{error}"))?;
    Ok(())
}

/// Merge a full folder list written by the client with what is already on disk. The
/// connection manager can append a peer-pushed record between the client's read and its
/// write; without this merge that record would be lost until the next push. A higher
/// revision always wins, and records the incoming list does not know about are kept.
fn merge_folder_records(current: &str, incoming: &str) -> ResultType<String> {
    fn parse(raw: &str) -> ResultType<Vec<serde_json::Value>> {
        if raw.trim().is_empty() {
            Ok(Vec::new())
        } else {
            serde_json::from_str(raw)
                .map_err(|error| anyhow!("existing sync folder records: {error}"))
        }
    }
    let mut records = parse(current)?;
    for mut value in parse(incoming)? {
        let Some(id) = value.get("id").and_then(|item| item.as_str()) else {
            continue;
        };
        let revision = value
            .get("revision")
            .and_then(|item| item.as_u64())
            .unwrap_or(0);
        let existing = records
            .iter()
            .position(|record| record.get("id").and_then(|item| item.as_str()) == Some(id));
        match existing {
            Some(index) => {
                let record = &mut records[index];
                if record
                    .get("revision")
                    .and_then(|item| item.as_u64())
                    .unwrap_or(0)
                    <= revision
                {
                    if record["owner"] == value["owner"] {
                        for key in [super::definition::OWNER_KEY, super::definition::INITIALIZE_ON_RESUME] {
                            if let Some(local) = record.get(key) { value[key] = local.clone(); }
                        }
                    }
                    *record = value;
                }
            }
            None => records.push(value),
        }
    }
    Ok(serde_json::to_string(&records)?)
}

/// Stores one folder record received over an authenticated sync session. Records are keyed
/// by folder id; a lower revision never overwrites a higher one (a tombstone is a record
/// with `deleted: true`, so removals propagate through the same path).
pub(super) fn store_folder_record(record: &str, sender: &WorkspaceSender) -> ResultType<()> {
    if record.len() > MAX_FOLDER_RECORD {
        bail!("sync folder record exceeds its size limit");
    }
    let incoming: serde_json::Value = serde_json::from_str(record)?;
    if !crate::common::is_valid_untrusted_peer_id(&sender.peer) {
        bail!("无效的同步配置发送方");
    }
    let config = hbb_common::config::PeerConfig::load(&sender.peer);
    let pinned = config.options.get(crate::contact_access::IDENTITY).map(String::as_str);
    update_folder_records(&folder_record_path(), |current| {
        merge_received_record(current, incoming, Some((sender, pinned)))
    })
}

#[cfg(test)]
fn merge_folder_record(current: &str, incoming: serde_json::Value) -> ResultType<String> {
    merge_received_record(current, incoming, None)
}

fn merge_received_record(
    current: &str,
    mut incoming: serde_json::Value,
    origin: Option<(&WorkspaceSender, Option<&str>)>,
) -> ResultType<String> {
    if let Some(record) = incoming.as_object_mut() {
        record.remove("pending_removals");
        record.remove(super::definition::OWNER_KEY);
        record.remove(super::definition::INITIALIZE_ON_RESUME);
        // Mirror roots are meaningful only on the owner's machine. Peers never run
        // them, and dropping the field keeps untrusted paths out of the Flutter
        // record validator.
        record.remove("local_roots");
    }
    let id = incoming
        .get("id")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow!("sync folder record has no id"))?.to_owned();
    if id.is_empty() || id.len() > 512 {
        bail!("invalid sync folder id");
    }
    let revision = incoming
        .get("revision")
        .and_then(|value| value.as_u64())
        .ok_or_else(|| anyhow!("sync folder record has no revision"))?;
    let owner = incoming
        .get("owner")
        .and_then(|value| value.as_str())
        .ok_or_else(|| anyhow!("sync folder record has no owner"))?;
    if owner.is_empty() || owner.len() > 512 {
        bail!("invalid sync folder owner");
    }
    let participants = incoming
        .get("participants")
        .and_then(|value| value.as_array())
        .ok_or_else(|| anyhow!("sync folder record has no participants"))?;
    if participants.is_empty() || participants.len() > 64 {
        bail!("invalid sync folder participants");
    }
    let mut peers = HashSet::new();
    for participant in participants {
        let peer = participant
            .get("peer")
            .and_then(|value| value.as_str())
            .ok_or_else(|| anyhow!("invalid sync folder participant"))?;
        let root = participant
            .get("root")
            .and_then(|value| value.as_str())
            .ok_or_else(|| anyhow!("invalid sync folder participant directory"))?;
        // "local:" is reserved for this client's mirror pair keys. A received record
        // must never route a participant through the local-runner dispatch.
        if peer.starts_with("local:") {
            bail!("invalid sync folder participant directory");
        }
        if !peers.insert(peer) || !crate::common::is_valid_untrusted_peer_id(peer) || root.len() > super::limits::MAX_PATH_LEN || !absolute_folder_path(root) {
            bail!("invalid sync folder participant directory");
        }
    }
    if !peers.contains(owner) || revision == 0
        || incoming["name"].as_str().is_none_or(|v| v.trim().is_empty())
        || !matches!(incoming["mode"].as_str(), Some("both" | "send" | "receive"))
        || incoming["interval"].as_u64().is_none_or(|v| !(15..=86400).contains(&v))
        || !incoming["paused"].is_boolean() || !incoming["deletions"].is_boolean()
        || incoming.get("deleted").is_some_and(|v| !v.is_boolean()) {
        bail!("同步文件夹设置不完整");
    }
    let mut list: Vec<serde_json::Value> = if current.trim().is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(current)
            .map_err(|error| anyhow!("existing sync folder records: {error}"))?
    };
    let previous = list.iter().find(|r| r["id"].as_str() == Some(id.as_str()));
    if let Some((sender, pinned)) = origin {
        super::definition::authorize(previous, &incoming, sender, pinned)?;
    }
    if previous.is_some_and(|r| r["revision"].as_u64().unwrap_or(0) > revision) {
        return Ok(current.to_owned());
    }
    if let Some((sender, _)) = origin {
        super::definition::prepare(previous, &mut incoming, sender)?;
    }
    if previous == Some(&incoming) { return Ok(current.to_owned()); }
    list.retain(|value| value["id"].as_str() != Some(id.as_str()));
    list.push(incoming);
    Ok(serde_json::to_string(&list)?)
}

/// Participants live on different platforms, so a record carries Windows, Unix and UNC
/// roots. Each host checks its own path again at sync time.
fn absolute_folder_path(path: &str) -> bool {
    if Path::new(path).is_absolute() || path.starts_with('/') {
        return true;
    }
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || path.starts_with(r"\\")
        || path.starts_with("//")
}


pub(super) fn pair_state(base: &Path, peer_id: &str, canonical_root: &Path, remote_root: &str, mode: Mode) -> ResultType<PathBuf> {
    let identity = (peer_id, canonical_root, remote_root, mode);
    Ok(base.join(hex::encode(Sha256::digest(serde_json::to_vec(&identity)?))))
}

// Enabling delete propagation still needs the last agreed contents of the recipient.
fn migrate_agreement(
    base: &Path,
    state: &Path,
    peer_id: &str,
    root: &Path,
    request: &Request,
) -> ResultType<()> {
    if scan::index_exists(state, "agreed")? {
        return Ok(());
    }
    for deletions in [request.deletions, !request.deletions] {
        let old_key =
            serde_json::to_vec(&(peer_id, root, &request.remote_root, request.mode, deletions))?;
        let old = base.join(hex::encode(Sha256::digest(old_key)));
        if let Some(agreed) = scan::load_optional_index(&old, "agreed")? {
            scan::store_index(state, &agreed, "agreed")?;
            break;
        }
    }
    Ok(())
}

fn collect_directories(root: &Path, dir: &Path, dirs: &mut Vec<String>) -> ResultType<()> {
    if super::paths::is_link(&fs::symlink_metadata(dir)?) {
        bail!("linked folders cannot be dropped");
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            if dirs.len() >= super::limits::LEGACY_FILES {
                bail!("too many folders");
            }
            let path = entry.path();
            let rel = path
                .strip_prefix(root)?
                .to_str()
                .ok_or_else(|| anyhow!("invalid folder name"))?
                .replace('\\', "/");
            super::paths::validate(&rel)?;
            dirs.push(rel);
            collect_directories(root, &path, dirs)?;
        } else if entry.file_type()?.is_symlink() {
            bail!("linked files cannot be dropped");
        }
    }
    Ok(())
}

static ROOTS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
struct RootGuard(PathBuf);
impl RootGuard {
    fn acquire(root: &Path) -> ResultType<Self> {
        let root = root.canonicalize()?;
        let mut held = ROOTS.get_or_init(Default::default).lock().unwrap();
        if held
            .iter()
            .any(|other| other.starts_with(&root) || root.starts_with(other))
        {
            bail!("folder already syncing");
        }
        held.insert(root.clone());
        Ok(Self(root))
    }
}
impl Drop for RootGuard {
    fn drop(&mut self) {
        ROOTS
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .remove(&self.0);
    }
}

fn same(a: Option<&FileIndexEntry>, b: Option<&FileIndexEntry>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.size == b.size && a.blocks == b.blocks,
        _ => false,
    }
}

/// The newest mtime wins. Equal mtimes fall back to the content hash so both ends (and
/// every pair in a mesh) choose the same version instead of whoever happens to coordinate.
fn newer(local: &FileIndexEntry, remote: &FileIndexEntry) -> bool {
    local.mtime > remote.mtime
        || (local.mtime == remote.mtime && local.blocks > remote.blocks)
}

/// A root whose identity changed is not the folder the agreement was recorded for:
/// the disk was replaced or the directory was recreated. When that replica is still
/// empty, the only safe reading is "a fresh copy" — rebuild it from the other side.
/// Treating its missing files as deletions would wipe the peer's copies.
fn fresh_replica(
    previous: Option<&super::journal::Observation>,
    current: Option<&super::journal::Observation>,
    index: &FolderIndex,
) -> bool {
    previous.zip(current).is_some_and(|(previous, current)| !previous.same_root(current))
        && index.files.is_empty()
        && index.vault_dirs.is_empty()
        && index.unreadable.is_empty()
}
/// A transfer leftover older than this cannot belong to a live round.
const STALE_PARTIAL_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

fn stale_partial(meta: &fs::Metadata) -> bool {
    meta.modified()
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_none_or(|age| age > STALE_PARTIAL_AGE)
}

/// Reclaim partial files and empty staging directories left by crashes or cancellations.
/// The transfer tag is deterministic per path and content, so a stale partial would be
/// reused or overwritten anyway; without this it stays in the folder forever (the scan
/// reserves those names and never reports them).
fn remove_stale_partials(dir: &Path, depth: usize) {
    if depth > 64 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if super::paths::is_link(&meta) {
            continue;
        }
        let partial = entry
            .file_name()
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains(super::PARTIAL_SUFFIX_PREFIX);
        if meta.is_dir() {
            remove_stale_partials(&path, depth + 1);
            if partial && stale_partial(&meta) {
                let _ = fs::remove_dir(&path);
            }
        } else if partial && stale_partial(&meta) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Once per day per pair, so a large tree is not walked on every event-driven round.
fn cleanup_partials(root: &Path, state: &Path) {
    let day = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() / 86_400)
        .unwrap_or(0)
        .to_string();
    let marker = state.join("partial-cleanup");
    if fs::read_to_string(&marker).ok().as_deref() == Some(day.as_str()) {
        return;
    }
    remove_stale_partials(root, 0);
    let _ = fs::write(marker, day);
}

fn connected(peer: &dyn WorkspacePeer) -> ResultType<()> {
    if !peer.connected() {
        bail!("file connection closed; sync will rescan on retry");
    }
    Ok(())
}

impl Report {
    fn checkpoint(&mut self, peer: &mut dyn WorkspacePeer) -> ResultType<()> {
        connected(peer)?;
        if let Some(pair) = &mut self.lease {
            pair.renew(peer)?;
        }
        Ok(())
    }
}

fn scan_pair(request: &Request, peer: &mut dyn WorkspacePeer) -> ResultType<(FolderIndex, FolderIndex)> {
    let root = Path::new(&request.local_root);
    let rules = IgnoreRules::from_folder(root)?;
    let receive_remote = peer.begin_folder_index(&request.remote_root).context("request remote sync folder index")?;
    let mut local = scan::scan_while(root, &rules, &|| peer.connected()).context("scan local sync folder")?;
    let mut remote = match receive_remote {
        Some(receive) => receive(),
        None => peer.folder_index(&request.remote_root),
    }.context("scan remote sync folder")?;
    remote.validate()?;
    if let Some(observed) = &remote.observation { super::vault::filter_remote(&mut local,&observed.ignore)?; }
    super::vault::filter_remote(&mut remote,&rules)?;
    Ok((local,remote))
}

fn run(
    request: &Request,
    state: &Path,
    peer: &mut dyn WorkspacePeer,
    report: &mut Report,
) -> ResultType<()> {
    #[cfg(windows)]
    let _activity = crate::auto_update::activity::enter_operation()?;
    let root = Path::new(&request.local_root);
    if !root.is_absolute() || !root.is_dir() {
        bail!("select an existing absolute local folder");
    }
    let _root = RootGuard::acquire(root)?;
    super::history::allowed_root(root)?;
    cleanup_partials(root, state);
    connected(peer)?;
    let reuse_supported = peer
        .probe_block_reuse()
        .map_err(|e| anyhow!("peer folder-sync unavailable; update both clients: {e}"))?;
    for receipt in fs::read_dir(state)? {
        let receipt = receipt?;
        let name = receipt.file_name();
        if let Some(id) = name.to_str().and_then(|n| n.strip_prefix("vault-stage-")) {
            clear_vault_stage(request, state, peer, id)?;
        }
    }
    let source_watch = (request.mode != Mode::Receive).then(|| SourceWatch::start(root));
    let (mut mine, mut theirs) = scan_pair(request, peer)?;
    if !peer.supports_large_index() && (mine.needs_large_index() || theirs.needs_large_index()) {
        bail!("文件夹超过旧版索引容量，请更新对端 NearDesk 后重试");
    }
    let mut agreement = scan::load_index(state, "agreed")
        .context("read previous sync completion record")?;
    if request.pair_id.len()>256 { bail!("invalid sync pair ID"); }
    if !agreement.pair_id.is_empty() && agreement.pair_id != request.pair_id {
        agreement = FolderIndex::default();
    }
    // A replaced disk or a recreated directory is a different folder. If the new
    // replica is still empty, rebuild it from the other side; its missing files are
    // not deletions and must never be pushed to the peer as such.
    if fresh_replica(agreement.observation.as_ref(), mine.observation.as_ref(), &mine)
        || fresh_replica(agreement.peer_observation.as_ref(), theirs.observation.as_ref(), &theirs)
    {
        log::warn!("sync replica replaced by an empty folder; rebuilding this pair from the other side");
        agreement = FolderIndex::default();
    }
    super::lineage::reconcile(request, &mine, &theirs, &mut agreement, peer)?;
    if let Some(observed) = &mine.observation { super::vault::filter_remote(&mut agreement,&observed.ignore)?; }
    if let Some(observed) = &theirs.observation { super::vault::filter_remote(&mut agreement,&observed.ignore)?; }
    if super::names::reconcile(request,&mine,&theirs,&mut agreement,peer)? {
        (mine,theirs) = scan_pair(request,peer)?;
    }
    let mut vaults =
        super::vault::Plans::new(&mine, &theirs, &agreement, request.mode, request.deletions)?;
    let ordinary_dirs = directories::Plan::new(&mine, &theirs, &agreement, &vaults, request.mode, request.deletions);
    let mut safety = safety_plan::Safety::prepare(request, state, &mine, &theirs, &agreement, &vaults, &ordinary_dirs, peer, report)?;
    if safety.stop {
        safety.report_held(&mine, &theirs, report);
        return Ok(());
    }
    vaults.groups.retain(|g| !safety.held_vaults.contains(&g.root));
    // If removing the old file is disallowed or unproven, leave the colliding subtree in place.
    for (files, dirs) in [(&mine,&theirs),(&theirs,&mine)] {
        let Some(observed) = &dirs.observation else { continue };
        for path in files.files.keys().filter(|p| observed.objects.contains_key(*p) && !dirs.files.contains_key(*p)) {
            if safety.deletes.contains_key(path) || vaults.contains(path) { continue; }
            safety.held.insert(path.clone());
            let prefix = format!("{path}/");
            for index in [dirs, &agreement] {
                safety.held.extend(index.files.range(prefix.clone()..)
                    .take_while(|(p,_)| p.starts_with(&prefix)).map(|(p,_)| p.clone()));
            }
        }
    }
    let names: BTreeSet<_> = mine.files.keys().chain(theirs.files.keys()).collect();
    let mut names: Vec<_> = names.into_iter().collect();
    if request.deletions {
        // A renamed file can donate its data before its old path is deleted. A file
        // that has become a directory must still be removed before creating its children.
        names.sort_by_cached_key(|path| {
            let Some(local) = deletion(
                request.mode, mine.files.get(*path), theirs.files.get(*path), agreement.files.get(*path),
            ) else {
                return false;
            };
            let source = if local { &theirs } else { &mine };
            let prefix = format!("{path}/");
            !source.files.range(prefix.clone()..).next()
                .is_some_and(|(name, _)| name.starts_with(&prefix))
        });
    }
    let mut planned_bytes = vaults.groups.iter().map(|group| {
        let source = if group.push { &mine } else { &theirs };
        group.writes.iter().map(|path| source.files[path].size).sum::<u64>()
    }).sum::<u64>();
    let mut files = Vec::new();
    for path in names {
        if mine.unreadable_at(path) || theirs.unreadable_at(path)
            || vaults.contains(path) || safety.held.contains(path) {
            continue;
        }
        connected(peer)?;
        let a = mine.files.get(path);
        let b = theirs.files.get(path);
        let old = agreement.files.get(path);
        if same(a, b) {
            continue;
        }
        if safety.deletes.contains_key(path) {
            files.push((path, None));
            continue;
        }
        let push = match request.mode {
            Mode::Send => {
                if a.is_none() {
                    continue;
                }
                true
            }
            Mode::Receive => {
                if b.is_none() {
                    continue;
                }
                false
            }
            Mode::Both => match (a, b) {
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (Some(a), Some(b)) => {
                    if same(Some(a), old) {
                        false
                    } else if same(Some(b), old) {
                        true
                    } else {
                        newer(a, b)
                    }
                }
                _ => continue,
            },
        };
        let push = safety.repairs.get(path).copied().unwrap_or(push);
        let (incoming, expected) = if push { (a, b) } else { (b, a) };
        let incoming = incoming.ok_or_else(|| anyhow!("missing source observation"))?;
        let conflict = expected.is_some() && !same(expected, old) && !safety.repairs.contains_key(path);
        planned_bytes += incoming.size;
        files.push((path, Some((push, incoming, expected, conflict))));
    }
    // Preserve every delete/replace boundary (including file-to-directory changes).
    // Independent additions within a batch can land newest first, even on the first sync.
    for additions in files.split_mut(|(_, transfer)| !matches!(transfer, Some((_, _, None, false)))) {
        additions.sort_by_key(|(_, transfer)| std::cmp::Reverse(transfer.unwrap().1.mtime));
    }
    // Only a source with no writes of our own can signal a fresh arrival reliably.
    // Yield between complete, new files. Keep the old agreement until a full verification.
    let bulk_source = files.first().and_then(|(_, transfer)| {
        let push = transfer.as_ref()?.0;
        (files.len() > 1 && !vaults.groups.iter().any(|g| g.changed())
            && files.iter().all(|(path, item)| {
                matches!(item, Some((direction, _, None, false)) if *direction == push)
                    && !agreement.files.contains_key(*path)
            })).then_some(push)
    });
    if let Some(progress) = peer.transfer_progress() {
        progress.plan(planned_bytes);
    }
    let changed_files = !files.is_empty() || vaults.groups.iter().any(|group| group.changed());
    let rescan = changed_files || !ordinary_dirs.is_empty();
    let mut catalogs = (reuse_supported && changed_files).then(|| Catalogs::new(&mine, &theirs, &agreement));
    sync_vaults(
        request, state, &mine, &theirs, &agreement, &vaults.groups, &safety, catalogs.as_mut(), peer, report,
    )?;
    for (path, transfer) in files {
        report.checkpoint(peer)?;
        let Some((push, incoming, expected, conflict)) = transfer else {
            let (command, local) = &safety.deletes[path];
            let source = if *local { &request.remote_root } else { &request.local_root };
            vault_mutation(peer,*local,&Mutation::ConfirmAbsent{root:source.clone(),path:path.clone(),replacement_directory:safety.directories.get(path).copied()})?;
            vault_mutation(peer,!*local,command).with_context(||format!("归档并删除 {path}"))?;
            report.deleted += 1;
            continue;
        };
        let mut catalog = catalogs.as_mut().map(|c| c.destination(push));
        let tag = stage(
            request, path, incoming, expected, push, None, catalog.as_deref_mut(), peer, report,
        )
        .with_context(|| format!("stage sync file: {path}"))?;
        let source = if push { &mine } else { &theirs };
        publish(
            request, path, source, expected, push, conflict, tag, None, peer, report,
        )
        .with_context(|| format!("{} sync file: {path}", if push { "send" } else { "receive" }))?;
        if let Some(catalog) = catalog {
            catalog.published(path, incoming);
        }
        if bulk_source.is_some_and(|local| {
            if local { source_watch.as_ref().is_some_and(SourceWatch::changed) }
            else { peer.source_changed() }
        }) {
            safety.report_held(&mine, &theirs, report);
            report.recheck = true;
            return Ok(());
        }
    }
    report.checkpoint(peer)?;
    ordinary_dirs.apply(request, &mine, &theirs, &safety, peer)?;
    let verified = rescan.then(|| scan_pair(request, peer)).transpose()?;
    let (local, remote) = verified.as_ref().map(|(a, b)| (a, b)).unwrap_or((&mine, &theirs));
    ordinary_dirs.verify(local, remote, request.mode, &safety.held, &vaults)?;
    for (start,end) in [(&mine.observation,&local.observation),(&theirs.observation,&remote.observation)] {
        if start.as_ref().map(|s| (&s.root,&s.key)) != end.as_ref().map(|s| (&s.root,&s.key)) {
            bail!("同步期间根目录身份改变，已保留原基线");
        }
    }
    for group in &vaults.groups {
        group.verify_complete(local, remote)?;
    }
    let (mut local, mut remote) = verified.unwrap_or((mine, theirs));
    let source = if request.mode == Mode::Receive {
        &remote
    } else {
        &local
    };
    let destination = if request.mode == Mode::Receive {
        &local
    } else {
        &remote
    };
    // Recheck against the post-transfer scans; a file locked in either one is expected to
    // differ between the sides and must not fail the round as "folders changed".
    let unavailable = |path: &str| local.unreadable_at(path) || remote.unreadable_at(path);
    if source
        .files
        .iter()
        .any(|(p, e)| {
            !unavailable(p)
                && !safety.held.contains(p)
                && !same(Some(e), destination.files.get(p))
        })
        || (request.mode == Mode::Both
            && destination.files.keys().any(|p| {
                !unavailable(p)
                    && !safety.held.contains(p)
                    && !source.files.contains_key(p)
            }))
    {
        bail!("folders changed during sync; agreement retained, retry will rescan");
    }
    // Retain the last observation of every hidden descendant, including empty directories.
    // Only visit old ranges under a blocked path, never the full tree for each lock.
    safety.report_held(&local, &remote, report);
    let finish_review = safety.held.is_empty();
    let mut retained = safety.held;
    for path in local.unreadable.union(&remote.unreadable) {
        retained.insert(path.clone());
        let prefix = format!("{path}/");
        retained.extend(agreement.files.range(prefix.clone()..)
            .take_while(|(name, _)| name.starts_with(&prefix)).map(|(name, _)| name.clone()));
        for old in agreement.observation.iter().chain(&agreement.peer_observation) {
            retained.extend(old.objects.range(prefix.clone()..)
                .take_while(|(name, _)| name.starts_with(&prefix))
                .filter(|(name, _)| old.is_directory(name)).map(|(name, _)| name.clone()));
        }
    }
    // Destination-only files in one-way mode are not an agreement and must never be deleted.
    let mut agreed = FolderIndex {
        legacy_wire: false,
        skipped_directory: false,
        pair_id:request.pair_id.clone(),
        pending_missing: safety.missing,
        observation: local.observation.take(),
        peer_observation: remote.observation.take(),
        vault_dirs: local.vault_dirs.intersection(&remote.vault_dirs).cloned().collect(),
        unreadable: Default::default(),
        files: local
            .files
            .into_iter()
            .filter(|(p, e)| same(Some(e), remote.files.get(p)))
            .collect(),
    };
    for path in &retained {
        if let Some(entry) = agreement.files.get(path) { agreed.files.insert(path.clone(),entry.clone()); }
        else { agreed.files.remove(path); }
        if agreement.vault_dirs.contains(path) { agreed.vault_dirs.insert(path.clone()); }
        else { agreed.vault_dirs.remove(path); }
        for (saved,old) in [(&mut agreed.observation,&agreement.observation),(&mut agreed.peer_observation,&agreement.peer_observation)] {
            if let (Some(saved),Some(old)) = (saved,old) {
                if old.objects.contains_key(path) {
                    saved.pending_cursors.insert(path.clone(),old.pending_cursors.get(path).copied().unwrap_or(old.cursor));
                }
                let mut rel = path.as_str();
                loop {
                    if let Some(id) = old.objects.get(rel) { saved.objects.insert(rel.into(),*id); }
                    if let Some(stamp) = old.modified.get(rel) { saved.modified.insert(rel.into(),*stamp); }
                    let Some((parent,_)) = rel.rsplit_once('/') else { break }; rel = parent;
                }
            }
        }
    }
    report.checkpoint(peer)?;
    if request.mode == Mode::Both && !request.folder_id.is_empty() && peer.supports_pair_agreement() {
        super::lineage::remember(state, &agreement, &agreed)?;
        super::pair_agreement::send(peer, &request.folder_id, &request.remote_root, &request.local_root, &agreed)?;
    }
    scan::store_index(state, &agreed, "agreed").context("save sync completion record")?;
    // A new observation of an absent file needs a second healthy scan, even if no
    // further filesystem event occurs. A stationary, unconfirmable candidate can wait.
    report.recheck |= agreed.pending_missing.iter()
        .any(|(path, observed)| agreement.pending_missing.get(path) != Some(observed));
    if finish_review { safety_plan::finish(state)?; }
    Ok(())
}

fn deletion(
    mode: Mode,
    local: Option<&FileIndexEntry>,
    remote: Option<&FileIndexEntry>,
    old: Option<&FileIndexEntry>,
) -> Option<bool> {
    match (local, remote) {
        (Some(_), None) if mode != Mode::Send && same(local, old) => Some(true),
        (None, Some(_)) if mode != Mode::Receive && same(remote, old) => Some(false),
        _ => None,
    }
}

fn sync_vaults(
    request: &Request,
    state: &Path,
    mine: &FolderIndex,
    theirs: &FolderIndex,
    agreement: &FolderIndex,
    groups: &[super::vault::Plan],
    safety: &safety_plan::Safety,
    mut catalogs: Option<&mut Catalogs<'_>>,
    peer: &mut dyn WorkspacePeer,
    report: &mut Report,
) -> ResultType<()> {
    if groups.is_empty() {
        return Ok(());
    }
    for group in groups.iter().filter(|g| g.changed() && g.push) {
        let prefix = if group.root.is_empty() { String::new() } else {format!("{}/",group.root)};
        if !theirs.observation.as_ref().is_some_and(|o| o.safety_v2)
            && theirs.files.range(prefix.clone()..).next().is_some_and(|(p,_)| p.starts_with(&prefix)) {
            bail!("对端需要更新后才能验证加密库旧版本");
        }
    }
    peer.mutate(&Mutation::ProbeVault, &[])
        .context("加密库同步需要两端使用支持此功能的版本")?;
    if !groups.iter().any(|g| g.changed()) {
        return Ok(());
    }

    // The empty receipt has the staging ID in its name, so a crash cannot leave a
    // partially written ID. Recovery can remove this pair's unpublished bytes on either host.
    let id = uuid::Uuid::new_v4().simple().to_string();
    fs::File::create_new(state.join(format!("vault-stage-{id}")))?.sync_all()?;
    let mut staged = Vec::new();
    for group in groups {
        let (src, dst) = if group.push {
            (mine, theirs)
        } else {
            (theirs, mine)
        };
        let mut tags = Vec::with_capacity(group.writes.len());
        for path in &group.writes {
            tags.push(
                stage(
                    request,
                    path,
                    &src.files[path],
                    dst.files.get(path),
                    group.push,
                    Some(&id),
                    catalogs.as_deref_mut().map(|c| c.destination(group.push)),
                    peer,
                    report,
                )
                .with_context(|| format!("stage ciphertext: {path}"))?,
            );
        }
        staged.push(tags);
    }

    // Verify both observations again before publishing any staged file, including the
    // files that didn't need transferring. A per-file digest cannot establish this.
    {
        connected(peer)?;
        let (local,remote) = scan_pair(request,peer)?;
        for group in groups {
            if group.push {
                group.verify_staged(mine, &local, theirs, &remote)?;
            } else {
                group.verify_staged(theirs, &remote, mine, &local)?;
            }
            let source = if group.push {
                &request.local_root
            } else {
                &request.remote_root
            };
            for path in group.deletes.iter().chain(&group.rmdirs) {
                let check = Mutation::ConfirmAbsent {
                    root: source.clone(),
                    path: path.clone(),
                    replacement_directory: None,
                };
                vault_mutation(peer, !group.push, &check)?;
            }
        }
    }

    for (group, tags) in groups.iter().zip(staged) {
        let (src, dst, dest_root) = if group.push {
            (mine, theirs, &request.remote_root)
        } else {
            (theirs, mine, &request.local_root)
        };
        let prefix = if group.root.is_empty() { String::new() } else { format!("{}/",group.root) };
        if group.changed() && dst.files.keys().any(|p| p.starts_with(&prefix)) {
            let previous_files: Vec<_> = agreement.files.iter().filter(|(p,_)| p.starts_with(&prefix)).collect();
            let previous_dirs: Vec<_> = agreement.vault_dirs.iter().filter(|p|p.starts_with(&prefix)).collect();
            let generation = protection::digest(&(&group.root,previous_files,previous_dirs))?;
            vault_mutation(peer,group.push,&Mutation::ArchiveVault{root:dest_root.clone(),path:group.root.clone(),generation,stage:id.clone()})?;
        }
        for path in &group.mkdirs {
            vault_mutation(
                peer,
                group.push,
                &Mutation::VaultDirectory {
                    root: dest_root.clone(),
                    path: path.clone(),
                    remove: false,
                },
            )?;
        }
        for (path, tag) in group.writes.iter().zip(tags) {
            publish(
                request,
                path,
                src,
                dst.files.get(path),
                group.push,
                false,
                tag,
                Some(&id),
                peer,
                report,
            )
            .with_context(|| format!("publish ciphertext: {path}"))?;
        }
        for path in group.deletes.iter().chain(&group.rmdirs) {
            let (command, _) = safety.deletes.get(path).ok_or_else(||anyhow!("缺少密文条目删除凭据"))?;
            vault_mutation(peer,group.push,command)?;
            if group.deletes.contains(path) { report.deleted += 1; }
        }
    }
    clear_vault_stage(request, state, peer, &id)
}

fn clear_vault_stage(
    request: &Request,
    state: &Path,
    peer: &mut dyn WorkspacePeer,
    id: &str,
) -> ResultType<()> {
    for (remote, root) in [(false, &request.local_root), (true, &request.remote_root)] {
        vault_mutation(
            peer,
            remote,
            &Mutation::ClearVaultStage {
                root: root.clone(),
                stage: id.into(),
            },
        )?;
    }
    fs::remove_file(state.join(format!("vault-stage-{id}")))?;
    Ok(())
}

pub(super) fn vault_mutation(
    peer: &mut dyn WorkspacePeer,
    remote: bool,
    command: &Mutation,
) -> ResultType<()> {
    connected(peer)?;
    if remote {
        peer.mutate(command, &[])
    } else {
        super::mutation::apply(command, &[])
    }
}

fn stage(
    request: &Request,
    path: &str,
    incoming: &FileIndexEntry,
    expected: Option<&FileIndexEntry>,
    push: bool,
    vault_stage: Option<&str>,
    catalog: Option<&mut Catalog<'_>>,
    peer: &mut dyn WorkspacePeer,
    report: &mut Report,
) -> ResultType<String> {
    let tag = hex::encode(
        &Sha256::digest(serde_json::to_vec(&(
            path,
            incoming,
            &request.local_root,
            &request.remote_root,
            push,
        ))?)[..16],
    );
    let destination = if push {
        &request.remote_root
    } else {
        &request.local_root
    };
    let reuse_negotiated = catalog.is_some();
    let reused = match catalog {
        Some(catalog) => super::delta::stage_reused(
            peer, catalog, &request.local_root, &request.remote_root, path, incoming,
            expected, push, &tag, vault_stage, report.lease.as_mut(),
        )?,
        None => Vec::new(),
    };
    let total = incoming.blocks.len().max(1);
    for first in (0..total).step_by(STAGE_WINDOW) {
        report.checkpoint(peer)?;
        let range = (first..(first + STAGE_WINDOW).min(total))
            .filter(|&id| reused.get(id) != Some(&true));
        let remote_blocks: Vec<_> = range.clone().filter(|&id| {
            !push && incoming.size != 0
                && (reuse_negotiated || expected.and_then(|file| file.blocks.get(id)) != incoming.blocks.get(id))
        }).collect();
        let reads = if remote_blocks.is_empty() {
            Vec::new()
        } else {
            peer.read_stage_blocks(&request.remote_root, path, &remote_blocks)?
        };
        if reads.len() != remote_blocks.len() {
            bail!("incomplete block response: {path}");
        }
        let mut bytes = reads.iter().map(|d| d.len() as u64).sum::<u64>();
        let mut reads = remote_blocks.into_iter().zip(reads).peekable();
        let mut writes = Vec::new();
        let mut staged = 0;
        for block in range {
            connected(peer)?;
            let data = if let Some((_, data)) = reads.next_if(|(id, _)| *id == block) {
                data
            } else if incoming.size == 0 {
                Vec::new()
            } else {
                super::wire::read_wire_block(&request.local_root, path, block)?
            };
            if incoming.size != 0 && super::scan::block_hash(&data) != incoming.blocks[block] {
                bail!("source changed during sync: {path}");
            }
            staged += data.len() as u64;
            let command = Mutation::Write {
                root: destination.clone(),
                path: path.into(),
                tag: tag.clone(),
                stage: vault_stage.map(str::to_owned),
                block,
                size: incoming.size,
            };
            if push {
                bytes += data.len() as u64;
                writes.push((command, data));
            } else {
                super::mutation::apply_staged(&command, &data, &report.staging)?;
            }
        }
        if !writes.is_empty() {
            peer.write_stage_blocks(&writes)?;
        }
        if let Some(progress) = peer.transfer_progress() {
            progress.stage(staged);
        }
        report.bytes += bytes;
    }
    Ok(tag)
}

fn publish(
    request: &Request,
    path: &str,
    source: &FolderIndex,
    expected: Option<&FileIndexEntry>,
    push: bool,
    conflict: bool,
    tag: String,
    vault_stage: Option<&str>,
    peer: &mut dyn WorkspacePeer,
    report: &mut Report,
) -> ResultType<()> {
    report.checkpoint(peer)?;
    let destination = if push {
        &request.remote_root
    } else {
        &request.local_root
    };
    let command = Mutation::Commit {
        root: destination.clone(),
        path: path.into(),
        tag,
        stage: vault_stage.map(str::to_owned),
        expected: expected.cloned(),
        incoming: super::mutation::IncomingFile::from_index(source, path),
        conflict,
    };
    if push {
        peer.mutate(&command, &[])?;
        report.sent += 1;
    } else {
        super::mutation::apply_staged(&command, &[], &report.staging)?;
        report.received += 1;
    }
    if conflict {
        report.conflicts += 1;
    }
    if vault_stage.is_none() && report.landed_partials.len() < 256 {
        if let Mutation::Commit { tag, .. } = &command {
            let partial = super::apply::partial_path(Path::new(path), tag);
            report.landed_partials.push((push, partial.to_string_lossy().into_owned(), path.into()));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod tests;

#[cfg(test)]
mod folder_record_tests {
    use super::*;
    use serde_json::json;

    fn record(id: &str, revision: u64, deleted: bool) -> serde_json::Value {
        json!({
            "id": id,
            "name": "Team",
            "owner": "owner",
            "revision": revision,
            "mode": "both",
            "interval": 60,
            "paused": false,
            "deletions": false,
            "deleted": deleted,
            "participants": [
                {"peer": "owner", "root": r"C:\Team"},
                {"peer": "peer", "root": "/home/team"},
            ],
        })
    }

    #[test]
    fn edits_check_the_disk_revision_and_leave_sibling_delivery_state_untouched() {
        let first = record("f", 1, false);
        let stale_sibling = record("other", 2, false);
        let mut pending = stale_sibling.clone();
        pending["pending_removals"] = json!(["offline"]);
        let initial = json!([first, pending]).to_string();
        let proposal = json!([record("f", 2, false), stale_sibling]).to_string();
        let merged = merge_folder_edit(&initial, &proposal, "f", 1).unwrap();
        let actual: serde_json::Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(actual[0]["revision"], 2);
        assert_eq!(actual[1]["pending_removals"], json!(["offline"]));
        assert!(merge_folder_edit(&merged, &proposal, "f", 1).is_err());
        assert!(merge_folder_edit(&merged, &proposal, "f", 0).is_err());
        assert_eq!(merge_folder_edit("", &proposal, "f", 1).unwrap(), proposal);

        let mut tombstone = record("f", 3, true);
        tombstone["pending_removals"] = json!(["a", "b"]);
        let before = json!([tombstone.clone()]).to_string();
        tombstone["pending_removals"] = json!(["a"]);
        let first_ack = merge_folder_edit(&before, &json!([tombstone.clone()]).to_string(), "f", 3).unwrap();
        tombstone["pending_removals"] = json!(["b"]);
        let both = merge_folder_edit(&first_ack, &json!([tombstone]).to_string(), "f", 3).unwrap();
        let actual: serde_json::Value = serde_json::from_str(&both).unwrap();
        assert_eq!(actual[0]["pending_removals"], json!([]));
    }

    #[test]
    fn close_keeps_the_scheduler_for_recovery_and_only_the_owners_pending_removals() {
        fn resident(value: serde_json::Value, id: &str) -> bool {
            folder_store_needs_scheduler(Ok(value.to_string()), id, || panic!("native file exists"))
        }
        assert!(folder_store_needs_scheduler(Err(anyhow!("read failed")), "owner", || panic!()));
        assert!(folder_store_needs_scheduler(Ok("{bad".into()), "owner", || panic!()));
        assert!(!folder_store_needs_scheduler(Ok(String::new()), "owner", String::new));
        assert!(folder_store_needs_scheduler(Ok(String::new()), "owner", || "[{}]".into()));
        assert!(!resident(json!([]), "owner"));
        let mut folder = record("f", 2, true);
        assert!(resident(json!([folder]), "owner"));
        assert!(!resident(json!([folder]), "peer"));
        folder["pending_removals"] = json!([]);
        assert!(!resident(json!([folder]), "owner"));
        folder["pending_removals"] = json!(["offline"]);
        assert!(resident(json!([folder]), "owner"));
        assert!(!resident(json!([folder]), "peer"));
        let active = record("f", 1, false);
        assert!(resident(json!([active]), "peer"));
        assert!(resident(json!([active]), ""));
        assert!(!resident(json!([active]), "former"));
    }

    #[test]
    fn native_folder_import_repairs_numeric_display_ids_without_replacing_newer_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("folders.json");
        let mut old = record("12 345 678-folder", 7, false);
        old["owner"] = json!("12 345 678");
        old["participants"] = json!([
            {"peer":"12 345 678", "root":"/12 345 678"},
            {"peer":"laptop-42", "root":"/alias"}
        ]);
        old["name"] = json!("123 456");
        old["pending_removals"] = json!(["90 001", "007road", "12 34", "named alias"]);
        old["_owner_device_key"] = json!("saved");
        fs::write(&path, json!([old]).to_string()).unwrap();
        let repaired = read_folder_records(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), repaired);
        let rows: serde_json::Value = serde_json::from_str(&repaired).unwrap();
        let row = &rows[0];
        assert_eq!(row["owner"], "12345678");
        assert_eq!(row["id"], "12 345 678-folder");
        assert_eq!(row["name"], "123 456");
        assert_eq!(row["revision"], 7);
        assert_eq!(row["_owner_device_key"], "saved");
        assert_eq!(row["participants"], json!([
            {"peer":"12345678", "root":"/12 345 678"},
            {"peer":"laptop-42", "root":"/alias"}
        ]));
        assert_eq!(row["pending_removals"], json!(["90001", "007road", "12 34", "named alias"]));
        let obsolete = json!([record("obsolete", 1, false)]).to_string();
        import_folder_records(&path, &obsolete).unwrap();
        assert_eq!(read_folder_records(&path).unwrap(), repaired);
        let fresh = dir.path().join("new.json");
        import_folder_records(&fresh, &obsolete).unwrap();
        assert_eq!(read_folder_records(&fresh).unwrap(), obsolete);

        let ambiguity = json!([{"participants":[{"peer":"123 456","root":"/a"},
                                                {"peer":"123456","root":"/b"}]}]).to_string();
        fs::write(&path, &ambiguity).unwrap();
        assert!(read_folder_records(&path).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), ambiguity);
    }

    #[test]
    fn only_a_missing_folder_record_file_returns_an_empty_reply() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("folders.json");
        assert_eq!(read_folder_records(&path).unwrap(), "");
        for invalid in [&b"  \n"[..], &[0xff]] {
            fs::write(&path, invalid).unwrap();
            assert!(read_folder_records(&path).is_err());
            assert!(update_folder_records(&path, |_| Ok("[]".into())).is_err());
            assert_eq!(fs::read(&path).unwrap(), invalid);
        }
        fs::write(&path, "[]").unwrap();
        assert_eq!(read_folder_records(&path).unwrap(), "[]");
    }

    #[test]
    fn a_newer_record_replaces_an_older_one_and_a_stale_one_is_ignored() {
        let first = merge_folder_record("", record("f", 1, false)).unwrap();
        let second = merge_folder_record(&first, record("f", 2, false)).unwrap();
        let stale = merge_folder_record(&second, record("f", 1, true)).unwrap();
        assert_eq!(stale, second);
        let list: Vec<serde_json::Value> = serde_json::from_str(&stale).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["revision"].as_u64(), Some(2));
        assert_eq!(list[0]["deleted"].as_bool(), Some(false));
    }

    #[test]
    fn tombstones_are_records_and_both_path_styles_are_accepted() {
        let first = merge_folder_record("", record("f", 1, false)).unwrap();
        let tombstone = merge_folder_record(&first, record("f", 2, true)).unwrap();
        let list: Vec<serde_json::Value> = serde_json::from_str(&tombstone).unwrap();
        assert_eq!(list[0]["deleted"].as_bool(), Some(true));
        assert!(absolute_folder_path(r"C:\Team"));
        assert!(absolute_folder_path("/home/team"));
        assert!(absolute_folder_path(r"\\server\share"));
        assert!(!absolute_folder_path("relative/team"));
    }

    #[test]
    fn a_record_without_participants_or_with_a_relative_root_is_rejected() {
        let mut value = record("f", 1, false);
        value["participants"] = json!([]);
        assert!(merge_folder_record("", value).is_err());
        let mut value = record("f", 1, false);
        value["participants"][0]["root"] = json!("relative");
        assert!(merge_folder_record("", value).is_err());
    }

    #[test]
    fn a_peer_pushed_record_survives_a_full_client_list_write() {
        let pushed = merge_folder_record("", record("pushed", 1, false)).unwrap();
        let client = serde_json::to_string(&vec![record("owned", 3, false)]).unwrap();
        let merged: Vec<serde_json::Value> =
            serde_json::from_str(&merge_folder_records(&pushed, &client).unwrap()).unwrap();
        assert_eq!(merged.len(), 2);
        assert!(merged
            .iter()
            .any(|item| item.get("id").and_then(|id| id.as_str()) == Some("pushed")));
        assert!(merged
            .iter()
            .any(|item| item.get("id").and_then(|id| id.as_str()) == Some("owned")));
    }

    #[test]
    fn concurrent_ui_and_peer_writes_keep_both_records_and_corruption_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("folders.json");
        let (entered, waiting) = std::sync::mpsc::channel();
        let (ready, started) = std::sync::mpsc::channel();
        std::thread::scope(|threads| {
            let ui_path = &path;
            let writer = threads.spawn(move || {
                update_folder_records(ui_path, |current| {
                    entered.send(()).unwrap();
                    started.recv().unwrap();
                    std::thread::sleep(Duration::from_millis(40));
                    merge_folder_records(current, &json!([record("ui", 1, false)]).to_string())
                })
            });
            waiting.recv().unwrap();
            ready.send(()).unwrap();
            update_folder_records(&path, |current| merge_folder_record(current, record("peer", 1, false))).unwrap();
            writer.join().unwrap().unwrap();
        });
        let records: Vec<serde_json::Value> = serde_json::from_str(&read_folder_records(&path).unwrap()).unwrap();
        assert_eq!(records.iter().map(|r| r["id"].as_str().unwrap()).collect::<Vec<_>>(), ["ui", "peer"]);
        fs::write(&path, "{invalid").unwrap();
        assert!(update_folder_records(&path, |current| merge_folder_records(current, "[]")).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "{invalid");
    }

    #[test]
    fn the_higher_revision_wins_in_a_list_merge() {
        let old = serde_json::to_string(&vec![record("f", 1, false)]).unwrap();
        let new = serde_json::to_string(&vec![record("f", 2, true)]).unwrap();
        let forward: Vec<serde_json::Value> =
            serde_json::from_str(&merge_folder_records(&old, &new).unwrap()).unwrap();
        assert_eq!(forward[0]["revision"].as_u64(), Some(2));
        assert_eq!(forward[0]["deleted"].as_bool(), Some(true));
        let backward: Vec<serde_json::Value> =
            serde_json::from_str(&merge_folder_records(&new, &old).unwrap()).unwrap();
        assert_eq!(
            backward[0]["revision"].as_u64(),
            Some(2),
            "a stale list cannot undo a tombstone"
        );
    }
}
