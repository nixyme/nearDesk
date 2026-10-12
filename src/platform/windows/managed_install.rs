use hbb_common::{anyhow::anyhow, bail, ResultType};
use neardesk_update::VerifiedRelease;
use std::{
    fs,
    io::Read,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) struct Commands {
    pub before_service: String,
    pub after_service: String,
}

/// Only the public distribution carries this signed baseline. Existing installers keep
/// their original path; a managed installation must use its recoverable update flow.
pub(super) fn commands(
    source: &Path,
    destination: &Path,
    name: &str,
) -> ResultType<Option<Commands>> {
    let manifest = source.join("update-manifest.json");
    if !manifest.try_exists()? {
        return Ok(None);
    }
    if name != "NearDesk" {
        bail!("Public installer identity must be NearDesk");
    }
    if destination
        .join(".neardesk-update/managed.json")
        .try_exists()?
    {
        bail!("NearDesk is already installed; use Settings to update it");
    }
    if destination != Path::new(&super::get_default_install_path()) {
        bail!("Public NearDesk installs into its canonical directory");
    }
    let program_files = Path::new(&super::get_default_install_path())
        .parent()
        .ok_or_else(|| anyhow!("Program Files path is missing"))?
        .to_owned();
    let root_text = destination.to_string_lossy().to_ascii_lowercase();
    let prefix = format!("{}\\", program_files.to_string_lossy().to_ascii_lowercase());
    if !root_text.starts_with(&prefix)
        || destination
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        bail!("Public installation must be beneath Program Files");
    }
    let mut bytes = Vec::new();
    fs::File::open(&manifest)?
        .take(neardesk_update::MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    let release = VerifiedRelease::verify(
        &bytes,
        "windows-x86_64",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    )
    .map_err(|e| anyhow!("Invalid public installation manifest: {e}"))?;
    neardesk_update::HostInstallation::validate_payload(&release).map_err(|e| anyhow!("{e}"))?;
    if !release.manifest().components[0]
        .files
        .iter()
        .any(|f| f.path == "neardesk-update-host.exe")
    {
        bail!("Public installation does not contain a signed update helper");
    }
    let root = destination
        .to_str()
        .ok_or_else(|| anyhow!("Installation path is not Unicode"))?;
    super::validate_install_value(root)?;
    Ok(Some(Commands {
        before_service: format!(
            "\"{root}\\neardesk-update-host.exe\" --verify-bundle \"{root}\" \"{root}\\update-manifest.json\" NearDesk || exit /b 1\r\n\
             if not exist \"{root}\\.neardesk-update\" md \"{root}\\.neardesk-update\"\r\n\
             > \"{root}\\.neardesk-update\\enrolling\" echo 1\r\nif errorlevel 1 exit /b 1"
        ),
        after_service: format!(
            "\"{root}\\neardesk-update-host.exe\" --bootstrap-install \"{root}\" \"{root}\\update-manifest.json\" NearDesk || exit /b 1"
        ),
    }))
}

pub(super) fn uninstall_commands(name: &str) -> String {
    if name != "NearDesk" {
        return String::new();
    }
    format!("schtasks /Query /TN {name}-update-recovery > nul 2>&1 && (schtasks /End /TN {name}-update-recovery > nul 2>&1 & schtasks /Delete /TN {name}-update-recovery /F > nul 2>&1)")
}

/// SCM inherits machine-level environment, which may retain a development identity.
/// Pin the identity actually registered by this installer before either service starts.
pub(super) fn service_identity_commands(name: &str) -> &'static str {
    if name == "NearDesk" {
        r#"reg add "HKLM\SYSTEM\CurrentControlSet\Services\NearDesk" /v Environment /t REG_MULTI_SZ /d "RUSTDESK_APP_NAME=NearDesk" /f || exit /b 1"#
    } else {
        ""
    }
}

/// Stage only signed inventory entries in the elevated runner's protected directory.
/// The installed verifier checks that copy before its new helper is executed.
pub(super) fn upgrade_commands(source: &Path, destination: &Path, name: &str) -> ResultType<Option<String>> {
    if name != "NearDesk" || !destination.join(".neardesk-update/managed.json").is_file() {
        return Ok(None);
    }
    if destination != Path::new(&super::get_default_install_path()) {
        bail!("NearDesk upgrades use the existing canonical installation directory");
    }
    let bytes = fs::read(source.join("update-manifest.json"))?;
    let release = VerifiedRelease::verify(&bytes, "windows-x86_64", SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
        .map_err(|e| anyhow!("Invalid installation manifest: {e}"))?;
    neardesk_update::HostInstallation::validate_payload(&release).map_err(|e| anyhow!("{e}"))?;
    let root = destination.to_str().ok_or_else(|| anyhow!("Installation path is not Unicode"))?;
    super::validate_install_value(root)?;
    let stage = r"%RUSTDESK_OUTPUT_DIR%\bundle";
    let mut commands = format!("md \"{stage}\" || exit /b 1\r\n");
    for file in &release.manifest().components[0].files {
        let source_path = source.join(&file.path);
        // cmd.exe COPY does not accept mixed separators in a quoted source path.
        let source_text = source_path.to_str().ok_or_else(|| anyhow!("Bundle path is not Unicode"))?
            .replace('/', "\\");
        super::validate_install_value(&source_text)?;
        let relative = file.path.replace('/', "\\");
        super::validate_install_value(&relative)?;
        if let Some((parent, _)) = relative.rsplit_once('\\') {
            commands.push_str(&format!("if not exist \"{stage}\\{parent}\" md \"{stage}\\{parent}\"\r\n"));
        }
        commands.push_str(&format!("copy /b /y \"{source_text}\" \"{stage}\\{relative}\" > nul || exit /b 1\r\n"));
    }
    let manifest = source.join("update-manifest.json");
    let manifest = manifest.to_str().ok_or_else(|| anyhow!("Manifest path is not Unicode"))?;
    super::validate_install_value(manifest)?;
    commands.push_str(&format!(
        "copy /b /y \"{manifest}\" \"{stage}\\update-manifest.json\" > nul || exit /b 1\r\n\
         \"{root}\\neardesk-update-host.exe\" --verify-bundle \"{stage}\" \"{stage}\\update-manifest.json\" NearDesk || exit /b 1\r\n\
         \"{stage}\\neardesk-update-host.exe\" --install-update \"{root}\" \"{stage}\" || exit /b 1"));
    Ok(Some(commands))
}
