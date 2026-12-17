//! Recoverable replacement of a stopped host installation. Process shutdown, service control
//! and independent startup health belong to the application. Replacing installation files
//! requires exclusive access. A serialized install request can prepare backups while in use.
use crate::{
    atomic_write, checked_path, ActivityGate, ActivityGuard, ComponentKind, FileEntry,
    Lease, QuiescenceGuard, Result, VerifiedRelease, PUBLIC_KEY,
};
use ring::digest::{Context, SHA256};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

const STATE_DIRECTORY: &str = ".neardesk-update";
#[path = "host_requests.rs"]
mod requests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostPhase {
    Prepared,
    Applying,
    AwaitingHealth,
    Committed,
    RolledBack,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Original {
    sha256: String,
    size: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    phase: HostPhase,
    envelope: String,
    previous_envelope: Option<String>,
    security_envelope: Option<String>,
    original_version: String,
    #[serde(default)]
    manual_rollback: bool,
    originals: BTreeMap<String, Option<Original>>,
}

pub struct HostInstallation {
    root: PathBuf,
    state: PathBuf,
    platform: String,
    public_key: [u8; 32],
}

impl HostInstallation {
    /// Validate a signed host payload before an installer copies any of its files. The
    /// recovery directory belongs to the installer, never to a downloadable host release.
    pub fn validate_payload(release: &VerifiedRelease) -> Result<()> {
        validate_inventory(&host_files(release)?)
    }
    /// Verify each signed file at its final relative path before executing any payload.
    pub fn verify_files(root: &Path, release: &VerifiedRelease) -> Result<()> {
        let files = host_files(release)?;
        validate_inventory(&files)?;
        for (name, entry) in files {
            let path = checked_path(root, &name)?;
            verify_file(&path, &entry.sha256, entry.size)
                .map_err(|error| format!("installed file differs from signed inventory: {name}: {error}"))?;
        }
        Ok(())
    }

    pub fn open(root: &Path, platform: &str) -> Result<Self> {
        checked_path(root, STATE_DIRECTORY)?;
        let root = root.canonicalize()?;
        let state = checked_path(&root, STATE_DIRECTORY)?;
        fs::create_dir_all(&state)?;
        Ok(Self {
            root,
            state,
            platform: platform.into(),
            public_key: PUBLIC_KEY,
        })
    }

    pub fn activity_directory(&self) -> &Path {
        &self.state
    }

    pub fn phase(&self) -> Result<Option<HostPhase>> {
        Ok(self.journal()?.map(|journal| journal.phase))
    }

    pub fn release_state(&self) -> Result<Option<(HostPhase, VerifiedRelease)>> {
        self.journal()?
            .map(|journal| Ok((journal.phase, self.release(&journal.envelope)?)))
            .transpose()
    }

    /// A rolled-back transaction still records the signed release it attempted. Use that
    /// history before queuing or rewriting receipts, including when the old service is running.
    pub fn quarantines_candidate(&self, candidate: &VerifiedRelease) -> Result<bool> {
        if !matches!(candidate.manifest().components.as_slice(), [component]
            if component.kind == ComponentKind::Host && component.id == "host") {
            return Ok(false);
        }
        let Some(journal) = self.journal()? else { return Ok(false) };
        if journal.phase != HostPhase::RolledBack { return Ok(false); }
        let attempted = self.release(&journal.envelope)?;
        Ok(!permits_sequence(&journal, &attempted, candidate))
    }

    pub fn installed_version(&self) -> Result<String> {
        let journal = self.journal()?.ok_or("host installation is not enrolled")?;
        match journal.phase {
            HostPhase::Committed => Ok(self.release(&journal.envelope)?.manifest().components[0]
                .version
                .clone()),
            HostPhase::RolledBack | HostPhase::Prepared => Ok(journal.original_version),
            _ => Err("host installation has not completed recovery".into()),
        }
    }

    pub fn installed_release(&self) -> Result<Option<VerifiedRelease>> {
        let Some(journal) = self.journal()? else {
            return Ok(None);
        };
        match journal.phase {
            HostPhase::Committed => Ok(Some(self.release(&journal.envelope)?)),
            HostPhase::RolledBack | HostPhase::Prepared => journal
                .previous_envelope
                .as_ref()
                .map(|envelope| self.release(envelope))
                .transpose(),
            _ => Err("host installation has not completed recovery".into()),
        }
    }

