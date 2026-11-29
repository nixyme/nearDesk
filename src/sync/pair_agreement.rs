//! Mirror a completed two-way round in the receiver's own pair state. The local copy
//! of the last served scan checks physical identities without hashing the tree a third time.
use super::{
    definition::{root_for, WorkspaceSender},
    scan::{self, FolderIndex},
    workspace::{self, Mode, Mutation, WorkspacePeer},
};
use hbb_common::{
    anyhow::anyhow,
    bail,
    config::{Config, PeerConfig},
    ResultType,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

pub(super) const CAPABILITY: &[u8] = b"pair-agreement-v1";
const MAX: usize = super::limits::MAX_SNAPSHOT_BYTES as usize;

// Several peers may scan one folder concurrently. Keep just the most recent response;
// if it has expired or was evicted the receiver can always verify against a fresh scan.
static LAST_SCAN: OnceLock<Mutex<Option<(String, Instant, FolderIndex)>>> = OnceLock::new();

pub(super) fn remember_scan(root: String, index: FolderIndex) {
    let timestamp = Instant::now();
    *LAST_SCAN.get_or_init(Default::default).lock().unwrap() = Some((root, timestamp, index));
    hbb_common::tokio::spawn(async move {
        hbb_common::tokio::time::sleep(Duration::from_secs(120)).await;
        let mut last = LAST_SCAN.get().unwrap().lock().unwrap();
        if last.as_ref().is_some_and(|(_, when, _)| *when == timestamp) {
            *last = None;
        }
    });
}

fn checked_scan(root: &str, observed: &super::journal::Observation) -> ResultType<FolderIndex> {
    let mut cache = LAST_SCAN.get_or_init(Default::default).lock().unwrap();
    if cache.as_ref().is_some_and(|(path, _, index)| {
        path == root
            && index
                .observation
                .as_ref()
                .is_some_and(|obs| obs.same_root(observed) && obs.cursor == observed.cursor)
    }) {
        return Ok(cache.take().unwrap().2);
    }
    drop(cache);
    super::wire::scan_wire_index(root)
}

pub(super) fn send(
    peer: &mut dyn WorkspacePeer,
    folder: &str,
    root: &str,
    peer_root: &str,
    agreed: &FolderIndex,
) -> ResultType<()> {
    let check = Mutation::PairAgreementKnown {
        folder: folder.into(),
        root: root.into(),
        peer_root: peer_root.into(),
        fingerprint: fingerprint(agreed, true)?,
    };
    if peer.has_pair_agreement(&check)? {
        return Ok(());
    }
    let mut raw = Vec::new();
    serde_json::to_writer(super::limits::SnapshotWriter::new(&mut raw), agreed)?;
    let bytes = hbb_common::compress::compress(&raw);
    if bytes.is_empty() || bytes.len() > MAX {
        bail!("无法压缩同步确认记录");
    }
    let digest = hex::encode(Sha256::digest(&bytes));
    for (i, chunk) in bytes.chunks(super::BLOCK_SIZE).enumerate() {
        peer.mutate(
            &Mutation::PairAgreement {
                folder: folder.into(),
                root: root.into(),
                peer_root: peer_root.into(),
                digest: digest.clone(),
                offset: i * super::BLOCK_SIZE,
                total: bytes.len(),
            },
            chunk,
        )?;
    }
    Ok(())
}

// The journal cursor progresses with unrelated filesystem activity. An otherwise unchanged
// agreement remains valid; an expired cursor already falls back to a second healthy scan.
fn fingerprint(index: &FolderIndex, reverse: bool) -> ResultType<String> {
    let mut hasher = Sha256::new();
    serde_json::to_writer(&mut hasher, &(&index.pending_missing, &index.vault_dirs))?;
    for (path, entry) in &index.files {
        serde_json::to_writer(&mut hasher, &(path, entry.size, &entry.blocks))?;
    }
    let obs = if reverse {
        [&index.peer_observation, &index.observation]
    } else {
        [&index.observation, &index.peer_observation]
    };
    for obs in obs {
        serde_json::to_writer(
            &mut hasher,
            &obs.as_ref().map(|s| {
                (
                    &s.key,
                    s.root,
                    &s.objects,
                    &s.modified,
                    &s.pending_cursors,
                    s.safety_v2,
                    s.sync_directories,
                    &s.local_children,
                    &s.ignore,
                )
            }),
        )?;
    }
    Ok(hex::encode(hasher.finalize()))
}

pub(super) fn known(
    sender: &WorkspaceSender,
    folder: &str,
    root: &str,
    peer_root: &str,
    candidate: &str,
) -> ResultType<Vec<u8>> {
    if candidate.len() != 64 || !candidate.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("无效的同步确认摘要");
    }
    let state = registered_state(
        &Config::path("workspace-sync"),
        &workspace::read_sync_folders(),
        sender,
        folder,
        root,
        peer_root,
    )?;
    known_at(&state, sender, folder, candidate)
}

