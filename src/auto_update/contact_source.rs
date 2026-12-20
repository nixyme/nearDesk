//! Read the confirmed host release through an ordinary authorized file session.
use hbb_common::{anyhow::anyhow, bail, ResultType};
use neardesk_update::{checked_path, ComponentKind, FileEntry, HostPhase, VerifiedRelease};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use winapi::um::{
    winbase::FILE_FLAG_OPEN_REPARSE_POINT,
    winnt::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ},
};

pub(crate) const BLOCK_SIZE: usize = crate::sync::BLOCK_SIZE;
const MANIFEST: &str = "host_update_manifest_v1";
const OBJECT: &str = "host_update_object_v1";
const OFFER: &str = "host_update_offer_v1";
const PUT: &str = "host_update_put_v1";
const FINISH: &str = "host_update_finish_v1";

pub(crate) fn command(raw: &str) -> Option<Value> {
    if raw.len() > 1024 || !raw.contains("host_update_") { return None; }
    let command: Value = serde_json::from_str(raw).ok()?;
    matches!(command.get("op")?.as_str()?, MANIFEST | OBJECT | OFFER | PUT | FINISH)
        .then_some(command)
}

pub(crate) fn data_limit(command: &Value) -> usize {
    match command["op"].as_str() {
        Some(OFFER) => neardesk_update::MAX_MANIFEST_BYTES as usize,
        Some(PUT) => BLOCK_SIZE,
        _ => 0,
    }
}

pub(crate) fn serve(command: &Value, data: &[u8], sender: Option<&crate::sync::workspace::WorkspaceSender>) -> ResultType<Vec<u8>> {
    if !super::SHARE_HOST_RELEASE && matches!(command["op"].as_str(), Some(MANIFEST | OBJECT)) {
        bail!("private host release");
    }
    if !sender.is_some_and(|s| s.verified_key.is_some() && s.peer != s.recipient)
        || crate::get_app_name() != "NearDesk" {
        bail!("contact update exchange is unavailable");
    }
    if data.len() > data_limit(command) { bail!("invalid contact update payload"); }
    match command["op"].as_str() {
        Some(MANIFEST) if command.as_object().is_some_and(|o| o.len() == 1) => manifest(),
        Some(OBJECT) if command.as_object().is_some_and(|o| o.len() == 4) => object(
            command["release"].as_str().ok_or_else(|| anyhow!("missing release digest"))?,
            command["object"].as_str().ok_or_else(|| anyhow!("missing object digest"))?,
            command["offset"].as_u64().ok_or_else(|| anyhow!("invalid object offset"))?,
        ),
        Some(OFFER | PUT | FINISH) => super::contact_release::receive(command, data),
        _ => bail!("invalid contact update operation"),
    }
}

// Disallow in-place changes while reading. Never keep an installation handle in the cache.
fn read_handle(path: &Path) -> ResultType<File> {
    let file = OpenOptions::new().read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        bail!("expected a regular installed file");
    }
    Ok(file)
}

struct Snapshot {
    journal_path: PathBuf,
    journal: Vec<u8>,
    root: PathBuf,
    phase: HostPhase,
    release: VerifiedRelease,
    last_object: Option<(String, File)>,
}

fn journal_bytes(path: &Path) -> ResultType<Vec<u8>> {
    // Same protected journal bound as HostInstallation::release_state.
    const LIMIT: usize = 8 * 1024 * 1024;
    let file = read_handle(path)?;
    let size = usize::try_from(file.metadata()?.len())?;
    if size > LIMIT { bail!("oversized host journal"); }
    let mut bytes = Vec::with_capacity(size);
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() != size { bail!("host journal size changed"); }
    Ok(bytes)
}

