//! Handoff from stdio to the same user's Flutter transfer manager or sync scheduler.
//! A claimed operation survives worker exit and is never automatically dispatched twice.
use super::{fail, required, Tools};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io::{self, Read, Write}, path::{Path, PathBuf},
    sync::{atomic::{AtomicUsize, Ordering}, Mutex, OnceLock}};
use uuid::Uuid;

const MAX_RECORD: u64 = 64 * 1024;
static CLAIMS: OnceLock<Mutex<BTreeMap<Uuid, fs::File>>> = OnceLock::new();
static FINISHED: AtomicUsize = AtomicUsize::new(0);

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Work {
    SendFile { peer: String, key: String, source: PathBuf, size: u64, modified: std::time::SystemTime,
        #[serde(default)] identity: Option<[u64; 3]> },
    SyncNow { folder_id: String, revision: u64 },
    SyncStatus { folder_id: String },
}

#[derive(Serialize, Deserialize)]
struct Record {
    work: Work,
    state: String,
    result: Option<Value>,
}

fn directory() -> io::Result<PathBuf> {
    let peers = super::super::peers_dir();
    let dir = neardesk_update::checked_path(&peers, "agent-workspace").map_err(io::Error::other)?;
    if !dir.is_absolute() { return Err(io::ErrorKind::InvalidInput.into()); }
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)] {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(&dir)?;
    if !fs::symlink_metadata(&dir)?.file_type().is_dir() { return Err(io::ErrorKind::InvalidInput.into()); }
    Ok(dir)
}

pub(crate) fn queue_directory() -> Result<String, String> {
    directory().map(|path| path.to_string_lossy().into_owned()).map_err(|e| e.to_string())
}

fn read(path: &Path) -> io::Result<Option<Record>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_file() || meta.len() > MAX_RECORD { return Err(io::ErrorKind::InvalidData.into()); }
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RECORD { return Err(io::ErrorKind::InvalidData.into()); }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn save(path: &Path, record: &Record) -> io::Result<()> {
    let bytes = serde_json::to_vec(record)?;
    if bytes.len() as u64 > MAX_RECORD { return Err(io::ErrorKind::InvalidInput.into()); }
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

fn record_path(dir: &Path, id: Uuid) -> PathBuf {
    dir.join(format!("{id}.work"))
}

fn existing(dir: &Path, id: Uuid) -> io::Result<Option<Record>> {
    match read(&dir.join("receipts").join(format!("{id}.json")))? {
        Some(record) => Ok(Some(record)),
        None => read(&record_path(dir, id)),
    }
}

fn summary(id: Uuid, record: &Record) -> Value {
    json!({"operation_id":id, "state":record.state, "result":record.result,
        "status_tool":"neardesk_workspace_operation"})
}

fn submit(dir: &Path, id: Uuid, work: Work) -> Result<Value, String> {
    let path = record_path(dir, id);
    let _guard = super::super::journal::lock(&dir.join("queue.guard")).map_err(|e| e.to_string())?;
    if let Some(prior) = existing(dir, id).map_err(|e| e.to_string())? {
        if prior.work != work { return Err("request_conflict: operation_id already has different inputs".into()); }
        return Ok(summary(id, &prior));
    }
    let pending = fs::read_dir(dir).map_err(|e| e.to_string())?.filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "work")).take(256).count();
    if pending == 256 { return Err("workspace_queue_full".into()); }
    let record = Record { work, state:"queued".into(), result:None };
    save(&path, &record).map_err(|e| e.to_string())?;
    Ok(summary(id, &record))
}

