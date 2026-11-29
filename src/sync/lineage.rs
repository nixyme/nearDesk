//! Join two former agreements through the identity of the same file on a third member.
//! This lets a laptop that was offline during a deletion reconcile on a new direct link.
use super::{
    definition::{root_for, WorkspaceSender},
    journal::{self, Object, Observation},
    protection,
    scan::{self, FolderIndex},
    workspace::{self, Mode, Mutation, WorkspacePeer},
};
use hbb_common::{anyhow::anyhow, bail, config::Config, ResultType};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Read, Write},
    path::Path,
};

const BATCH: usize = 32;
const MAX_RECEIPT: u64 = 32 * 1024;
pub(super) type History = BTreeMap<String, Vec<Evidence>>;

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Evidence {
    content: String,
    member_root: String,
    // Includes the third member ID, key, root and object generation.
    common: String,
    // Local object generations from leaf to top-level entry, excluding root.
    chain: Vec<Object>,
    modified: (u64, u32),
}

pub(super) fn directory_content() -> ResultType<String> {
    protection::digest(&"directory")
}

pub(super) fn agreed_directory(index: &FolderIndex, path: &str) -> bool {
    !index.vault_dirs.contains(path)
        && index
            .observation
            .as_ref()
            .zip(index.peer_observation.as_ref())
            .is_some_and(|(local, peer)| local.is_directory(path) && peer.is_directory(path))
}

fn evidence(index: &FolderIndex, path: &str) -> ResultType<Option<Evidence>> {
    let (Some(mine), Some(other)) = (&index.observation, &index.peer_observation) else {
        return Ok(None);
    };
    let (content, modified) = if let Some(file) = index.files.get(path) {
        let Some(stamp) = mine.modified.get(path) else {
            return Ok(None);
        };
        (protection::digest(&(file.size, &file.blocks))?, *stamp)
    } else if agreed_directory(index, path) {
        (directory_content()?, (0, 0))
    } else {
        return Ok(None);
    };
    let (Some(chain), Some(common)) = (journal::edges(mine, path), other.objects.get(path)) else {
        return Ok(None);
    };
    Ok(Some(Evidence {
        content,
        member_root: protection::digest(&(&mine.key, mine.root))?,
        common: protection::digest(&(&index.pair_id, &other.key, other.root, common))?,
        chain: chain.into_iter().map(|edge| edge.file).collect(),
        modified,
    }))
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    pair: String,
    path: String,
    evidence: Evidence,
}

fn receipt_path(dir: &Path, pair: &str, path: &str) -> ResultType<std::path::PathBuf> {
    let key = protection::digest(&(pair, path))?;
    Ok(dir.join(&key[..2]).join(&key[2..]))
}

pub(super) fn retain_removed(state: &Path, agreed: &FolderIndex) -> ResultType<()> {
    if let Some(old) = scan::load_optional_index(state, "agreed")? {
        remember(state, &old, agreed)?;
    }
    Ok(())
}