impl Snapshot {
    fn open() -> ResultType<Self> {
        let (host, _, root) = super::host::installation().map_err(|e| anyhow!("{e}"))?
            .ok_or_else(|| anyhow!("ordinary contact has no managed host release"))?;
        let journal_path = checked_path(host.activity_directory(), "host.json").map_err(|e| anyhow!("{e}"))?;
        let journal = journal_bytes(&journal_path)?;
        let (phase, attempted) = host.release_state().map_err(|e| anyhow!("{e}"))?
            .ok_or_else(|| anyhow!("no enrolled host release"))?;
        let release = match phase {
            HostPhase::Committed => attempted,
            HostPhase::RolledBack => host.installed_release().map_err(|e| anyhow!("{e}"))?
                .ok_or_else(|| anyhow!("missing signed rollback baseline"))?,
            _ => bail!("installed release is awaiting confirmation"),
        };
        if !matches!(release.manifest().components.as_slice(), [c] if c.kind == ComponentKind::Host && c.id == "host")
            || !super::host::running_release().map_err(|e| anyhow!("{e}"))?
                .is_some_and(|r| r["digest"].as_str() == Some(release.digest())) {
            bail!("the running host does not match its confirmed release");
        }
        let source = Self { journal_path, journal, root, phase, release, last_object: None };
        if !source.current()? { bail!("installed release changed while opening its inventory"); }
        Ok(source)
    }

    fn current(&self) -> ResultType<bool> {
        Ok(self.journal == journal_bytes(&self.journal_path)?)
    }

    fn block(&mut self, release: &str, hash: &str, offset: u64) -> ResultType<Vec<u8>> {
        if self.phase != HostPhase::Committed { bail!("the restored baseline can only receive an update"); }
        if self.release.digest() != release { bail!("requested release is no longer current"); }
        let entry = self.release.manifest().components[0].files.iter().find(|file| file.sha256 == hash)
            .ok_or_else(|| anyhow!("object is outside the signed host inventory"))?;
        read_block(&self.root, entry, offset, &mut self.last_object)
    }
}

fn read_block(root: &Path, entry: &FileEntry, offset: u64, cached: &mut Option<(String, File)>) -> ResultType<Vec<u8>> {
    let left = entry.size.checked_sub(offset).ok_or_else(|| anyhow!("offset exceeds signed object size"))?;
    if !cached.as_ref().is_some_and(|(hash, _)| hash == &entry.sha256) {
        let path = checked_path(root, &entry.path).map_err(|e| anyhow!("{e}"))?;
        let mut file = read_handle(&path)?;
        if file.metadata()?.len() != entry.size { bail!("installed object size differs from the signed release"); }
        // MoveFileExW may refuse to replace an open target even with FILE_SHARE_DELETE.
        // A single anonymous file holds precisely the bytes hashed, independently of the installation.
        let mut private = tempfile::tempfile()?;
        let mut digest = Sha256::new();
        let mut buffer = [0u8; 65536];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 { break; }
            digest.update(&buffer[..count]);
            private.write_all(&buffer[..count])?;
        }
        if hex::encode(digest.finalize()) != entry.sha256 { bail!("installed object differs from the signed release"); }
        *cached = Some((entry.sha256.clone(), private));
    }
    let (_, file) = cached.as_mut().ok_or_else(|| anyhow!("verified object was closed"))?;
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0; left.min(BLOCK_SIZE as u64) as usize];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn with_snapshot<T>(read: impl FnOnce(&mut Snapshot) -> ResultType<T>) -> ResultType<T> {
    static CACHE: Mutex<Option<Snapshot>> = Mutex::new(None);
    if !super::enabled() || crate::get_app_name() != "NearDesk" { bail!("contact update exchange is disabled"); }
    let mut cache = CACHE.lock().map_err(|_| anyhow!("installed update inventory unavailable"))?;
    if !cache.as_ref().map(Snapshot::current).transpose()?.unwrap_or(false) {
        *cache = None;
        *cache = Some(Snapshot::open()?);
    }
    let snapshot = cache.as_mut().ok_or_else(|| anyhow!("missing installed update inventory"))?;
    read(snapshot)
}

pub(crate) fn manifest() -> ResultType<Vec<u8>> {
    with_snapshot(|snapshot| Ok(snapshot.release.bytes().to_vec()))
}

