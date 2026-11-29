//! A user-profile transfer becomes visible to the normal update inbox only after verification.
use hbb_common::{anyhow::anyhow, config::Config, ResultType};
use neardesk_update::{append_object_block, atomic_write, checked_path, mark_arrived, ComponentKind, HostPhase,
    FileEntry, Lease, Result, Store, VerifiedRelease, MAX_MANIFEST_BYTES};
use semver::Version;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
enum Request {
    #[serde(rename = "host_update_offer_v1")]
    Offer {},
    #[serde(rename = "host_update_put_v1")]
    Put { release: String, object: String, offset: u64 },
    #[serde(rename = "host_update_finish_v1")]
    Finish { release: String },
}

fn read_manifest(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES { return Err("oversized contact update manifest".into()); }
    Ok(Some(bytes))
}

/// Check both local floors. A signed host must advance the installed sequence and actual version.
fn destination(release: &VerifiedRelease) -> Result<(Option<&'static str>, PathBuf)> {
    let [component] = release.manifest().components.as_slice() else { return Err("expected one host component".into()); };
    if component.id != "host" || component.kind != ComponentKind::Host || component.version != release.manifest().version {
        return Err("expected a signed host release".into());
    }
    release.compatible_with(super::HOST_VERSION, 1)?;
    let (host, _, root) = super::host::installation()?.ok_or("no managed installation")?;
    let local = host.installed_release()?.ok_or("no signed installation baseline")?;
    let version = Version::parse(&component.version)?;
    if release.manifest().sequence <= local.manifest().sequence
        || version <= Version::parse(super::HOST_VERSION)?
        || version <= Version::parse(&local.manifest().components[0].version)? {
        return Ok((Some("current"), root));
    }
    if !super::host::supports(release)? || host.quarantines_candidate(release)?
        || host.release_state()?.is_some_and(|(phase, attempted)|
            rollback_hold(phase, attempted.manifest().sequence, release.manifest().sequence)) {
        return Err("host update was quarantined or is unsupported".into());
    }
    let store = checked_path(host.activity_directory(), "downloads")?;
    if store.is_dir() {
        let view = Store::view(&store)?;
        if view.is_rejected(release.manifest().sequence)? { return Err("host update was rejected locally".into()); }
        if let Some(staged) = view.staged()? {
            if staged.digest == release.digest() { return Ok((Some("staged"), root)); }
            if staged.sequence >= release.manifest().sequence { return Ok((Some("current"), root)); }
        }
    }
    Ok((None, root))
}

fn rollback_hold(phase: HostPhase, attempted: u64, offered: u64) -> bool {
    // Manual reinstall can explicitly retry a rolled back digest. An unattended peer offer cannot.
    phase == HostPhase::RolledBack && offered <= attempted
}

#[cfg(test)]
#[path = "contact_inbox_tests.rs"]
mod tests;

fn object_path(root: &Path, entry: &FileEntry) -> Result<PathBuf> {
    checked_path(root, &format!("objects/{}", entry.sha256))
}

fn matches_file(path: &Path, entry: &FileEntry, mut copy: impl Write) -> Result<bool> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() != entry.size { return Ok(false); }
    let mut buffer = [0; 65536];
    let mut digest = Sha256::new();
    let mut remaining = entry.size;
    while remaining > 0 {
        let size = remaining.min(buffer.len() as u64) as usize;
        let count = file.read(&mut buffer[..size])?;
        if count == 0 { return Ok(false); }
        copy.write_all(&buffer[..count])?;
        digest.update(&buffer[..count]);
        remaining -= count as u64;
    }
    Ok(file.read(&mut buffer[..1])? == 0 && hex::encode(digest.finalize()) == entry.sha256)
}

/// Reuse identical installed bytes only after hashing the bytes we actually copied.
fn resume_offset(root: &Path, install: &Path, entry: &FileEntry) -> Result<u64> {
    let path = object_path(root, entry)?;
    if let Ok(meta) = fs::metadata(&path) {
        if meta.is_file() && meta.len() < entry.size { return Ok(meta.len()); }
        if matches_file(&path, entry, std::io::sink())? { return Ok(entry.size); }
        File::create(&path)?; // Discard a corrupt private partial before reporting its offset.
    }
    if entry.size == 0 { File::create(path)?.sync_all()?; return Ok(0); }
    if let Ok(source) = checked_path(install, &entry.path) {
        if source.metadata().is_ok_and(|m| m.is_file() && m.len() == entry.size) {
            let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("missing object directory")?)?;
            if matches_file(&source, entry, temp.as_file_mut()).unwrap_or(false) {
                temp.as_file().sync_all()?;
                temp.persist(&path)?;
                return Ok(entry.size);
            }
        }
    }
    Ok(0)
}