    /// Export only the signed inventory of the running, committed installation. The caller
    /// owns a fresh temporary parent and removes it when the transfer finishes or fails.
    pub fn export_committed(&self, parent: &Path, digest: &str, now: u64) -> Result<PathBuf> {
        let current = || -> Result<VerifiedRelease> {
            let (phase, release) = self.release_state()?.ok_or("host is not enrolled")?;
            if phase != HostPhase::Committed || release.digest() != digest
                || release.manifest().expires_unix <= now {
                return Err("host release changed, expired or has not been confirmed".into());
            }
            Ok(release)
        };
        let release = current()?;
        let directory = checked_path(&parent.canonicalize()?, &release.directory_name())?;
        fs::create_dir(&directory)?;
        fs::create_dir(checked_path(&directory, "objects")?)?;
        let mut seen = BTreeSet::new();
        for entry in host_files(&release)?.into_values() {
            if seen.insert(entry.sha256.clone()) {
                let source = checked_path(&self.root, &entry.path)?;
                let object = checked_path(&directory, &format!("objects/{}", entry.sha256))?;
                copy_verified(&source, &object, &entry.sha256, entry.size)?;
            }
        }
        current()?;
        atomic_write(&checked_path(&directory, "manifest.json")?, release.bytes())?;
        Ok(directory)
    }

    pub fn can_rollback(&self) -> Result<bool> {
        let Some(journal) = self.journal()? else {
            return Ok(false);
        };
        if journal.phase != HostPhase::Committed || journal.previous_envelope.is_none() {
            return Ok(false);
        }
        Ok(self.security_floor(&journal)?.is_none_or(|minimum| {
            Version::parse(&journal.original_version).is_ok_and(|version| version >= minimum)
        }))
    }

    pub fn previous_version(&self) -> Result<Option<String>> {
        let Some(journal) = self.journal()? else {
            return Ok(None);
        };
        Ok(journal
            .previous_envelope
            .as_ref()
            .map(|_| journal.original_version))
    }

    /// Digests whose downloaded release directories must survive store pruning: the installed
    /// generation and the rollback target. The journal carries their signed envelopes, so the
    /// download store cannot derive these references itself.
    pub fn pinned_releases(&self) -> Result<BTreeSet<String>> {
        let Some(journal) = self.journal()? else {
            return Ok(BTreeSet::new());
        };
        let mut pinned = BTreeSet::new();
        pinned.insert(self.release(&journal.envelope)?.digest().to_owned());
        if let Some(previous) = &journal.previous_envelope {
            pinned.insert(self.release(previous)?.digest().to_owned());
        }
        Ok(pinned)
    }

    /// A committed or recovered journal owns exactly one transaction directory: the release
    /// it records. Its `backup` subtree is the rollback material, while every earlier
    /// transaction was superseded when that release became the journal's. The caller holds
    /// the request lease, so no prepare can be adding another transaction.
    pub fn prune_superseded_transactions(&self) -> Result<()> {
        let Some(journal) = self.journal()? else {
            return Ok(());
        };
        if !matches!(journal.phase, HostPhase::Committed | HostPhase::RolledBack) {
            return Ok(());
        }
        let keep = self.release(&journal.envelope)?.directory_name();
        let transactions = checked_path(&self.state, "transactions")?;
        if !transactions.is_dir() {
            return Ok(());
        }
        for entry in fs::read_dir(&transactions)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((_, digest)) = name.split_once('-') else { continue };
            if name == keep || !entry.file_type()?.is_dir() || !crate::manifest::valid_hash(digest) {
                continue;
            }
            fs::remove_dir_all(entry.path())?;
        }
        // Activation only reads the final installed files and rollback reads `backup`, so the
        // candidate payload of a committed or recovered transaction is dead weight.
        let candidate = checked_path(&self.state, &format!("transactions/{keep}/candidate"))?;
        if candidate.is_dir() {
            fs::remove_dir_all(candidate)?;
        }
        Ok(())
    }

    pub fn rollback_committed(&self, guard: &QuiescenceGuard, digest: &str) -> Result<()> {
        self.guard(guard)?;
        let mut journal = self.journal()?.ok_or("no installed host release")?;
        if self.release(&journal.envelope)?.digest() != digest || !self.can_rollback()? {
            return Err(
                "host rollback is unavailable, stale, or below the minimum safe version".into(),
            );
        }
        let release = self.release(&journal.envelope)?;
        for (relative, original) in &journal.originals {
            if let Some(original) = original {
                verify_file(
                    &self.transaction_path(&release, "backup", relative)?,
                    &original.sha256,
                    original.size,
                )?;
            }
        }
        journal.manual_rollback = true;
        journal.phase = HostPhase::Applying;
        self.save(&journal)?;
        self.recover(guard)?;
        Ok(())
    }

