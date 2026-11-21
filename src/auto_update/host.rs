use neardesk_update::{
    atomic_write, checked_path, ComponentKind, HostInstallation, HostRequest, Lease, ManagedHost,
    Result, VerifiedRelease,
};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
};

pub struct InstalledHost {
    pub sequence: u64,
    pub digest: String,
    pub version: String,
    pub previous_version: Option<String>,
    pub can_rollback: bool,
}

fn installation() -> Result<Option<(HostInstallation, ManagedHost, PathBuf)>> {
    let Some(state) = super::activity::managed_directory().map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let root = state
        .parent()
        .ok_or("missing managed install root")?
        .to_owned();
    let config = ManagedHost::read(&state)?;
    let host = HostInstallation::open(&root, &super::platform())?;
    Ok(Some((host, config, root)))
}

pub fn installed() -> Result<Option<InstalledHost>> {
    let Some((host, _, _)) = installation()? else {
        return Ok(None);
    };
    let Some(release) = host.installed_release()? else {
        return Ok(None);
    };
    let can_rollback = host.can_rollback()?;
    Ok(Some(InstalledHost {
        sequence: release.manifest().sequence,
        digest: release.digest().to_owned(),
        version: release.manifest().components[0].version.clone(),
        previous_version: if can_rollback {
            host.previous_version()?
        } else {
            None
        },
        can_rollback,
    }))
}

pub fn supports(release: &VerifiedRelease) -> Result<bool> {
    let components = &release.manifest().components;
    if components.len() != 1
        || components[0].id != "host"
        || components[0].kind != ComponentKind::Host
    {
        return Ok(false);
    }
    let Some((host, config, _)) = installation()? else {
        return Ok(false);
    };
    Ok(host.phase()?.is_some()
        && checked_path(host.activity_directory(), "host-helper.exe")?.is_file()
        && components[0]
            .files
            .iter()
            .any(|file| file.path == config.executable)
        && components[0]
            .files
            .iter()
            .any(|file| file.path == config.library))
}

pub fn requested() -> Result<bool> {
    Ok(installation()?
        .is_some_and(|(host, _, _)| host.activity_directory().join("request.json").exists()))
}

fn action_result() -> Result<Option<serde_json::Value>> {
    use std::io::Read;
    let Some((host, _, _)) = installation()? else {
        return Ok(None);
    };
    let path = checked_path(host.activity_directory(), "result.json")?;
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(8193).read_to_end(&mut bytes)?;
    if bytes.len() > 8192 {
        return Err("host result exceeds size limit".into());
    }
    Ok(Some(serde_json::from_slice(&bytes)?))
}

pub fn action_error() -> Result<Option<String>> {
    Ok(action_result()?.and_then(|receipt| {
        receipt.get("error").and_then(|value| value.as_str()).map(str::to_owned)
    }))
}

pub fn failed_digest() -> Result<Option<String>> {
    Ok(action_result()?.and_then(|receipt| {
        receipt.get("error").and_then(|value| value.as_str())?;
        receipt.get("digest").and_then(|value| value.as_str()).map(str::to_owned)
    }))
}

pub fn queue(request: HostRequest) -> Result<()> {
    if !crate::is_server() {
        return Err("only the managed service can request host replacement".into());
    }
    let (host, _, root) = installation()?.ok_or("host update support is not installed")?;
    let state = host.activity_directory();
    let helper = checked_path(state, "host-helper.exe")?;
    if !helper.is_file() {
        return Err("independent host recovery program is missing".into());
    }
    let owner = Lease::acquire(&checked_path(state, "request.lock")?)?;
    if checked_path(state, "request.json")?.exists() {
        return Err(
            "a host update request is already waiting for the installation to become idle".into(),
        );
    }
    atomic_write(
        &checked_path(state, "result.json")?,
        b"{\"state\":\"queued\",\"error\":null}",
    )?;
    atomic_write(
        &checked_path(state, "request.json")?,
        &serde_json::to_vec(&request)?,
    )?;
    let output = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(checked_path(state, "helper.log")?)?;
    // The registered recovery task also retries an interrupted accepted request. Launching
    // this protected helper immediately avoids waiting for that periodic recovery tick.
    drop(owner);
    Command::new(helper)
        .arg("--run")
        .arg(root)
        .stdin(Stdio::null())
        .stdout(Stdio::from(output.try_clone()?))
        .stderr(Stdio::from(output))
        .spawn()?;
    Ok(())
}

/// A committed signed host release owns its recovery helper too. Refresh only after
/// the previous updater relinquishes its request lease; never replace a running helper.
pub(super) fn refresh_recovery_helper() -> Result<()> {
    use std::{io::Read, sync::Mutex};
    static REFRESHED: Mutex<String> = Mutex::new(String::new());
    if !crate::is_server() || crate::get_app_name() != "NearDesk" {
        return Ok(());
    }
    let Some((host, _, root)) = installation()? else { return Ok(()) };
    let state = host.activity_directory();
    let owner = Lease::acquire(&checked_path(state, "request.lock")?)?;
    let release = host.installed_release()?.ok_or("no committed helper baseline")?;
    let entry = release.manifest().components[0].files.iter()
        .find(|entry| entry.path == "neardesk-update-host.exe")
        .ok_or("signed recovery helper is missing from the installed release")?;
    let destination = checked_path(state, "host-helper.exe")?;
    let mut refreshed = REFRESHED.lock().unwrap();
    if *refreshed == entry.sha256 && destination.is_file() {
        return Ok(());
    }
    if entry.size > 16 * 1024 * 1024 { return Err("recovery helper exceeds size limit".into()) }
    let mut bytes = Vec::new();
    fs::File::open(checked_path(&root, &entry.path)?)?.take(entry.size + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != entry.size || neardesk_update::sha256(&bytes) != entry.sha256 {
        return Err("installed recovery helper differs from its signed release".into());
    }
    let existing_matches = fs::metadata(&destination).is_ok_and(|m| m.len() == entry.size)
        && fs::read(&destination).is_ok_and(|b| neardesk_update::sha256(&b) == entry.sha256);
    if !existing_matches {
        atomic_write(&destination, &bytes)?;
    }
    *refreshed = entry.sha256.clone();
    drop(owner);
    Ok(())
}