pub(super) fn known_at(
    state: &Path,
    sender: &WorkspaceSender,
    folder: &str,
    candidate: &str,
) -> ResultType<Vec<u8>> {
    let result = match scan::load_optional_index(state, "agreed")? {
        Some(old) if old.pair_id == format!("{folder}/{}", sender.peer) => {
            fingerprint(&old, false)? == candidate
        }
        _ => false,
    };
    Ok(vec![u8::from(result)])
}

pub(super) fn registered_state(
    base: &Path,
    records: &str,
    sender: &WorkspaceSender,
    folder: &str,
    root: &str,
    peer_root: &str,
) -> ResultType<PathBuf> {
    if !crate::common::is_valid_untrusted_peer_id(&sender.peer)
        || sender.peer == sender.recipient
        || folder.is_empty()
    {
        bail!("无效的同步确认记录身份");
    }
    let records: Vec<serde_json::Value> = serde_json::from_str(records)?;
    let record = records
        .iter()
        .find(|r| r["id"].as_str() == Some(folder))
        .ok_or_else(|| anyhow!("此电脑尚未收到同步文件夹配置"))?;
    if record["mode"] != "both"
        || record["paused"] == true
        || record["deleted"] == true
        || root_for(record, &sender.peer) != Some(peer_root)
        || root_for(record, &sender.recipient) != Some(root)
    {
        bail!("同步确认记录与本机参与者或目录设置不符");
    }
    let config = PeerConfig::load(&sender.peer);
    let owner_key = (record["owner"].as_str() == Some(sender.peer.as_str()))
        .then(|| record[super::definition::OWNER_KEY].as_str()).flatten();
    for key in config.options.get(crate::contact_access::IDENTITY).map(String::as_str)
        .into_iter().chain(owner_key).filter(|key| !key.is_empty()) {
        if sender.verified_key.as_deref() != Some(key) {
            bail!("同步设备身份不符");
        }
    }
    let canonical = Path::new(root).canonicalize()?;
    super::history::allowed_root(&canonical)?;
    workspace::pair_state(base, &sender.peer, &canonical, peer_root, Mode::Both)
}

pub(super) fn receive(
    sender: &WorkspaceSender,
    folder: &str,
    root: &str,
    peer_root: &str,
    digest: &str,
    offset: usize,
    total: usize,
    data: &[u8],
) -> ResultType<()> {
    let base = Config::path("workspace-sync");
    let state = registered_state(
        &base,
        &workspace::read_sync_folders(),
        sender,
        folder,
        root,
        peer_root,
    )?;
    receive_at(&state, sender, folder, root, digest, offset, total, data)
}

pub(super) fn receive_at(
    state: &Path,
    sender: &WorkspaceSender,
    folder: &str,
    root: &str,
    digest: &str,
    offset: usize,
    total: usize,
    data: &[u8],
) -> ResultType<()> {
    if !(1..=MAX).contains(&total)
        || offset >= total
        || offset % super::BLOCK_SIZE != 0
        || data.len() != (total - offset).min(super::BLOCK_SIZE)
        || digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        bail!("无效的同步确认数据块");
    }
    fs::create_dir_all(&state)?;
    // One bounded temporary file per configured pair. A reconnect restarts at byte zero.
    // Serialize requests from CMs as well as from other sessions in this process.
    static WRITES: Mutex<()> = Mutex::new(());
    let _guard = WRITES.lock().unwrap();
    #[cfg(windows)]
    let _lease =
        neardesk_update::Lease::acquire(&state.join("mirror.lock")).map_err(|e| anyhow!("{e}"))?;
    let pending = state.join("agreement.partial");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(offset == 0)
        .truncate(offset == 0)
        .append(offset != 0)
        .open(&pending)?;
    if file.metadata()?.len() != offset as u64 {
        bail!("同步确认数据块次序不符");
    }
    file.write_all(data)?;
    drop(file);
    if offset + data.len() != total {
        return Ok(());
    }
    let mut bytes = Vec::new();
    fs::File::open(&pending)?
        .take(total as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() != total || hex::encode(Sha256::digest(&bytes)) != digest {
        bail!("同步确认记录校验失败");
    }
    let raw = hbb_common::compress::decompress_with_limit(&bytes, MAX)?;
    let proposed: FolderIndex = serde_json::from_slice(&raw)?;
    let local = checked_scan(
        root,
        proposed
            .peer_observation
            .as_ref()
            .ok_or_else(|| anyhow!("缺少本机目录观察记录"))?,
    )?;
    #[cfg(windows)]
    let _round =
        neardesk_update::Lease::acquire(&state.join("round.lock")).map_err(|e| anyhow!("{e}"))?;
    store(&state, sender, folder, proposed, &local)?;
    let _ = fs::remove_file(pending);
    Ok(())
}