    pub fn cancel_prepared(&self, guard: &QuiescenceGuard) -> Result<()> {
        self.guard(guard)?;
        let mut journal = self.journal()?.ok_or("no prepared host transaction")?;
        if journal.phase != HostPhase::Prepared {
            return Err("only an unapplied host transaction can be cancelled".into());
        }
        self.verify_originals(&journal)?;
        journal.phase = HostPhase::RolledBack;
        self.save(&journal)
    }

    /// Give the updater time to drain sessions. An indefinitely busy host must
    /// still be reachable while an upgrade waits for its first idle window.
    pub fn enter_session(&self) -> Result<ActivityGuard> {
        let guard = self.enter_operation()?;
        let request = checked_path(&self.state, "request.json")?;
        if request.try_exists()? && !self.waiting_for_idle_too_long(&request)? {
            return Err("a host update is queued; reconnect after the update".into());
        }
        Ok(guard)
    }

    pub fn enter_operation(&self) -> Result<ActivityGuard> {
        let guard = ActivityGate::open(&self.state)?.enter()?;
        if checked_path(&self.state, "bootstrap-pending")?.exists() {
            return Err("initial installation has not confirmed startup health".into());
        }
        // The shared guard closes the check/admission race. After supervisor death, the
        // journal continues to block admission until independent recovery finishes.
        if matches!(
            self.phase()?,
            Some(HostPhase::Applying | HostPhase::AwaitingHealth)
        ) {
            return Err(
                "host installation requires update recovery before accepting operations".into(),
            );
        }
        Ok(guard)
    }

    /// One-time enrollment of a complete, signed installation. The bootstrapper must first
    /// replace every process that predates the activity protocol, then enable managed mode.
    pub fn adopt_installed(
        &self,
        guard: &QuiescenceGuard,
        baseline: &VerifiedRelease,
        now: u64,
    ) -> Result<()> {
        self.guard(guard)?;
        if self.journal()?.is_some() {
            return Err("host installation is already enrolled".into());
        }
        let baseline = VerifiedRelease::verify_with_key(
            baseline.bytes(),
            &self.public_key,
            &self.platform,
            now,
        )?;
        let mut originals = BTreeMap::new();
        for (relative, entry) in host_files(&baseline)? {
            verify_file(
                &checked_path(&self.root, &relative)?,
                &entry.sha256,
                entry.size,
            )?;
            originals.insert(
                relative,
                Some(Original {
                    sha256: entry.sha256,
                    size: entry.size,
                }),
            );
        }
        let envelope = std::str::from_utf8(baseline.bytes())?.to_owned();
        self.save(&Journal {
            phase: HostPhase::Committed,
            security_envelope: baseline
                .manifest()
                .minimum_host_version
                .as_ref()
                .map(|_| envelope.clone()),
            envelope,
            previous_envelope: None,
            original_version: baseline.manifest().components[0].version.clone(),
            manual_rollback: false,
            originals,
        })
    }

    fn guard(&self, guard: &QuiescenceGuard) -> Result<()> {
        if !guard.covers(&self.state) {
            return Err("quiescence guard belongs to a different installation".into());
        }
        Ok(())
    }

    fn release(&self, envelope: &str) -> Result<VerifiedRelease> {
        // Recovery of an installed release is permitted offline after its publication expires.
        let release = VerifiedRelease::verify_with_key(
            envelope.as_bytes(),
            &self.public_key,
            &self.platform,
            0,
        )?;
        host_files(&release)?;
        Ok(release)
    }

    fn journal(&self) -> Result<Option<Journal>> {
        let path = checked_path(&self.state, "host.json")?;
        if !path.exists() {
            return Ok(None);
        }
        let journal: Journal =
            serde_json::from_slice(&crate::store::read_bounded(&path, 8 * 1024 * 1024)?)?;
        let release = self.release(&journal.envelope)?;
        Version::parse(&journal.original_version)?;
        self.security_floor(&journal)?;
        let mut paths = host_files(&release)?;
        if let Some(previous) = &journal.previous_envelope {
            paths.extend(host_files(&self.release(previous)?)?);
        }
        validate_inventory(&paths)?;
        if paths.len() != journal.originals.len() || paths.keys().ne(journal.originals.keys()) {
            return Err("host journal does not match signed artifact paths".into());
        }
        for original in journal.originals.values().flatten() {
            if !crate::manifest::valid_hash(&original.sha256) || original.size > 512 * 1024 * 1024 {
                return Err("invalid original host file identity".into());
            }
        }
        Ok(Some(journal))
    }