fn local_file(source: &Path) -> Result<(fs::File, [u64; 3]), String> {
    use hbb_common::config::Config;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Policy { allowed_roots: Vec<PathBuf> }
    let config = Config::path("");
    if !config.is_absolute() { return Err("permission_unavailable: missing user profile".into()); }
    let policy = fs::File::open(config.join("agent-file-access.json")).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => "permission_denied: no agent file directories authorized".into(),
        _ => fail("permission_unavailable", e),
    })?;
    let mut bytes = Vec::new();
    policy.take(MAX_RECORD + 1).read_to_end(&mut bytes).map_err(|e| fail("permission_unavailable", e))?;
    if bytes.len() as u64 > MAX_RECORD { return Err("permission_unavailable: invalid agent file policy".into()); }
    let roots: Policy = serde_json::from_slice(&bytes).map_err(|e| fail("permission_unavailable", e))?;
    let mut private = vec![config.clone(), base::agent_face::policy_directory(), Config::log_path()];
    if config.file_name().is_some_and(|name| name.eq_ignore_ascii_case("config")) {
        if let Some(product) = config.parent() { private.push(product.to_owned()); }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(root) = exe.parent() { private.push(root.join(".neardesk-update")); }
    }
    #[cfg(windows)]
    if let Some(data) = std::env::var_os("ProgramData") { private.push(PathBuf::from(data).join("NearDesk")); }
    crate::sync::open_agent_file(source, &roots.allowed_roots, &private).map_err(|e| fail("permission_denied", e))
}

fn user_folders() -> Result<Vec<Value>, String> {
    let raw = crate::sync::workspace::read_sync_folders();
    let folders: Vec<Value> = serde_json::from_str(if raw.is_empty() { "[]" } else { &raw })
        .map_err(|_| "sync_unavailable: could not read folder definitions")?;
    let local = hbb_common::config::Config::get_id_or(String::new());
    Ok(folders.into_iter().filter(|f| f["deleted"] != true && !local.is_empty() &&
        f["participants"].as_array().is_some_and(|rows| rows.iter().any(|p| p["peer"] == local))).collect())
}

fn folder(folder_id: &str) -> Result<Value, String> {
    user_folders()?.into_iter().find(|f| f["id"] == folder_id)
        .ok_or_else(|| "folder_not_found: no shared folder with that id for this user".into())
}

pub(super) fn folder_list() -> Result<Value, String> {
    let rows: Vec<_> = user_folders()?.iter().map(|f| json!({"folder_id":f["id"],"name":f["name"],
        "revision":f["revision"],"mode":f["mode"],"paused":f["paused"],
        "participants":f["participants"].as_array().map(|p| p.iter().filter_map(|p| p["peer"].as_str()).collect::<Vec<_>>())
    })).collect();
    Ok(json!({"folders":rows,"scope":"configured_for_current_user"}))
}

fn validate(work: &Work) -> Result<Option<fs::File>, String> {
    match work {
        Work::SendFile { peer, key, source, size, modified, identity } => {
            let current = super::super::contacts::verified_chat_key(peer).map_err(|e| e.to_string())?
                .ok_or("contact_unverified")?;
            if hex::encode(&current) != *key { return Err("identity_mismatch".into()); }
            crate::contact_access::allow_agent_contact(peer, &current, Some("file"))?;
            let (file, current_id) = local_file(source)?;
            let metadata = file.metadata().map_err(|e| fail("source_unavailable", e))?;
            if Some(current_id) != *identity || metadata.len() != *size || metadata.modified().map_err(|e| e.to_string())? != *modified {
                return Err("source_changed: select the file again".into());
            }
            return Ok(Some(file));
        }
        Work::SyncNow { folder_id, revision } => {
            let f = folder(folder_id)?;
            if f["revision"].as_u64() != Some(*revision) || f["paused"] == true {
                return Err("folder_changed: the shared folder changed or is paused".into());
            }
        }
        Work::SyncStatus { folder_id } => { folder(folder_id)?; }
    }
    Ok(None)
}

fn id(value: &str) -> Result<Uuid, String> {
    Uuid::parse_str(value).map_err(|_| "bad_args: invalid operation UUID".into())
}

