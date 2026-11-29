//! Conditional writes for the authenticated file workspace channel.
use super::{apply, blocks, ignore::IgnoreRules, scan::FileIndexEntry};
use hbb_common::{anyhow::anyhow, bail, ResultType};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, UNIX_EPOCH},
};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Mutation {
    BindProtection { root: String, binding: super::protection::Binding, source: bool },
    Witness { root: String, from: Option<super::journal::Cursor>, candidates: Vec<super::protection::Candidate>, approved: bool },
    ProtectedDelete {
        root: String, proof: super::protection::Tombstone, expected: FileIndexEntry, directory: bool, vault: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        keep_parents: bool,
    },
    SyncDirectories { root: String, root_id: super::journal::Object, entries: Vec<(String, Option<super::journal::Object>)> },
    ArchiveVault { root: String, path: String, generation: String, stage: String },
    RenameCase { root: String, from: String, to: String, root_id: super::journal::Object, expected: super::journal::Object },
    Probe,
    ProbeVault,
    ChunkSignatures {
        root: String,
        path: String,
        size: u64,
    },
    CopyBlocks {
        root: String,
        path: String,
        tag: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
        size: u64,
        #[serde(deserialize_with = "super::delta::decode_copies")]
        copies: Vec<super::delta::CopyBlock>,
    },
    ClearVaultStage {
        root: String,
        stage: String,
    },
    VaultDirectory {
        root: String,
        path: String,
        remove: bool,
    },
    VaultDelete {
        root: String,
        path: String,
        expected: FileIndexEntry,
    },
    ConfirmAbsent {
        root: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replacement_directory: Option<super::journal::Object>,
    },
    Write {
        root: String,
        path: String,
        tag: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
        block: usize,
        size: u64,
    },
    Commit {
        root: String,
        path: String,
        tag: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
        expected: Option<FileIndexEntry>,
        incoming: FileIndexEntry,
        conflict: bool,
    },
    Delete {
        root: String,
        path: String,
        expected: FileIndexEntry,
    },
    InboxDirectories {
        top: String,
        directories: Vec<String>,
    },
    SyncFolderRecord {
        record: String,
    },
    PairAgreementKnown { folder: String, root: String, peer_root: String, fingerprint: String },
    PairHistory { folder: String, root: String, peer_root: String, paths: Vec<(String, String)> },
    PairAgreement { folder: String, root: String, peer_root: String, digest: String, offset: usize, total: usize },
    SyncPairLease {
        key: String,
        holder: String,
        ttl_ms: u64,
        release: bool,
    },
}

static MUTATIONS: Mutex<()> = Mutex::new(());

pub fn receive(command: &str, data: &[u8], sender: Option<&super::workspace::WorkspaceSender>) -> ResultType<Vec<u8>> {
    if command.len() > super::limits::MAX_SNAPSHOT_BYTES as usize || data.len() > super::BLOCK_SIZE
    {
        bail!("workspace request exceeds limits");
    }
    let command: Mutation = serde_json::from_str(command)?;
    if let Mutation::PairAgreementKnown { folder, root, peer_root, fingerprint } = &command {
        if !data.is_empty() { bail!("unexpected workspace payload"); }
        return super::pair_agreement::known(sender.ok_or_else(|| anyhow!("同步确认记录缺少文件会话身份"))?, folder, root, peer_root, fingerprint);
    }
    if let Mutation::PairHistory { folder, root, peer_root, paths } = &command {
        if !data.is_empty() { bail!("unexpected sync history payload"); }
        let sender = sender.ok_or_else(|| anyhow!("同步历史需要已认证的文件会话"))?;
        return super::lineage::receive(sender, folder, root, peer_root, paths);
    }
    if let Mutation::PairAgreement { folder, root, peer_root, digest, offset, total } = &command {
        let sender = sender.ok_or_else(|| anyhow!("同步确认记录缺少文件会话身份"))?;
        return super::pair_agreement::receive(sender, folder, root, peer_root, digest, *offset, *total, data).map(|_| Vec::new());
    }
    if let Mutation::SyncFolderRecord { record } = &command {
        let sender = sender.ok_or_else(|| anyhow!("同步配置缺少文件会话身份，请重新连接"))?;
        if !data.is_empty() { bail!("unexpected workspace payload"); }
        #[cfg(windows)]
        let _activity = crate::auto_update::activity::enter_operation()?;
        super::workspace::store_folder_record(record, sender)?;
        return Ok(Vec::new());
    }
    if let (Some(sender), Mutation::SyncPairLease { holder, .. }) = (sender, &command) {
        if sender.peer != *holder { bail!("同步锁身份与当前连接不匹配"); }
    }
    apply_reply(&command, data)
}

