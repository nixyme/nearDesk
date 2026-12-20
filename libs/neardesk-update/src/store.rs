use crate::{
    atomic_write, checked_path, manifest::encode_hex, FileEntry, Lease, Result, VerifiedRelease,
};
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Activation {
    pub sequence: u64,
    pub digest: String,
    pub directory: String,
}

impl Activation {
    fn of(release: &VerifiedRelease) -> Self {
        Self {
            sequence: release.manifest().sequence,
            digest: release.digest().to_owned(),
            directory: release.directory_name(),
        }
    }

    fn validate(&self) -> Result<()> {
        if self.sequence == 0
            || !crate::manifest::valid_hash(&self.digest)
            || self.directory != format!("{}-{}", self.sequence, self.digest)
        {
            return Err("invalid stored release identity".into());
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    next: Activation,
    previous: Option<Activation>,
    #[serde(default = "quarantine_by_default")]
    quarantine: bool,
}

fn quarantine_by_default() -> bool {
    true
}

/// A single writer owns content-addressed objects, immutable releases and activation pointers.
/// Payloads are never copied over the running installation by this store.
pub struct Store {
    root: PathBuf,
    _lease: Option<Lease>,
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        checked_path(root, "owner.lock")?;
        fs::create_dir_all(root)?;
        let lease = Lease::acquire(&root.join("owner.lock"))?;
        for name in ["objects", "releases"] {
            fs::create_dir_all(checked_path(root, name)?)?;
        }
        Ok(Self {
            root: root.to_owned(),
            _lease: Some(lease),
        })
    }

    /// Readers follow atomically published pointers to immutable releases. They never own the
    /// service's write lease or need write access to its protected installation directory.
    pub fn view(root: &Path) -> Result<Self> {
        checked_path(root, "owner.lock")?;
        if !root.is_dir() {
            return Err("shared update store is not initialized".into());
        }
        Ok(Self {
            root: root.to_owned(),
            _lease: None,
        })
    }

    pub fn is_writer(&self) -> bool {
        self._lease.is_some()
    }

    fn require_writer(&self) -> Result<()> {
        if !self.is_writer() {
            return Err("update store is read-only".into());
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn active(&self) -> Result<Option<Activation>> {
        let active: Option<Activation> = self.read_json("active.json")?;
        if let Some(active) = &active {
            active.validate()?;
        }
        Ok(active)
    }

    pub fn staged(&self) -> Result<Option<Activation>> {
        let staged: Option<Activation> = self.read_json("staged.json")?;
        if let Some(staged) = &staged {
            staged.validate()?;
        }
        Ok(staged)
    }

    pub fn previous(&self) -> Result<Option<Activation>> {
        let previous = self
            .read_json::<Option<Activation>>("previous.json")?
            .flatten();
        if let Some(previous) = &previous {
            previous.validate()?;
        }
        // A recovered previous generation must never become its own rollback target.
        let active = self.active()?;
        Ok(previous.filter(|previous| {
            active
                .as_ref()
                .is_some_and(|active| previous.sequence < active.sequence)
        }))
    }

    pub fn is_rejected(&self, sequence: u64) -> Result<bool> {
        let rejected: Option<Activation> = self.read_json("rejected.json")?;
        Ok(rejected.is_some_and(|release| release.sequence == sequence))
    }

    /// Automatic activation never undoes a user's rollback. The hold survives restarts,
    /// applies only through the declined sequence, and does not prevent an explicit update.
    pub fn hold_automatic_updates_through(&self, sequence: u64) -> Result<()> {
        self.require_writer()?;
        let held: u64 = self.read_json("automatic-hold.json")?.unwrap_or(0);
        self.write_json("automatic-hold.json", &held.max(sequence))
    }

    /// Only the writer may schedule a newer, complete, non-quarantined release. The caller
    /// still verifies compatibility, activation capability and the installation activity gate.
    pub fn automatic_candidate(
        &self,
        enabled: bool,
        running_sequence: u64,
    ) -> Result<Option<Activation>> {
        if !enabled || !self.is_writer() {
            return Ok(None);
        }
        let Some(staged) = self.staged()? else { return Ok(None) };
        let held: u64 = self.read_json("automatic-hold.json")?.unwrap_or(0);
        if staged.sequence <= running_sequence.max(held) || self.is_rejected(staged.sequence)? {
            return Ok(None);
        }
        Ok(Some(staged))
    }

    pub fn can_rollback(&self) -> Result<bool> {
        let Some(active) = self.active()? else {
            return Ok(false);
        };
        Ok(
            match self.read_json::<Option<Activation>>("previous.json")? {
                Some(Some(previous)) => previous.sequence < active.sequence,
                Some(None) => true,
                None => false,
            },
        )
    }

    /// Explicit rollback is not evidence that a release is broken. Keep it available for a
    /// later explicit update; automatic failure recovery still quarantines failed releases.
    pub fn rollback_active(&self, sequence: u64) -> Result<()> {
        self.require_writer()?;
        let active = self.active()?.ok_or("no active version to roll back")?;
        if active.sequence != sequence || !self.can_rollback()? {
            return Err("rollback target changed or no previous version is retained".into());
        }
        if self.read_json::<Pending>("pending.json")?.is_some() {
            return Err("an activation is awaiting recovery".into());
        }
        self.hold_automatic_updates_through(sequence)?;
        let pending = Pending {
            next: active,
            previous: self.previous()?,
            quarantine: false,
        };
        self.write_json("pending.json", &pending)?;
        self.recover_activation()?;
        Ok(())
    }

    /// Highest authentic sequence seen is retained even if downloading is interrupted. Retrying
    /// that exact release is allowed; substituting different bytes at the same sequence is not.
    fn observe(&self, release: &VerifiedRelease) -> Result<()> {
        let identity = Activation::of(release);
        if !self.permits(identity.sequence, &identity.digest)? {
            return Err("release replay or sequence equivocation rejected".into());
        }
        self.write_json("seen.json", &identity)
    }

    /// Whether an arrival can still pass `observe`. Read-only views use this to retire an inbox
    /// push that the writer would reject forever as a replay or as equivocation.
    pub fn advances_seen(&self, release: &VerifiedRelease) -> Result<bool> {
        self.permits(release.manifest().sequence, release.digest())
    }

    fn permits(&self, sequence: u64, digest: &str) -> Result<bool> {
        let seen: Option<Activation> = self.read_json("seen.json")?;
        let Some(seen) = seen else { return Ok(true) };
        seen.validate()?;
        Ok(sequence > seen.sequence || (sequence == seen.sequence && digest == seen.digest))
    }

    pub fn stage<F>(&self, release: &VerifiedRelease, mut fetch: F) -> Result<PathBuf>
    where
        F: FnMut(&FileEntry) -> Result<Box<dyn Read>>,
    {
        self.stage_inner(release, false, |entry, _| fetch(entry), None)
    }

    /// Retain interrupted objects and request only their remaining bytes. A partial prefix
    /// is never trusted: the entire completed object is rehashed before it is published.
    pub fn stage_resumable<F>(&self, release: &VerifiedRelease, fetch: F) -> Result<PathBuf>
    where
        F: FnMut(&FileEntry, u64) -> Result<Box<dyn Read>>,
    {
        self.stage_inner(release, true, fetch, None)
    }

    /// Resumable staging with byte progress reporting. The callback receives the verified
    /// release bytes written so far and the signed total. Existing complete objects and partial
    /// prefixes are included before network reads begin so a resumed update starts at its real
    /// position.
    pub fn stage_resumable_with_progress<F, P>(
        &self,
        release: &VerifiedRelease,
        fetch: F,
        mut progress: P,
    ) -> Result<PathBuf>
    where
        F: FnMut(&FileEntry, u64) -> Result<Box<dyn Read>>,
        P: FnMut(u64, u64),
    {
        self.stage_inner(release, true, fetch, Some(&mut progress))
    }

    fn stage_inner<F>(
        &self,
        release: &VerifiedRelease,
        resume: bool,
        mut fetch: F,
        mut progress: Option<&mut dyn FnMut(u64, u64)>,
    ) -> Result<PathBuf>
    where
        F: FnMut(&FileEntry, u64) -> Result<Box<dyn Read>>,
    {
        self.require_writer()?;
        self.observe(release)?;
        let total_size: u64 = release
            .manifest()
            .components
            .iter()
            .flat_map(|component| component.files.iter())
            .map(|entry| entry.size)
            .sum();
        let mut completed_size = 0u64;
        if let Some(callback) = progress.as_deref_mut() {
            callback(0, total_size);
        }
        let destination = checked_path(
            &self.root,
            &format!("releases/{}", release.directory_name()),
        )?;
        fs::create_dir_all(&destination)?;
        for component in &release.manifest().components {
            let component_dir = checked_path(&destination, &component.id)?;
            fs::create_dir_all(&component_dir)?;
            for entry in &component.files {
                let object = checked_path(&self.root, &format!("objects/{}", entry.sha256))?;
                if !matches_file(&object, entry)? {
                    let part = checked_path(&self.root, &format!("objects/{}.part", entry.sha256))?;
                    let offset = if resume && part.is_file() {
                        fs::metadata(&part)?.len().min(entry.size)
                    } else {
                        0
                    };
                    completed_size += offset;
                    if let Some(callback) = progress.as_deref_mut() {
                        callback(completed_size, total_size);
                    }
                    let mut writer = fs::OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(false)
                        .open(&part)?;
                    writer.set_len(offset)?;
                    use std::io::{Seek, SeekFrom};
                    writer.seek(SeekFrom::Start(offset))?;
                    let mut reader = fetch(entry, offset)?;
                    let mut size = offset;
                    let mut buffer = [0u8; 64 * 1024];
                    loop {
                        let n = match reader.read(&mut buffer) {
                            Ok(count) => count,
                            Err(error) => {
                                writer.sync_all()?;
                                return Err(error.into());
                            }
                        };
                        if n == 0 {
                            break;
                        }
                        size += n as u64;
                        if size > entry.size {
                            return Err("artifact exceeds signed size".into());
                        }
                        writer.write_all(&buffer[..n])?;
                        completed_size += n as u64;
                        if let Some(callback) = progress.as_deref_mut() {
                            callback(completed_size, total_size);
                        }
                    }
                    writer.sync_all()?;
                    drop(writer);
                    if !matches_file(&part, entry)? {
                        // A interrupted response can resume; a complete but corrupt response
                        // must restart, otherwise its untrusted prefix would poison retries.
                        if size >= entry.size {
                            fs::remove_file(&part)?;
                        }
                        return Err(format!("artifact checksum mismatch: {}", entry.path).into());
                    }
                    // An invalid cached object cannot be replaced while it is used for activation:
                    // all store mutation and activation requires this same exclusive lease.
                    if object.exists() {
                        fs::remove_file(&object)?;
                    }
                    fs::rename(&part, &object)?;
                } else {
                    completed_size += entry.size;
                    if let Some(callback) = progress.as_deref_mut() {
                        callback(completed_size, total_size);
                    }
                }
                let target = checked_path(&component_dir, &entry.path)?;
                if !matches_file(&target, entry)? {
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::copy(&object, &target)?;
                    fs::OpenOptions::new()
                        .write(true)
                        .open(&target)?
                        .sync_all()?;
                }
            }
        }
        // This marker is written only after every component has been verified and materialized.
        atomic_write(&destination.join("manifest.json"), release.bytes())?;
        self.write_json("staged.json", &Activation::of(release))?;
        Ok(destination)
    }

    pub fn verify_staged(&self, release: &VerifiedRelease) -> Result<PathBuf> {
        let identity = Activation::of(release);
        if self.staged()?.as_ref() != Some(&identity) {
            return Err("release is not the current staged transaction".into());
        }
        self.verify_release_files(release)
    }

    /// A queued host request pins an immutable release even if a later download is now staged.
    pub fn verify_release_files(&self, release: &VerifiedRelease) -> Result<PathBuf> {
        let root = checked_path(&self.root, &format!("releases/{}", release.directory_name()))?;
        for component in &release.manifest().components {
            for file in &component.files {
                let path = checked_path(&root, &format!("{}/{}", component.id, file.path))?;
                if !matches_file(&path, file)? {
                    return Err(
                        format!("staged artifact changed: {}/{}", component.id, file.path).into(),
                    );
                }
            }
        }
        Ok(root)
    }

    /// Called after the host has prepared a whole compatible generation. The host retains its
    /// old live instances until it confirms health; an interrupted activation is rolled back.
    pub fn begin_activation(&self, release: &VerifiedRelease) -> Result<()> {
        self.require_writer()?;
        self.verify_staged(release)?;
        if self.read_json::<Pending>("pending.json")?.is_some() {
            return Err("an activation is awaiting health confirmation".into());
        }
        let next = Activation::of(release);
        let rejected: Option<Activation> = self.read_json("rejected.json")?;
        if rejected.as_ref() == Some(&next) {
            return Err("failed release is quarantined until a newer release is published".into());
        }
        let pending = Pending {
            next,
            previous: self.active()?,
            quarantine: true,
        };
        self.write_json("pending.json", &pending)?;
        self.write_json("active.json", &pending.next)
    }

    pub fn confirm_activation(&self, release: &VerifiedRelease) -> Result<()> {
        self.require_writer()?;
        let pending: Pending = self
            .read_json("pending.json")?
            .ok_or("no pending activation")?;
        if pending.next != Activation::of(release) || self.active()?.as_ref() != Some(&pending.next)
        {
            return Err("health confirmation is for a different release".into());
        }
        self.write_json("previous.json", &pending.previous)?;
        fs::remove_file(checked_path(&self.root, "pending.json")?)?;
        Ok(())
    }

    /// A plugin may trap on a real input after passing preparation. A stale report must not undo
    /// a newer generation. The failed release stays quarantined until a new sequence is published.
    pub fn reject_active(&self, sequence: u64) -> Result<bool> {
        self.require_writer()?;
        let Some(active) = self.active()? else {
            return Ok(false);
        };
        if active.sequence != sequence {
            return Ok(false);
        }
        let pending = Pending {
            previous: self.previous()?,
            next: active,
            quarantine: true,
        };
        self.write_json("pending.json", &pending)?;
        self.recover_activation()
    }

    /// Run before loading the active generation on startup. This is idempotent even if a process
    /// dies between restoring the old pointer and removing the transaction record.
    pub fn recover_activation(&self) -> Result<bool> {
        self.require_writer()?;
        let Some(pending) = self.read_json::<Pending>("pending.json")? else {
            return Ok(false);
        };
        pending.next.validate()?;
        if let Some(previous) = &pending.previous {
            previous.validate()?;
            self.write_json("active.json", previous)?;
        } else {
            match fs::remove_file(checked_path(&self.root, "active.json")?) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
        }
        if pending.quarantine {
            self.write_json("rejected.json", &pending.next)?;
        }
        fs::remove_file(checked_path(&self.root, "pending.json")?)?;
        Ok(true)
    }

    /// Downloaded generations are retained only while a durable reference can still activate
    /// or recover them: the published pointers plus `pinned`, which carries references this
    /// store cannot see, such as the installation journal or a queued host request. Every
    /// object is resolved before the first deletion, so an unreadable retained manifest
    /// cannot leave a half-pruned cache. The caller holds the writer lease: no stage or
    /// activation can be in flight, and an interrupted download keeps its `.part` prefix.
    pub fn prune(&self, pinned: &BTreeSet<String>) -> Result<()> {
        self.require_writer()?;
        let mut keep = pinned.clone();
        for activation in [self.active()?, self.staged()?, self.previous()?]
            .into_iter()
            .flatten()
        {
            keep.insert(activation.digest);
        }
        if let Some(pending) = self.read_json::<Pending>("pending.json")? {
            pending.next.validate()?;
            keep.insert(pending.next.digest);
            if let Some(previous) = pending.previous {
                previous.validate()?;
                keep.insert(previous.digest);
            }
        }
        let mut retained = Vec::new();
        let mut superseded = Vec::new();
        for entry in fs::read_dir(checked_path(&self.root, "releases")?)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((_, digest)) = name.split_once('-') else { continue };
            if !entry.file_type()?.is_dir() || !crate::manifest::valid_hash(digest) {
                continue;
            }
            if keep.contains(digest) {
                retained.push(entry.path());
            } else {
                superseded.push(entry.path());
            }
        }
        let mut objects = BTreeSet::new();
        for release in &retained {
            let bytes = read_bounded(&release.join("manifest.json"), crate::MAX_MANIFEST_BYTES)?;
            let envelope: crate::manifest::Envelope = serde_json::from_slice(&bytes)?;
            let manifest: crate::Manifest = serde_json::from_str(&envelope.payload)?;
            for component in &manifest.components {
                objects.extend(component.files.iter().map(|file| file.sha256.clone()));
            }
        }
        for release in superseded {
            fs::remove_dir_all(release)?;
        }
        for entry in fs::read_dir(checked_path(&self.root, "objects")?)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".part") || !crate::manifest::valid_hash(name.as_ref()) {
                continue;
            }
            if !objects.contains(name.as_ref()) {
                fs::remove_file(entry.path())?;
            }
        }
        // A transfer below the highest observed sequence can never stage: observe() would
        // reject it as a replay, so no further chunks are coming. Unreadable scratch is left
        // alone instead of being mistaken for durable state.
        let transfers = checked_path(&self.root, "incoming-ipc")?;
        if transfers.is_dir() {
            for entry in fs::read_dir(&transfers)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if !crate::manifest::valid_hash(&name) || !entry.file_type()?.is_dir() {
                    continue;
                }
                let Ok(bytes) =
                    read_bounded(&entry.path().join("manifest.json"), crate::MAX_MANIFEST_BYTES)
                else {
                    continue;
                };
                let Ok(envelope) =
                    serde_json::from_slice::<crate::manifest::Envelope>(&bytes)
                else {
                    continue;
                };
                let Ok(transfer) = serde_json::from_str::<crate::Manifest>(&envelope.payload)
                else {
                    continue;
                };
                if !self.permits(transfer.sequence, &name)? {
                    fs::remove_dir_all(entry.path())?;
                }
            }
        }
        Ok(())
    }

    pub fn read_manifest(&self, activation: &Activation) -> Result<Vec<u8>> {
        activation.validate()?;
        let path = checked_path(
            &self.root,
            &format!("releases/{}/manifest.json", activation.directory),
        )?;
        read_bounded(&path, crate::MAX_MANIFEST_BYTES)
    }

    fn read_json<T: serde::de::DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let path = checked_path(&self.root, name)?;
        match read_bounded(&path, 4096) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    fn write_json<T: Serialize>(&self, name: &str, value: &T) -> Result<()> {
        atomic_write(
            &checked_path(&self.root, name)?,
            &serde_json::to_vec(value)?,
        )
    }
}

pub(crate) fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("stored file exceeds size limit".into());
    }
    Ok(bytes)
}

pub(crate) fn matches_file(path: &Path, entry: &FileEntry) -> Result<bool> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if file.metadata()?.len() != entry.size {
        return Ok(false);
    }
    let mut hash = Context::new(&SHA256);
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(encode_hex(hash.finish().as_ref()) == entry.sha256)
}