impl Tools {
    pub(super) fn request_work(&self, name: &str, args: &Value) -> Result<Value, String> {
        let allowed = if name == "neardesk_send_file" { &["peer","source","request_id"][..] }
            else { &["folder_id","request_id"][..] };
        if !args.as_object().is_some_and(|map| map.keys().all(|k| allowed.contains(&k.as_str()))) {
            return Err("bad_args: unknown workspace argument".into());
        }
        let id = args.get("request_id").map(|_| required(args, "request_id").and_then(id)).transpose()?.unwrap_or_else(Uuid::new_v4);
        let work = match name {
            "neardesk_send_file" => {
                let (peer, key) = self.paired_target(args, Some("file"))?;
                let source = PathBuf::from(required(args, "source")?);
                let (file, identity) = local_file(&source)?;
                let meta = file.metadata().map_err(|e| fail("source_unavailable", e))?;
                Work::SendFile {peer, key:hex::encode(key), source, size:meta.len(), modified:meta.modified().map_err(|e| e.to_string())?, identity:Some(identity)}
            }
            "neardesk_sync_now" => {
                let folder_id = required(args, "folder_id")?.to_owned();
                let f = folder(&folder_id)?;
                if f["paused"] == true { return Err("folder_paused".into()); }
                Work::SyncNow {folder_id, revision:f["revision"].as_u64().ok_or("invalid folder revision")?}
            }
            "neardesk_sync_status" => {
                let folder_id = required(args, "folder_id")?;
                folder(folder_id)?;
                Work::SyncStatus {folder_id:folder_id.into()}
            }
            _ => return Err("unknown workspace action".into()),
        };
        submit(&directory().map_err(|e| e.to_string())?, id, work)
    }

    pub(super) fn operation(&self, args: &Value) -> Result<Value, String> {
        let id = id(required(args, "operation_id")?)?;
        let record = lookup(id)?;
        let mut report = summary(id, &record);
        if let Work::SendFile { peer, .. } = &record.work {
            if let Ok(row) = self.find_record(peer, "conversation", &id.to_string()) {
                report["content_ref"] = json!({"peer":peer,"source":"conversation","id":id});
                report["transfer_status"] = row["status"].clone();
                report["peer_confirmed"] = json!(row["status"] == super::super::STATUS_SENT);
            }
        }
        Ok(report)
    }
}

fn lookup(id: Uuid) -> Result<Record, String> {
    let dir = directory().map_err(|e| e.to_string())?;
    let _guard = super::super::journal::lock(&dir.join("queue.guard")).map_err(|e| e.to_string())?;
    existing(&dir, id).map_err(|e| e.to_string())?.ok_or_else(|| "operation_not_found".into())
}

// Resolve the chosen file on the thread handling this authenticated connection. The UI
// supplies an operation ID, never a replacement source, peer or destination path.
pub(crate) fn transfer(operation_id: &str, peer: &str, session_key: Option<&str>) -> Result<(String, String, fs::File), String> {
    let record = lookup(id(operation_id)?)?;
    if !matches!(record.state.as_str(), "dispatching" | "accepted") { return Err("transfer is not assigned".into()); }
    let Work::SendFile {peer:target, key, source, ..} = &record.work else { return Err("not a file request".into()); };
    if target != peer || session_key != Some(key.as_str()) { return Err("identity_mismatch".into()); }
    let file = validate(&record.work)?.ok_or("missing verified source")?;
    let name = source.file_name().and_then(|s| s.to_str()).ok_or("invalid filename")?;
    Ok((source.to_str().ok_or("invalid file path")?.into(), format!(":quick-inbox/{name}"), file))
}

fn archive(dir: &Path, id: Uuid, record: &Record) -> Result<(), String> {
    let receipts = neardesk_update::checked_path(dir, "receipts").map_err(|e| e.to_string())?;
    fs::create_dir_all(&receipts).map_err(|e| e.to_string())?;
    save(&receipts.join(format!("{id}.json")), record).map_err(|e| e.to_string())?;
    fs::remove_file(record_path(dir, id)).map_err(|e| e.to_string())?;
    if FINISHED.fetch_add(1, Ordering::Relaxed) % 128 == 0 {
        let mut rows: Vec<_> = fs::read_dir(&receipts).map_err(|e| e.to_string())?.filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "json") &&
                e.path().file_stem().and_then(|s| s.to_str()).is_some_and(|s| Uuid::parse_str(s).is_ok()))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
        if rows.len() > 4096 {
            rows.sort_unstable();
            for (_, path) in &rows[..rows.len() - 4096] { fs::remove_file(path).map_err(|e| e.to_string())?; }
        }
    }
    Ok(())
}