    fn save(&self, journal: &Journal) -> Result<()> {
        atomic_write(
            &checked_path(&self.state, "host.json")?,
            &serde_json::to_vec(journal)?,
        )
    }

    fn security_floor(&self, journal: &Journal) -> Result<Option<Version>> {
        journal
            .security_envelope
            .as_ref()
            .map(|envelope| {
                let release = self.release(envelope)?;
                let minimum = release
                    .manifest()
                    .minimum_host_version
                    .as_ref()
                    .ok_or("security floor lacks signed minimum version")?;
                Ok(Version::parse(minimum)?)
            })
            .transpose()
    }

    fn transaction_path(
        &self,
        release: &VerifiedRelease,
        kind: &str,
        relative: &str,
    ) -> Result<PathBuf> {
        checked_path(
            &self.state,
            &format!(
                "transactions/{}/{kind}/{relative}",
                release.directory_name()
            ),
        )
    }

    /// The whole candidate and rollback inventory are durable before the installation changes.
    /// `staged_root` is the release root returned by Store::verify_staged, not a download folder.
    pub fn prepare(
        &self,
        guard: &QuiescenceGuard,
        release: &VerifiedRelease,
        staged_root: &Path,
        host_version: &str,
        now: u64,
    ) -> Result<()> {
        self.guard(guard)?;
        self.prepare_release(release, staged_root, host_version, now)
    }

    /// Copy and verify the transaction files before interrupting any sessions. The request
    /// lease serializes preparers, while shared activity excludes replacement and rollback.
    pub fn prepare_requested(
        &self, owner: &Lease, release: &VerifiedRelease, staged_root: &Path,
        host_version: &str, now: u64,
    ) -> Result<()> {
        if !owner.holds(&self.state.join("request.lock")) {
            return Err("update request lease belongs to a different installation".into());
        }
        let _activity = ActivityGate::open(&self.state)?.enter()?;
        self.prepare_release(release, staged_root, host_version, now)
    }