fn store(
    state: &Path,
    sender: &WorkspaceSender,
    folder: &str,
    mut next: FolderIndex,
    local: &FolderIndex,
) -> ResultType<()> {
    next.validate()?;
    if next.pair_id != format!("{folder}/{}", sender.recipient) {
        bail!("同步确认记录配对不符");
    }
    std::mem::swap(&mut next.observation, &mut next.peer_observation);
    next.pair_id = format!("{folder}/{}", sender.peer);
    let mine = next
        .observation
        .as_ref()
        .ok_or_else(|| anyhow!("缺少本机目录身份"))?;
    let peer_key = next.peer_observation.as_ref().map(|obs| &obs.key);
    if sender
        .verified_key
        .as_ref()
        .is_some_and(|key| Some(key) != peer_key)
    {
        bail!("同步确认设备签名身份不符");
    }
    let fresh = local
        .observation
        .as_ref()
        .filter(|obs| obs.same_root(mine))
        .ok_or_else(|| anyhow!("本机同步目录身份已改变"))?;
    let previous = scan::load_optional_index(state, "agreed")?.filter(|old| {
        old.pair_id == next.pair_id
            && old
                .observation
                .as_ref()
                .is_some_and(|obs| obs.same_root(mine))
    });
    let old_obs = previous.as_ref().and_then(|old| old.observation.as_ref());
    let matches_object = |path: &str, obs: &super::journal::Observation| {
        mine.objects.get(path) == obs.objects.get(path)
            && mine.modified.get(path) == obs.modified.get(path)
    };
    // A first AC round can inherit an old, now absent file through AB and BC. If
    // this endpoint has no prior AC record, it can defer this provisional mirror.
    // The initiator still saves its observation and performs the required recheck.
    let provisional = |path: &str| {
        next.pending_missing.contains_key(path)
            || next
                .pending_missing
                .range(format!("{path}/")..)
                .next()
                .is_some_and(|(p, _)| p.starts_with(&format!("{path}/")))
    };
    let mut defer = false;
    for path in mine.objects.keys() {
        if !matches_object(path, fresh) && !old_obs.is_some_and(|old| matches_object(path, old)) {
            if provisional(path) {
                defer = true;
            } else {
                bail!("同步确认记录与本机文件身份不符");
            }
        }
    }
    for (path, entry) in &next.files {
        let matches = |index: &FolderIndex| {
            index.observation.as_ref().is_some_and(|obs| {
                obs.objects.contains_key(path)
                    && matches_object(path, obs)
                    && index
                        .files
                        .get(path)
                        .is_some_and(|e| e.size == entry.size && e.blocks == entry.blocks)
            })
        };
        if !matches(local) && !previous.as_ref().is_some_and(matches) {
            if provisional(path) {
                defer = true;
            } else {
                bail!("同步确认记录与本机文件内容不符");
            }
        }
    }
    for path in &next.vault_dirs {
        if !local.vault_dirs.contains(path)
            && !previous
                .as_ref()
                .is_some_and(|old| old.vault_dirs.contains(path))
        {
            bail!("同步确认记录与本机目录不符");
        }
    }
    if defer {
        return Ok(());
    }
    super::lineage::retain_removed(state, &next)?;
    scan::store_index(state, &next, "agreed")?;
    Ok(())
}