pub(crate) fn claim(id_text: &str, sync_only: bool) -> Result<String, String> {
    let id = id(id_text)?;
    let dir = directory().map_err(|e| e.to_string())?;
    let _guard = super::super::journal::lock(&dir.join("queue.guard")).map_err(|e| e.to_string())?;
    let path = record_path(&dir, id);
    let Some(mut record) = read(&path).map_err(|e| e.to_string())? else { return Ok(String::new()); };
    if sync_only && matches!(record.work, Work::SendFile {..}) {
        return Ok(String::new());
    }
    let owner_path = dir.join(format!("{id}.owner"));
    let owner = fs::File::options().read(true).write(true).create(true).truncate(false).open(&owner_path)
        .map_err(|e| e.to_string())?;
    match FileExt::try_lock_exclusive(&owner) {
        Ok(()) => (),
        Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => return Ok(String::new()),
        Err(e) => return Err(e.to_string()),
    }
    if record.state == "dispatching" {
        record.state = "interrupted".into();
        record.result = Some(json!({"reason":"workspace process exited before recording its result"}));
        archive(&dir, id, &record)?;
        drop(owner);
        fs::remove_file(owner_path).map_err(|e| e.to_string())?;
        return Ok(String::new());
    }
    if record.state != "queued" { return Err("unexpected workspace operation state".into()); }
    let request = match validate(&record.work) {
        Ok(_) => {
            record.state = "dispatching".into();
            serde_json::to_string(&record.work).map_err(|e| e.to_string())?
        }
        Err(reason) => {
            record.state = "failed".into();
            record.result = Some(json!({"error":reason}));
            archive(&dir, id, &record)?;
            drop(owner);
            fs::remove_file(owner_path).map_err(|e| e.to_string())?;
            return Ok(String::new());
        }
    };
    save(&path, &record).map_err(|e| e.to_string())?;
    CLAIMS.get_or_init(Default::default).lock().unwrap().insert(id, owner);
    Ok(request)
}

pub(crate) fn finish(id_text: &str, result: &str) -> Result<(), String> {
    let id = id(id_text)?;
    if result.len() > 8192 { return Err("workspace result too large".into()); }
    let result: Value = serde_json::from_str(result).map_err(|e| e.to_string())?;
    let dir = directory().map_err(|e| e.to_string())?;
    let _guard = super::super::journal::lock(&dir.join("queue.guard")).map_err(|e| e.to_string())?;
    let path = record_path(&dir, id);
    let mut record = read(&path).map_err(|e| e.to_string())?.ok_or("operation_not_found")?;
    let mut owners = CLAIMS.get_or_init(Default::default).lock().unwrap();
    if record.state != "dispatching" || !owners.contains_key(&id) { return Err("operation is not owned by this worker".into()); }
    record.state = if result.get("error").is_some() { "failed" } else if matches!(record.work, Work::SyncStatus {..}) {
        "observed"
    } else { "accepted" }.into();
    record.result = Some(result);
    archive(&dir, id, &record)?;
    owners.remove(&id);
    fs::remove_file(dir.join(format!("{id}.owner"))).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retries_preserve_one_request_and_conflicts_preserve_the_original_target() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let work = |folder: &str| Work::SyncStatus {folder_id:folder.into()};
        let first = submit(dir.path(), id, work("a")).unwrap();
        assert_eq!(first, submit(dir.path(), id, work("a")).unwrap());
        assert!(submit(dir.path(), id, work("b")).is_err());
        assert_eq!(first["state"], "queued");
        assert!(super::id("../not-a-request").is_err());
    }

    #[test]
    fn abandoned_dispatch_is_reported_without_resending_or_reusing_a_live_claim() {
        let _store = crate::conversation::test_support::StoreDir::new("agent-work-recovery");
        let dir = directory().unwrap();
        let id = Uuid::new_v4();
        let record = Record {work:Work::SyncNow {folder_id:"team".into(), revision:3},
            state:"dispatching".into(), result:None};
        save(&record_path(&dir,id), &record).unwrap();
        let owner = fs::File::create(dir.join(format!("{id}.owner"))).unwrap();
        FileExt::lock_exclusive(&owner).unwrap();
        assert_eq!(claim(&id.to_string(), false).unwrap(), "");
        assert_eq!(lookup(id).unwrap().state, "dispatching");
        drop(owner);
        assert_eq!(claim(&id.to_string(), false).unwrap(), "");
        assert_eq!(lookup(id).unwrap().state, "interrupted");
        assert!(!record_path(&dir,id).exists());
    }
}