pub(crate) fn object(release: &str, object: &str, offset: u64) -> ResultType<Vec<u8>> {
    with_snapshot(|snapshot| {
        if snapshot.release.manifest().expires_unix <= SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() {
            bail!("the confirmed release has expired");
        }
        snapshot.block(release, object, offset)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn private_build_does_not_serve_installed_files_to_contacts() {
        if option_env!("NEARDESK_LOCAL_RELEASE").is_none() { return; }
        for op in [MANIFEST, OBJECT] {
            let request = serde_json::json!({"op":op});
            assert_eq!(serve(&request, &[], None).unwrap_err().to_string(), "private host release");
        }
    }

    #[test]
    fn only_the_signed_offer_accepts_a_manifest_sized_request() {
        assert!(command(r#"{"op":"host_update_get_path"}"#).is_none());
        assert!(command(r#"{"op":"probe"}"#).is_none());
        assert!(command(&"x".repeat(1025)).is_none());
        for (op, limit) in [(OFFER, 1024 * 1024), (PUT, BLOCK_SIZE), (OBJECT, 0), (MANIFEST, 0), (FINISH, 0)] {
            let value = serde_json::json!({"op":op});
            assert_eq!(data_limit(&command(&value.to_string()).unwrap()), limit);
            assert!(serve(&value, &[], None).is_err());
        }
    }

    #[test]
    fn serving_rejects_modified_files_and_returns_bounded_binary_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload");
        let bytes: Vec<_> = (0..BLOCK_SIZE + 3).map(|i| (i % 251) as u8).collect();
        let entry = FileEntry { path: "payload".into(), size: bytes.len() as u64, sha256: neardesk_update::sha256(&bytes) };
        let mut cached = None;
        fs::write(&path, vec![0; bytes.len()]).unwrap();
        assert!(read_block(dir.path(), &entry, 0, &mut cached).is_err());
        fs::write(&path, &bytes).unwrap();
        assert_eq!(read_block(dir.path(), &entry, 0, &mut cached).unwrap(), bytes[..BLOCK_SIZE]);
        assert_eq!(read_block(dir.path(), &entry, BLOCK_SIZE as u64, &mut cached).unwrap(), bytes[BLOCK_SIZE..]);
        assert!(read_block(dir.path(), &entry, entry.size + 1, &mut cached).is_err());
        // Installer operations replace files atomically, even while a cached handle is alive.
        neardesk_update::atomic_write(&path, b"replacement").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        assert_eq!(read_block(dir.path(), &entry, BLOCK_SIZE as u64, &mut cached).unwrap(), bytes[BLOCK_SIZE..]);
    }

    #[test]
    #[ignore = "uses an explicitly selected real signed host release"]
    fn only_the_selected_committed_digest_and_signed_objects_are_readable() {
        let fixture = PathBuf::from(std::env::var_os("NEARDESK_SIGNED_RELEASE_DIR").unwrap());
        let release = VerifiedRelease::from_directory(&fixture, "windows-x86_64", 0).unwrap();
        let entry = release.manifest().components[0].files.iter().find(|e| e.size > 0 && e.size < BLOCK_SIZE as u64).unwrap().clone();
        let dir = tempfile::tempdir().unwrap();
        let image = checked_path(dir.path(), &entry.path).unwrap();
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        fs::copy(checked_path(&fixture, &format!("objects/{}", entry.sha256)).unwrap(), &image).unwrap();
        let journal_path = dir.path().join("host.json");
        fs::write(&journal_path, b"first").unwrap();
        let digest = release.digest().to_owned();
        let mut snapshot = Snapshot {
            journal: journal_bytes(&journal_path).unwrap(), journal_path: journal_path.clone(),
            root: dir.path().into(), phase: HostPhase::Committed, release, last_object: None,
        };
        assert!(snapshot.current().unwrap());
        assert!(snapshot.block(&digest, "../private", 0).is_err());
        assert!(snapshot.block(&"0".repeat(64), &entry.sha256, 0).is_err());
        assert_eq!(neardesk_update::sha256(&snapshot.block(&digest, &entry.sha256, 0).unwrap()), entry.sha256);
        snapshot.phase = HostPhase::RolledBack;
        assert_eq!(snapshot.release.digest(), digest);
        assert!(snapshot.block(&digest, &entry.sha256, 0).is_err());
        neardesk_update::atomic_write(&journal_path, b"next!").unwrap();
        assert!(!snapshot.current().unwrap());
    }
}