pub(super) fn apply(command: &Mutation, data: &[u8]) -> ResultType<()> {
    apply_reply(command, data).map(drop)
}

pub(super) fn apply_reply(command: &Mutation, data: &[u8]) -> ResultType<Vec<u8>> {
    #[cfg(windows)]
    let _activity = crate::auto_update::activity::enter_operation()?;
    if !matches!(command, Mutation::Write { .. }) && !data.is_empty() {
        bail!("unexpected workspace payload");
    }
    // Read-only scans must not hold the mutation lock across a large file.
    // External local writers still require the final compare-before-replace below.
    let _guard = (!matches!(command, Mutation::ChunkSignatures { .. })).then(|| MUTATIONS.lock().unwrap());
    let mut reply = Vec::new();
    match command {
        Mutation::RenameCase {root, from, to, root_id, expected} => super::names::rename_case(root,from,to,*root_id,*expected),
        Mutation::BindProtection { root, binding, source } => {
            let root = checked_root(root)?;
            if *source { binding.register_source(root) } else { binding.register(root) }
        }
        Mutation::ArchiveVault { root, path, generation, stage } => {
            if !valid_tag(stage) { bail!("invalid vault stage"); }
            let root = checked_root(root)?;
            super::history::vault(root, path, generation)?;
            super::history::remember(root,&vault_grant(stage,path)?,b"ready")
        }
        Mutation::Witness { root, from, candidates, approved } => {
            checked_root(root)?;
            return Ok(serde_json::to_vec(&super::protection::witness(root, *from, candidates, *approved)?)?);
        }
        Mutation::ProtectedDelete { root, proof, expected, directory, vault, keep_parents } => {
            super::protection::remove(root, proof, expected, *directory, *vault || *keep_parents)
        }
        Mutation::SyncDirectories { root, root_id, entries } => {
            let base = checked_root(root)?;
            if entries.len() > 64 || super::journal::object(base)? != *root_id {
                bail!("同步目录根身份或目录批次无效");
            }
            for (relative, expected) in entries {
                let path = target(root, relative)?;
                if let Some(id) = expected {
                    if !path.is_dir() || super::journal::object(&path)? != *id {
                        bail!("同步期间源目录已改变：{relative}");
                    }
                } else {
                    fs::create_dir_all(&path)?;
                }
            }
            Ok(())
        }
        Mutation::ChunkSignatures { root, path, size } => return super::delta::signatures(root, path, *size),
        Mutation::CopyBlocks { root, path, tag, stage, size, copies } => {
            return super::delta::copy_blocks(root, path, tag, stage.as_deref(), *size, copies);
        }
        Mutation::Probe => return Ok(super::pair_agreement::CAPABILITY.to_vec()),
        Mutation::ProbeVault => Ok(()),
        Mutation::ClearVaultStage { root, stage } => clear_stage(root, stage),
        Mutation::VaultDirectory { root, path, remove } => {
            let dir = target(root, path)?;
            if *remove {
                bail!("删除密文目录需要带版本的删除凭据");
            } else {
                fs::create_dir_all(dir)?;
            }
            Ok(())
        }
        Mutation::ConfirmAbsent { root, path, replacement_directory } => confirm_absent(root,path,*replacement_directory),
        Mutation::Write {
            root,
            path,
            tag,
            stage,
            block,
            size,
        } => {
            if size.div_ceil(super::BLOCK_SIZE as u64) > super::limits::MAX_BLOCKS as u64 {
                return Err(super::limits::block_limit().into());
            }
            let target = target(root, path)?;
            let partial = checked_partial(root, &target, tag, stage.as_deref())?;
            apply::write_partial_block(&partial, *block, data, *size)?;
            Ok(())
        }
        Mutation::Commit {
            root,
            path,
            tag,
            stage,
            expected,
            incoming,
            conflict,
        } => {
            blocks::validate(incoming.size, &incoming.blocks)?;
            let target = target(root, path)?;
            let partial = checked_partial(root, &target, tag, stage.as_deref())?;
            let mut file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&partial)?;
            if !blocks::matches(&mut file, incoming.size, &incoming.blocks)? {
                bail!("incomplete or changed sync file: {path}");
            }
            let modified = UNIX_EPOCH
                .checked_add(Duration::from_secs(incoming.mtime))
                .ok_or_else(|| anyhow!("invalid file timestamp"))?;
            file.set_times(fs::FileTimes::new().set_modified(modified))?;
            file.sync_all()?;
            drop(file);
            verify_expected(&target, expected.as_ref())?;
            if let Some(previous) = expected {
                if let Some(stage) = stage {
                    let mut dir = path.rsplit_once('/').map_or("",|p|p.0);
                    loop {
                        if super::history::record(Path::new(root),&vault_grant(stage,dir)?)?.is_some() { break; }
                        if dir.is_empty() { bail!("密文库缺少完整的可恢复版本，请更新对端"); }
                        dir = dir.rsplit_once('/').map_or("",|p|p.0);
                    }
                } else { super::history::file(Path::new(root), path, previous)?; }
                verify_expected(&target, Some(previous))?;
            }
            if *conflict {
                if let Some(saved) = apply::keep_conflict_copy(&target, "workspace")? {
                    verify_expected(&saved, expected.as_ref())?;
                }
                verify_expected(&target, expected.as_ref())?;
            }
            fs::rename(&partial, &target)?;
            Ok(())
        }
        Mutation::VaultDelete { .. } | Mutation::Delete { .. } => bail!("请升级对端，以便验证同步删除记录"),
        Mutation::PairAgreementKnown { .. } | Mutation::PairHistory { .. } | Mutation::PairAgreement { .. } | Mutation::SyncFolderRecord { .. } => bail!("folder definitions require a file session"),
        Mutation::SyncPairLease {
            key,
            holder,
            ttl_ms,
            release,
        } => {
            if *release {
                super::lease::release(key, holder)?;
                reply = br#"{"released":true}"#.to_vec();
            } else {
                if !(1000..=3 * 60 * 60 * 1000).contains(ttl_ms) {
                    bail!("invalid sync lease ttl");
                }
                let granted =
                    super::lease::acquire(key, holder, std::time::Duration::from_millis(*ttl_ms))?;
                reply = serde_json::json!({"granted": granted})
                    .to_string()
                    .into_bytes();
            }
            Ok(())
        }
        Mutation::InboxDirectories { top, directories } => {
            if top.contains(['/', '\\']) || directories.len() > super::limits::MAX_FILES {
                bail!("invalid quick inbox folders");
            }
            super::paths::validate(top)?;
            #[cfg(target_os = "android")]
            bail!("folder drop is not supported on Android");
            #[cfg(not(target_os = "android"))]
            {
                if crate::get_builtin_option(base::config::keys::OPTION_QUICK_TRANSFER) == "N" {
                    bail!("quick-transfer-disabled");
                }
                let inbox = super::workspace::inbox_directory();
                fs::create_dir_all(&inbox)?;
                let root = apply::safe_join(&inbox, top)?;
                // Validate every supplied name before creating anything.
                for directory in directories {
                    super::paths::validate(directory)?;
                }
                fs::create_dir_all(&root)?;
                for directory in directories {
                    fs::create_dir_all(apply::safe_join(&root, directory)?)?;
                }
                Ok(())
            }
        }
    }?;
    Ok(reply)
}

