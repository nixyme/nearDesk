use super::{now, read, windows};
use neardesk_update::{
    atomic_write, checked_path, ActivityGate, ComponentKind, HostInstallation, ManagedHost, Result,
    Store, VerifiedRelease,
};
use ring::digest::{Context, SHA256};
use std::{fs, io::Read, path::Path};

pub fn verify(
    root: &Path,
    manifest: &Path,
    name: &str,
    verify_content: bool,
) -> Result<(VerifiedRelease, ManagedHost)> {
    let config = ManagedHost {
        activity_api: 1,
        service: name.to_owned(),
        executable: format!("{name}.exe"),
        library: "neardesk.dll".into(),
    };
    config.validate()?;
    let release = VerifiedRelease::verify(
        &read(manifest, neardesk_update::MAX_MANIFEST_BYTES)?,
        "windows-x86_64",
        now()?,
    )?;
    HostInstallation::validate_payload(&release)?;
    let components = &release.manifest().components;
    if components.len() != 1
        || components[0].id != "host"
        || components[0].kind != ComponentKind::Host
        || !components[0]
            .files
            .iter()
            .any(|file| file.path == config.executable)
        || !components[0]
            .files
            .iter()
            .any(|file| file.path == config.library)
    {
        return Err(
            "baseline must be a complete host release for this installation identity".into(),
        );
    }
    if verify_content {
        verify_installed(root, &release)?;
    } else {
        for entry in &components[0].files {
            checked_path(root, &entry.path)?;
        }
    }
    Ok((release, config))
}

pub(super) fn verify_installed(root: &Path, release: &VerifiedRelease) -> Result<()> {
    for entry in &release.manifest().components[0].files {
        let path = checked_path(root, &entry.path)?;
        let file = fs::File::open(path)?;
        if file.metadata()?.len() != entry.size {
            return Err("baseline artifact size mismatch".into());
        }
        let mut file = file.take(entry.size + 1);
        let mut hash = Context::new(&SHA256);
        let mut length = 0u64;
        let mut buffer = [0u8; 65536];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            length += count as u64;
            hash.update(&buffer[..count]);
        }
        let digest: String = hash
            .finish()
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if length != entry.size || digest != entry.sha256 {
            return Err("baseline artifact hash mismatch".into());
        }
    }
    Ok(())
}

pub fn enroll(root: &Path, release: &VerifiedRelease, config: &ManagedHost) -> Result<()> {
    let service = windows::Service::open(root, config)?;
    if service.running()? || !windows::processes(&root.join(&config.executable))?.is_empty() {
        return Err(
            "stop the old installation in the coordinated idle window before enrollment".into(),
        );
    }
    let host = HostInstallation::open(root, "windows-x86_64")?;
    let state = host.activity_directory();
    if checked_path(state, "managed.json")?.exists() {
        return Err("installation is already managed".into());
    }
    if !checked_path(state, "host-helper.exe")?.is_file()
        || !checked_path(state, "recovery-task.json")?.is_file()
    {
        return Err(
            "install the independent recovery executable and task before enrollment".into(),
        );
    }
    atomic_write(&checked_path(state, "enrolling")?, b"1")?;
    let guard = ActivityGate::open(state)?.quiesce()?;
    if !windows::processes(&root.join(&config.executable))?.is_empty() {
        return Err("installation restarted while enrollment was being prepared".into());
    }
    if host.phase()?.is_none() {
        host.adopt_installed(&guard, release, now()?)?;
    } else if !host
        .installed_release()?
        .is_some_and(|installed| installed.digest() == release.digest())
    {
        return Err("interrupted enrollment belongs to a different signed baseline".into());
    }
    let store = Store::open(&checked_path(state, "downloads")?)?;
    store.stage(release, |entry| {
        Ok(Box::new(fs::File::open(checked_path(root, &entry.path)?)?))
    })?;
    // Persist admission before publishing the managed marker, including the small
    // crash window between these writes. Health reporting can proceed after enrollment.
    atomic_write(
        &checked_path(state, "bootstrap-pending")?,
        release.digest().as_bytes(),
    )?;
    atomic_write(
        &checked_path(state, "managed.json")?,
        &serde_json::to_vec(config)?,
    )?;
    fs::remove_file(checked_path(state, "enrolling")?)?;
    Ok(())
}