pub(super) fn remember(state: &Path, old: &FolderIndex, next: &FolderIndex) -> ResultType<()> {
    if old.pair_id.is_empty() || old.pair_id != next.pair_id {
        return Ok(());
    }
    let (Some(a), Some(b)) = (&next.observation, &next.peer_observation) else {
        return Ok(());
    };
    let Some(previous) = old.observation.as_ref().filter(|o| o.same_root(a)) else {
        return Ok(());
    };
    if !old
        .peer_observation
        .as_ref()
        .is_some_and(|o| o.same_root(b))
    {
        return Ok(());
    }
    let history = state.join("removed-generations");
    for path in previous.objects.keys().filter(|p| {
        !a.objects.contains_key(*p)
            && !b.objects.contains_key(*p)
            && !next.files.contains_key(*p)
            && !next.unreadable.contains(*p)
    }) {
        let Some(evidence) = evidence(old, path)? else {
            continue;
        };
        let dest = receipt_path(&history, &next.pair_id, path)?;
        let dir = dest
            .parent()
            .ok_or_else(|| anyhow!("invalid receipt path"))?;
        fs::create_dir_all(dir)?;
        let temp = dir.join(format!(".tmp-{}", uuid::Uuid::new_v4()));
        let mut file = fs::File::create_new(&temp)?;
        let result = (|| -> ResultType<()> {
            let receipt = Receipt {
                pair: next.pair_id.clone(),
                path: path.clone(),
                evidence,
            };
            file.write_all(&serde_json::to_vec(&receipt)?)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, dest)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result?;
    }
    Ok(())
}

fn retained(dir: &Path, pair: &str, path: &str) -> ResultType<Option<Evidence>> {
    let file = match fs::File::open(receipt_path(dir, pair, path)?) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let mut buf = Vec::new();
    file.take(MAX_RECEIPT + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_RECEIPT {
        bail!("同步历史记录过大");
    }
    let row: Receipt = serde_json::from_slice(&buf)?;
    if row.pair != pair || row.path != path {
        bail!("同步历史记录与路径不符");
    }
    Ok(Some(row.evidence))
}

fn has_history(base: &Path, r: &Value, me: &str, other: &str, root: &Path) -> ResultType<bool> {
    let canonical = root.canonicalize()?;
    for member in r["participants"]
        .as_array()
        .ok_or_else(|| anyhow!("无效的同步参与者"))?
    {
        let (Some(id), Some(remote)) = (member["peer"].as_str(), member["root"].as_str()) else {
            continue;
        };
        if id == me || id == other {
            continue;
        }
        let state = workspace::pair_state(base, id, &canonical, remote, Mode::Both)?;
        if scan::index_path(&state, "agreed").try_exists()? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn lookup(
    base: &Path,
    record: &Value,
    me: &str,
    other: &str,
    root: &Path,
    paths: &[(String, String)],
) -> ResultType<History> {
    let mut result = History::new();
    let members = record["participants"]
        .as_array()
        .ok_or_else(|| anyhow!("无效的同步参与者"))?;
    let folder = record["id"]
        .as_str()
        .ok_or_else(|| anyhow!("缺少同步文件夹标识"))?;
    let canonical = root.canonicalize()?;
    for member in members {
        let id = member["peer"]
            .as_str()
            .ok_or_else(|| anyhow!("缺少同步设备标识"))?;
        if id == me || id == other {
            continue;
        }
        let remote = member["root"]
            .as_str()
            .ok_or_else(|| anyhow!("缺少参与者同步目录"))?;
        let state = workspace::pair_state(base, id, &canonical, remote, Mode::Both)?;
        let Some(index) = scan::load_optional_index(&state, "agreed")? else {
            continue;
        };
        let pair = format!("{folder}/{id}");
        if index.pair_id != pair {
            continue;
        }
        let history = state.join("removed-generations");
        let has_history = history.try_exists()?;
        for (path, content) in paths {
            let found = if index.files.contains_key(path) || agreed_directory(&index, path) {
                evidence(&index, path)?
            } else if has_history {
                retained(&history, &pair, path)?
            } else {
                None
            };
            if let Some(e) = found.filter(|e| &e.content == content) {
                result.entry(path.clone()).or_default().push(e);
            }
        }
    }
    Ok(result)
}

fn compatible(e: &Evidence, root_id: &str, path: &str, now: &FolderIndex) -> bool {
    let Some(obs) = &now.observation else {
        return false;
    };
    if e.member_root != root_id || e.chain.len() != path.split('/').count() {
        return false;
    }
    let mut name = path;
    for id in &e.chain {
        if id.0 != obs.root.0 || obs.objects.get(name).is_some_and(|seen| seen != id) {
            return false;
        }
        if let Some((parent, _)) = name.rsplit_once('/') {
            name = parent;
        }
    }
    true
}

fn include(
    obs: &mut Option<Observation>,
    current: &Observation,
    path: &str,
    e: &Evidence,
    directory: bool,
) {
    let old = obs.get_or_insert_with(|| Observation {
        root: current.root,
        key: current.key.clone(),
        cursor: None,
        objects: Default::default(),
        pending_cursors: Default::default(),
        safety_v2: true,
        sync_directories: current.sync_directories,
        local_children: Default::default(),
        ignore: Default::default(),
        modified: Default::default(),
    });
    let mut name = path;
    for object in &e.chain {
        old.objects.insert(name.into(), *object);
        let Some((parent, _)) = name.rsplit_once('/') else {
            break;
        };
        name = parent;
    }
    if !directory {
        old.modified.insert(path.into(), e.modified);
    }
    old.pending_cursors.insert(path.into(), None);
}

pub(super) fn seed(
    agreed: &mut FolderIndex,
    mine: &FolderIndex,
    theirs: &FolderIndex,
    local: &History,
    remote: &History,
) -> ResultType<()> {
    let (Some(a), Some(b)) = (&mine.observation, &theirs.observation) else {
        return Ok(());
    };
    if agreed.observation.as_ref().is_some_and(|o| !o.same_root(a))
        || agreed
            .peer_observation
            .as_ref()
            .is_some_and(|o| !o.same_root(b))
    {
        return Ok(());
    }
    let local_root = protection::digest(&(&a.key, a.root))?;
    let remote_root = protection::digest(&(&b.key, b.root))?;
    let dirs_enabled = a.sync_directories
        && b.sync_directories
        && agreed
            .observation
            .as_ref()
            .is_none_or(|o| o.sync_directories)
        && agreed
            .peer_observation
            .as_ref()
            .is_none_or(|o| o.sync_directories);
    let directory_digest = directory_content()?;
    for (path, others) in remote {
        if agreed.files.contains_key(path)
            || agreed_directory(agreed, path)
            || mine.unreadable.contains(path)
            || theirs.unreadable.contains(path)
        {
            continue;
        }
        let index = match (a.objects.contains_key(path), b.objects.contains_key(path)) {
            (true, false) => mine,
            (false, true) => theirs,
            _ => continue,
        };
        let entry = index.files.get(path);
        let digest = if let Some(file) = entry {
            protection::digest(&(file.size, &file.blocks))?
        } else if dirs_enabled
            && !index.vault_dirs.contains(path)
            && index
                .observation
                .as_ref()
                .is_some_and(|o| o.is_directory(path))
        {
            directory_digest.clone()
        } else {
            continue;
        };
        let Some(candidates) = local.get(path) else {
            continue;
        };
        for l in candidates
            .iter()
            .filter(|e| e.content == digest && compatible(e, &local_root, path, mine))
        {
            if let Some(r) = others.iter().find(|r| {
                r.common == l.common
                    && r.content == digest
                    && compatible(r, &remote_root, path, theirs)
            }) {
                // Paths under independently replaced parents cannot share one baseline.
                let chain_matches = |obs: &Option<Observation>, evidence: &Evidence| {
                    let mut ancestors = Path::new(path).ancestors();
                    evidence.chain.iter().all(|id| {
                        ancestors
                            .next()
                            .and_then(Path::to_str)
                            .and_then(|p| obs.as_ref()?.objects.get(p))
                            .is_none_or(|seen| seen == id)
                    })
                };
                if !chain_matches(&agreed.observation, l)
                    || !chain_matches(&agreed.peer_observation, r)
                {
                    continue;
                }
                include(&mut agreed.observation, a, path, l, entry.is_none());
                include(&mut agreed.peer_observation, b, path, r, entry.is_none());
                if let Some(file) = entry {
                    agreed.files.insert(path.clone(), file.clone());
                }
                break;
            }
        }
    }
    Ok(())
}

fn record(raw: &str, folder: &str) -> ResultType<Option<Value>> {
    if raw.is_empty() {
        return Ok(None);
    }
    Ok(serde_json::from_str::<Vec<Value>>(raw)?
        .into_iter()
        .find(|r| {
            r["id"] == folder
                && r["mode"] == "both"
                && r["deletions"] == true
                && r["paused"] != true
                && r["deleted"] != true
        }))
}

pub(super) fn receive(
    sender: &WorkspaceSender,
    folder: &str,
    root: &str,
    peer_root: &str,
    paths: &[(String, String)],
) -> ResultType<Vec<u8>> {
    if paths.len() > BATCH {
        bail!("同步历史请求过大");
    }
    for (path, content) in paths {
        super::paths::validate(path)?;
        if content.len() != 64 || !content.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("无效的文件摘要");
        }
    }
    let base = Config::path("workspace-sync");
    let records = workspace::read_sync_folders();
    super::pair_agreement::registered_state(&base, &records, sender, folder, root, peer_root)?;
    let r = record(&records, folder)?.ok_or_else(|| anyhow!("同步文件夹设置已改变"))?;
    if paths.is_empty() {
        return Ok(vec![u8::from(has_history(
            &base,
            &r,
            &sender.recipient,
            &sender.peer,
            Path::new(root),
        )?)]);
    }
    Ok(serde_json::to_vec(&lookup(
        &base,
        &r,
        &sender.recipient,
        &sender.peer,
        Path::new(root),
        paths,
    )?)?)
}

pub(super) fn reconcile(
    request: &workspace::Request,
    mine: &FolderIndex,
    theirs: &FolderIndex,
    agreed: &mut FolderIndex,
    peer: &mut dyn WorkspacePeer,
) -> ResultType<()> {
    if !request.deletions
        || request.mode != Mode::Both
        || request.folder_id.is_empty()
        || !peer.supports_pair_agreement()
    {
        return Ok(());
    }
    let Some(other) = request
        .pair_id
        .strip_prefix(&request.folder_id)
        .and_then(|s| s.strip_prefix('/'))
    else {
        return Ok(());
    };
    let has_new = |present: &FolderIndex, absent: &FolderIndex| {
        present
            .files
            .keys()
            .any(|p| !agreed.files.contains_key(p) && !absent.files.contains_key(p))
            || present
                .observation
                .as_ref()
                .zip(absent.observation.as_ref())
                .is_some_and(|(a, b)| {
                    a.sync_directories
                        && b.sync_directories
                        && a.objects.keys().any(|p| {
                            a.is_directory(p)
                                && !b.objects.contains_key(p)
                                && !agreed_directory(agreed, p)
                        })
                })
    };
    if !has_new(mine, theirs) && !has_new(theirs, mine) {
        return Ok(());
    }
    let me = Config::get_id();
    let Some(r) = record(&workspace::read_sync_folders(), &request.folder_id)? else {
        return Ok(());
    };
    if root_for(&r, &me) != Some(&request.local_root)
        || root_for(&r, other) != Some(&request.remote_root)
    {
        return Ok(());
    }
    let base = Config::path("workspace-sync");
    let root = Path::new(&request.local_root);
    if !has_history(&base, &r, &me, other, root)? {
        return Ok(());
    }
    let query = |paths| Mutation::PairHistory {
        folder: request.folder_id.clone(),
        root: request.remote_root.clone(),
        peer_root: request.local_root.clone(),
        paths,
    };
    // A newly added computer has no third-party history. One small probe avoids work
    // proportional to the size of the initial download on both computers.
    match peer.delta_reply(&query(Vec::new()))?.as_slice() {
        [0] => return Ok(()),
        [1] => (),
        _ => bail!("无效的同步历史应答"),
    }
    let mut paths = Vec::new();
    let directory = directory_content()?;
    let vaults: std::collections::BTreeSet<_> = [mine, theirs, &*agreed]
        .into_iter()
        .flat_map(super::vault::repository_roots)
        .collect();
    let protected = |path: &str| {
        vaults.contains("")
            || vaults.contains(path)
            || path
                .match_indices('/')
                .any(|(i, _)| vaults.contains(&path[..i]))
    };
    for (source, destination) in [(mine, theirs), (theirs, mine)] {
        for (path, entry) in &source.files {
            if !agreed.files.contains_key(path)
                && !destination.files.contains_key(path)
                && !destination.unreadable.contains(path)
                && !protected(path)
            {
                paths.push((
                    path.clone(),
                    protection::digest(&(entry.size, &entry.blocks))?,
                ));
            }
        }
        if let (Some(a), Some(b)) = (&source.observation, &destination.observation) {
            if a.sync_directories && b.sync_directories {
                for path in a.objects.keys().filter(|p| {
                    a.is_directory(p)
                        && !b.objects.contains_key(*p)
                        && !agreed_directory(agreed, p)
                        && !destination.unreadable.contains(*p)
                        && !protected(p)
                }) {
                    paths.push((path.clone(), directory.clone()));
                }
            }
        }
    }
    if paths.is_empty() {
        return Ok(());
    }
    let local = lookup(&base, &r, &me, other, root, &paths)?;
    paths.retain(|(path, _)| local.contains_key(path));
    for batch in paths.chunks(BATCH) {
        let command = query(batch.to_vec());
        let raw = peer.delta_reply(&command)?;
        let remaining: History = serde_json::from_slice(&raw)?;
        if remaining.iter().any(|(path, rows)| {
            rows.len() > 64 || !batch.iter().any(|(asked, _)| asked == path)
        }) {
            bail!("同步历史应答与请求不符");
        }
        seed(agreed, mine, theirs, &local, &remaining)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "lineage_tests.rs"]
mod tests;