    fn prepare_release(
        &self, release: &VerifiedRelease, staged_root: &Path, host_version: &str, now: u64,
    ) -> Result<()> {
        let release = VerifiedRelease::verify_with_key(
            release.bytes(),
            &self.public_key,
            &self.platform,
            now,
        )?;
        release.compatible_with(host_version, 1)?;
        let files = host_files(&release)?;
        let previous = self
            .journal()?
            .ok_or("enroll the signed installed baseline before preparing a host update")?;
        let security_envelope = previous.security_envelope.clone();
        if let Some(floor) = self.security_floor(&previous)? {
            if Version::parse(&release.manifest().components[0].version)? < floor {
                return Err("host release is below the established minimum safe version".into());
            }
        }
        let previous_envelope = {
            let old = self.release(&previous.envelope)?;
            if !permits_sequence(&previous, &old, &release) {
                return Err("host release replay, equivocation, or quarantined retry".into());
            }
            if previous.phase == HostPhase::Prepared && old.digest() == release.digest() {
                return Ok(());
            }
            match previous.phase {
                HostPhase::Committed => Some(previous.envelope),
                HostPhase::RolledBack => previous.previous_envelope,
                _ => {
                    return Err(
                        "recover the unfinished host transaction before preparing another".into(),
                    )
                }
            }
        };
        let original_version = match &previous_envelope {
            Some(envelope) => {
                let previous = self.release(envelope)?;
                for (relative, entry) in host_files(&previous)? {
                    verify_file(
                        &checked_path(&self.root, &relative)?,
                        &entry.sha256,
                        entry.size,
                    )?;
                }
                previous.manifest().components[0].version.clone()
            }
            None => {
                Version::parse(host_version)?;
                host_version.to_owned()
            }
        };
        let mut inventory = files.clone();
        if let Some(previous) = &previous_envelope {
            inventory.extend(host_files(&self.release(previous)?)?);
        }
        validate_inventory(&inventory)?;
        let mut originals = BTreeMap::new();
        for relative in inventory.keys() {
            let target = checked_path(&self.root, relative)?;
            let original = match fs::metadata(&target) {
                Ok(metadata) if metadata.is_file() => {
                    let (sha256, size) = file_identity(&target)?;
                    let backup = self.transaction_path(&release, "backup", relative)?;
                    copy_verified(&target, &backup, &sha256, size)?;
                    Some(Original { sha256, size })
                }
                Ok(_) => return Err("host destination is not a regular file".into()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            originals.insert(relative.clone(), original);
        }
        for (relative, entry) in files {
            let source = checked_path(staged_root, &format!("host/{relative}"))?;
            let candidate = self.transaction_path(&release, "candidate", &relative)?;
            copy_verified(&source, &candidate, &entry.sha256, entry.size)?;
        }
        self.save(&Journal {
            phase: HostPhase::Prepared,
            envelope: std::str::from_utf8(release.bytes())?.into(),
            previous_envelope,
            security_envelope,
            original_version,
            manual_rollback: false,
            originals,
        })
    }

    pub fn apply(&self, guard: &QuiescenceGuard) -> Result<()> {
        self.guard(guard)?;
        let mut journal = self.journal()?.ok_or("no prepared host transaction")?;
        if journal.phase != HostPhase::Prepared {
            return Err("host transaction is not prepared".into());
        }
        let release = self.release(&journal.envelope)?;
        let files = host_files(&release)?;
        // A repair/install outside this transaction must not be silently overwritten.
        self.verify_originals(&journal)?;
        for (relative, entry) in &files {
            verify_file(
                &self.transaction_path(&release, "candidate", relative)?,
                &entry.sha256,
                entry.size,
            )?;
        }
        journal.phase = HostPhase::Applying;
        self.save(&journal)?;
        for (relative, entry) in &files {
            self.install_file(&release, relative, entry)
                .map_err(|error| format!("install {relative}: {error}"))?;
        }
        for relative in journal
            .originals
            .keys()
            .filter(|path| !files.keys().any(|next| next.eq_ignore_ascii_case(path)))
        {
            remove_if_present(&checked_path(&self.root, relative)?)?;
        }
        journal.phase = HostPhase::AwaitingHealth;
        self.save(&journal)
    }

    fn install_file(
        &self,
        release: &VerifiedRelease,
        relative: &str,
        entry: &FileEntry,
    ) -> Result<()> {
        copy_verified(
            &self.transaction_path(release, "candidate", relative)?,
            &checked_path(&self.root, relative)?,
            &entry.sha256,
            entry.size,
        )
    }

    /// Call only after the independent supervisor has matched a successful new-host startup
    /// to this digest. Copying files or merely launching a process is not a health confirmation.
    pub fn confirm_started(&self, guard: &QuiescenceGuard, digest: &str) -> Result<()> {
        self.guard(guard)?;
        let mut journal = self
            .journal()?
            .ok_or("no host transaction awaiting health")?;
        let release = self.release(&journal.envelope)?;
        if journal.phase != HostPhase::AwaitingHealth || release.digest() != digest {
            return Err("startup confirmation does not match pending host transaction".into());
        }
        for (relative, entry) in host_files(&release)? {
            verify_file(
                &checked_path(&self.root, &relative)?,
                &entry.sha256,
                entry.size,
            )?;
        }
        if let Some(minimum) = &release.manifest().minimum_host_version {
            let minimum = Version::parse(minimum)?;
            if self
                .security_floor(&journal)?
                .is_none_or(|previous| minimum > previous)
            {
                journal.security_envelope = Some(journal.envelope.clone());
            }
        }
        // Health confirmation and advancement of the floor use the same durable record.
        journal.phase = HostPhase::Committed;
        self.save(&journal)
    }

    /// Retryable after interruption at any file. The journal is retained until every original
    /// file has been restored; a locked destination cannot be reported as a successful recovery.
    pub fn recover(&self, guard: &QuiescenceGuard) -> Result<bool> {
        self.guard(guard)?;
        let Some(mut journal) = self.journal()? else {
            return Ok(false);
        };
        if !matches!(
            journal.phase,
            HostPhase::Applying | HostPhase::AwaitingHealth
        ) {
            return Ok(false);
        }
        if let Some(minimum) = self.security_floor(&journal)? {
            if Version::parse(&journal.original_version)? < minimum {
                return Err(
                    "no rollback target satisfies the established minimum safe version".into(),
                );
            }
        }
        let release = self.release(&journal.envelope)?;
        // Validate all rollback material before changing even the first destination.
        for (relative, original) in &journal.originals {
            if let Some(original) = original {
                verify_file(
                    &self.transaction_path(&release, "backup", relative)?,
                    &original.sha256,
                    original.size,
                ).map_err(|error| format!("verify rollback backup {relative}: {error}"))?;
            }
        }
        for (relative, original) in &journal.originals {
            let target = checked_path(&self.root, relative)?;
            match original {
                Some(original) if verify_file(&target, &original.sha256, original.size).is_ok() => (),
                Some(original) => copy_verified(
                    &self.transaction_path(&release, "backup", relative)?,
                    &target,
                    &original.sha256,
                    original.size,
                ).map_err(|error| format!("restore {relative}: {error}"))?,
                None => remove_if_present(&target)?,
            }
        }
        self.verify_originals(&journal)?;
        journal.phase = HostPhase::RolledBack;
        self.save(&journal).map_err(|error| format!("record verified rollback: {error}"))?;
        Ok(true)
    }

    fn verify_originals(&self, journal: &Journal) -> Result<()> {
        for (relative, original) in &journal.originals {
            let target = checked_path(&self.root, relative)?;
            match original {
                Some(original) => verify_file(&target, &original.sha256, original.size)?,
                None if target.exists() => {
                    return Err("host installation changed after preparation".into())
                }
                None => (),
            }
        }
        Ok(())
    }
}

fn permits_sequence(journal: &Journal, previous: &VerifiedRelease, candidate: &VerifiedRelease) -> bool {
    candidate.manifest().sequence > previous.manifest().sequence
        || (candidate.digest() == previous.digest()
            && (journal.phase == HostPhase::Prepared
                || (journal.phase == HostPhase::RolledBack && journal.manual_rollback)))
}

fn host_files(release: &VerifiedRelease) -> Result<BTreeMap<String, FileEntry>> {
    let components = &release.manifest().components;
    if components.len() != 1
        || components[0].kind != ComponentKind::Host
        || components[0].id != "host"
    {
        return Err("host transaction requires one complete host component".into());
    }
    let mut files = BTreeMap::new();
    for file in &components[0].files {
        if file.path.split('/').any(|name| {
            name.eq_ignore_ascii_case(STATE_DIRECTORY)
                || name.to_ascii_lowercase().starts_with(".neardesk-copy-")
        }) {
            return Err("host payload cannot replace update recovery state".into());
        }
        files.insert(file.path.clone(), file.clone());
    }
    Ok(files)
}

fn validate_inventory(files: &BTreeMap<String, FileEntry>) -> Result<()> {
    let paths: BTreeSet<_> = files.keys().map(|path| path.to_ascii_lowercase()).collect();
    for path in &paths {
        let mut parent = path.as_str();
        while let Some((next, _)) = parent.rsplit_once('/') {
            if paths.contains(next) {
                return Err("host update cannot change a managed file into a directory".into());
            }
            parent = next;
        }
    }
    Ok(())
}

fn file_identity(path: &Path) -> Result<(String, u64)> {
    let mut file = File::open(path)?;
    let mut digest = Context::new(&SHA256);
    let mut size = 0;
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > 512 * 1024 * 1024 {
            return Err("host file exceeds size limit".into());
        }
        digest.update(&buffer[..count]);
    }
    Ok((crate::manifest::encode_hex(digest.finish().as_ref()), size))
}

fn verify_file(path: &Path, digest: &str, size: u64) -> Result<()> {
    let (actual, length) = file_identity(path)?;
    if actual != digest || length != size {
        return Err("host file hash or size mismatch".into());
    }
    Ok(())
}

fn copy_verified(source: &Path, destination: &Path, digest: &str, size: u64) -> Result<()> {
    let parent = destination.parent().ok_or("host artifact has no parent")?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".neardesk-copy-{}-{}", std::process::id(), digest));
    let name = temporary
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("invalid temporary artifact name")?;
    checked_path(parent, name)?;
    let mut source = File::open(source)?;
    let mut output = File::create(&temporary)?;
    let copied = std::io::copy(&mut Read::by_ref(&mut source).take(size + 1), &mut output)?;
    if copied != size {
        return Err("host source size changed while copying".into());
    }
    output.flush()?;
    output.sync_all()?;
    drop(output);
    verify_file(&temporary, digest, size)?;
    crate::disk::replace(&temporary, destination)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => {
            #[cfg(unix)]
            if let Some(parent) = path.parent() {
                File::open(parent)?.sync_all()?;
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