fn offsets(stage: &Path, install: &Path, release: &VerifiedRelease) -> Result<Value> {
    fs::create_dir_all(checked_path(stage, "objects")?)?;
    let mut seen = HashMap::new();
    let mut offsets = Vec::new();
    for entry in &release.manifest().components[0].files {
        let length = match seen.get(&entry.sha256) {
            Some(length) => *length,
            None => {
                let length = resume_offset(stage, install, entry)?;
                seen.insert(&entry.sha256, length);
                length
            }
        };
        offsets.push(length);
    }
    Ok(json!({"state":"ready", "offsets":offsets}))
}

fn finish(stage: &Path, inbox: &Path, release: &VerifiedRelease) -> Result<Value> {
    fs::create_dir_all(inbox)?;
    let arrived = checked_path(inbox, &release.directory_name())?;
    let published = arrived.try_exists()?;
    let source = if published { &arrived } else { stage };
    if published && read_manifest(&checked_path(source, "manifest.json")?)?.as_deref() != Some(release.bytes()) {
        return Err("an unexpected update already occupies the inbox destination".into());
    }
    let mut seen = std::collections::HashSet::new();
    for entry in &release.manifest().components[0].files {
        if seen.insert(&entry.sha256) {
            let path = object_path(source, entry)?;
            if !matches_file(&path, entry, std::io::sink())? {
                if !published && path.is_file() { File::create(path)?; }
                return Err("incomplete or corrupt contact update object; resume the transfer".into());
            }
        }
    }
    if !published {
        atomic_write(&checked_path(stage, "manifest.json")?, release.bytes())?;
        mark_arrived(stage, &arrived)?;
    }
    Ok(json!({"state":"staged"}))
}

pub(crate) fn receive(command: &Value, data: &[u8]) -> ResultType<Vec<u8>> {
    if !super::enabled() { return Ok(serde_json::to_vec(&json!({"state":"disabled"}))?); }
    if data.len() > super::contact_source::data_limit(command) { return Err(anyhow!("oversized contact update request")); }
    let request = serde_json::from_value(command.clone())?;
    let root = checked_path(&Config::path(""), "updates-contact").map_err(|e| anyhow!("{e}"))?;
    let inbox = super::incoming::inbox_dir();
    transact(&root, &inbox, request, data).and_then(|value| Ok(serde_json::to_vec(&value)?)).map_err(|e| anyhow!("{e}"))
}

fn transact(root: &Path, inbox: &Path, request: Request, data: &[u8]) -> Result<Value> {
    static VERIFIED: Mutex<Option<VerifiedRelease>> = Mutex::new(None);
    let mut cache = VERIFIED.lock().map_err(|_| "contact update receiver unavailable")?;
    fs::create_dir_all(root)?;
    let _lease = Lease::acquire(&checked_path(root, "receive.lock")?)?;
    let active = checked_path(root, "manifest.json")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let previous = read_manifest(&active)?;
    let bytes = match &request {
        Request::Offer {} => data,
        _ => previous.as_deref().ok_or("missing signed contact update offer")?,
    };
    if !cache.as_ref().is_some_and(|r| r.bytes() == bytes) {
        *cache = Some(VerifiedRelease::verify(bytes, &super::platform(), now)?);
    }
    let release = cache.as_ref().ok_or("missing validated release")?;
    if release.manifest().expires_unix <= now { return Err("contact update expired".into()); }
    let stage = checked_path(root, release.digest())?;
    match request {
        Request::Offer {} => {
            let (status, install) = destination(release)?;
            if let Some(status) = status {return Ok(json!({"state":status})); }
            if checked_path(inbox, &release.directory_name())?.try_exists()? { return finish(&stage, inbox, release); }
            let old = previous.as_deref().filter(|p| *p != data)
                .and_then(|bytes| VerifiedRelease::verify(bytes, &super::platform(), 0).ok());
            if old.as_ref().is_some_and(|r| r.manifest().expires_unix > now && r.manifest().sequence >= release.manifest().sequence) {
                return Err("a newer contact offer is already in progress".into());
            }
            if previous.as_deref() != Some(data) {
                atomic_write(&active, bytes)?;
                if let Some(old) = old.filter(|old| old.digest() != release.digest()) {
                    let abandoned = checked_path(root, old.digest())?;
                    if abandoned.is_dir() { fs::remove_dir_all(abandoned)?; }
                }
            }
            offsets(&stage, &install, release)
        }
        Request::Put { release: digest, object, offset } if digest == release.digest() => {
            let entry = release.manifest().components[0].files.iter().find(|f| f.sha256 == object).ok_or("unlisted contact update object")?;
            let end = append_object_block(&stage, entry, offset, data)?;
            Ok(json!({"offset":end}))
        }
        Request::Finish { release: digest } if digest == release.digest() => {
            let (status, _) = destination(release)?;
            if let Some(status) = status {return Ok(json!({"state":status})); }
            finish(&stage, inbox, release)
        }
        _ => Err("contact update identity changed".into()),
    }
}