pub(super) fn confirm_absent(root: &str, relative: &str, directory: Option<super::journal::Object>) -> ResultType<()> {
    let path = target(root, relative)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_dir() && !super::paths::is_link(&meta)
            && directory.is_some_and(|id| super::journal::object(&path).is_ok_and(|current| current == id)) => Ok(()),
        Ok(_) => bail!("源目录项已变化：{relative}"),
        Err(e) if directory.is_none() && e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn target(root: &str, relative: &str) -> ResultType<PathBuf> {
    let root = checked_root(root)?;
    if IgnoreRules::from_folder(root)?.excludes_path(relative) {
        bail!("path excluded by .sync-ignore: {relative}");
    }
    Ok(apply::safe_join(root, relative)?)
}

fn checked_root(root: &str) -> ResultType<&Path> {
    let root = Path::new(root);
    if !root.is_absolute() || !root.is_dir() {
        bail!("sync root must be an existing absolute folder");
    }
    super::history::allowed_root(root)?;
    #[cfg(target_os = "android")]
    if !crate::common::is_peer_path_allowed(root.to_str().unwrap_or_default(), false) {
        bail!("Permission denied");
    }
    Ok(root)
}

fn valid_tag(tag: &str) -> bool {
    tag.len() == 32 && tag.bytes().all(|b| b.is_ascii_hexdigit())
}

fn vault_grant(stage: &str, group: &str) -> ResultType<String> {
    Ok(format!("stage-{}",super::protection::digest(&(stage,group))?))
}

fn stage_directory(root: &str, id: &str) -> ResultType<PathBuf> {
    if !valid_tag(id) {
        bail!("invalid ciphertext staging id");
    }
    let dir = checked_root(root)?
        .canonicalize()?
        .join(format!("{}vault-{id}", super::PARTIAL_SUFFIX_PREFIX));
    match fs::symlink_metadata(&dir) {
        Ok(m) if super::paths::is_link(&m) || !m.is_dir() => {
            bail!("invalid ciphertext staging directory")
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => (),
    }
    Ok(dir)
}

fn clear_stage(root: &str, id: &str) -> ResultType<()> {
    let dir = stage_directory(root, id)?;
    let entries = match fs::read_dir(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => result?,
    };
    for entry in entries {
        let entry = entry?;
        let meta = fs::symlink_metadata(entry.path())?;
        if !entry.file_name().to_str().is_some_and(valid_tag)
            || !meta.is_file()
            || super::paths::is_link(&meta)
        {
            bail!("unexpected entry in ciphertext staging directory");
        }
        fs::remove_file(entry.path())?;
    }
    fs::remove_dir(dir)?;
    Ok(())
}

pub(super) fn checked_partial(
    root: &str,
    target: &Path,
    tag: &str,
    stage: Option<&str>,
) -> ResultType<PathBuf> {
    if !valid_tag(tag) {
        bail!("invalid sync transfer tag");
    }
    let partial = match stage {
        Some(id) => stage_directory(root, id)?.join(tag),
        None => apply::partial_path(target, tag),
    };
    match fs::symlink_metadata(&partial) {
        Ok(meta) if super::paths::is_link(&meta) || !meta.is_file() => {
            bail!("invalid sync partial file")
        }
        Ok(_) => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(partial)
}

pub(super) fn verify_expected(path: &Path, expected: Option<&FileIndexEntry>) -> ResultType<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && expected.is_none() => Ok(()),
        Err(e) => Err(e.into()),
        Ok(meta) => {
            if super::paths::is_link(&meta) || !meta.is_file() {
                bail!("destination is not a regular file");
            }
            let expected = expected
                .ok_or_else(|| anyhow!("destination appeared during sync: {}", path.display()))?;
            let mut file = fs::File::open(path)?;
            if !blocks::matches(&mut file, expected.size, &expected.blocks)? {
                bail!("destination changed during sync: {}", path.display());
            }
            Ok(())
        }
    }
}
