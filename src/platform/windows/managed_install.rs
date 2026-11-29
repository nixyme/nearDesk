use hbb_common::{anyhow::anyhow, bail, ResultType};
use neardesk_update::VerifiedRelease;
use std::{
    fs,
    io::Read,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) struct Commands {
    pub resume_fresh: bool,
    pub size_kib: u64,
    pub stage: String,
    pub publish: String,
    pub before_service: String,
    pub after_service: String,
}

const MANIFEST: &str = "update-manifest.json";
const HELPER: &str = "neardesk-update-host.exe";
const STAGE: &str = r"%RUSTDESK_OUTPUT_DIR%\bundle";
const VERIFIER: &str = r"%RUSTDESK_OUTPUT_DIR%\neardesk-update-host.exe";

pub(super) fn canonical_setup_path() -> ResultType<Option<String>> {
    if crate::get_app_name() != "NearDesk" {
        return Ok(None);
    }
    let program_files = super::installer_shell::get_known_folder(
        &windows::Win32::UI::Shell::FOLDERID_ProgramFiles,
    )?;
    Ok(Some(
        program_files
            .join("NearDesk")
            .to_string_lossy()
            .into_owned(),
    ))
}

fn read_release(source: &Path) -> ResultType<(VerifiedRelease, String)> {
    let mut bytes = Vec::new();
    fs::File::open(source.join(MANIFEST))?
        .take(neardesk_update::MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    let release = VerifiedRelease::verify(
        &bytes,
        "windows-x86_64",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    )
    .map_err(|e| anyhow!("Invalid NearDesk installation manifest: {e}"))?;
    neardesk_update::HostInstallation::validate_payload(&release).map_err(|e| anyhow!("{e}"))?;
    Ok((release, neardesk_update::sha256(&bytes)))
}

fn stage_files(source: &Path, release: &VerifiedRelease) -> ResultType<String> {
    let mut commands =
        format!("cd /d \"%RUSTDESK_OUTPUT_DIR%\" || exit /b 1\r\nmd \"{STAGE}\" || exit /b 1\r\n");
    let source = source
        .to_str()
        .ok_or_else(|| anyhow!("Installation path is not Unicode"))?;
    super::validate_install_value(source)?;
    for relative in release.manifest().components[0]
        .files
        .iter()
        .map(|f| f.path.as_str())
        .chain(std::iter::once(MANIFEST))
    {
        let relative = relative.replace('/', "\\");
        super::validate_install_value(&relative)?;
        if let Some((parent, _)) = relative.rsplit_once('\\') {
            commands.push_str(&format!(
                "if not exist \"{STAGE}\\{parent}\\.\" md \"{STAGE}\\{parent}\" || exit /b 1\r\n"
            ));
        }
        commands.push_str(&format!(
            "copy /b /y \"{source}\\{relative}\" \"{STAGE}\\{relative}\" >nul || exit /b 1\r\n"
        ));
    }
    Ok(commands)
}

// The elevated batch is authenticated by installer_handoff. Anchor the clean
// verifier and the exact manifest to the signed inventory before running them.
fn require_hash(path: &str, expected: &str) -> String {
    let spaced = expected
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| std::str::from_utf8(pair).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" *");
    format!("\"%SystemRoot%\\System32\\certutil.exe\" -hashfile \"{path}\" SHA256 > \"%RUSTDESK_OUTPUT_DIR%\\hash.txt\" || exit /b 1\r\n\
             \"%SystemRoot%\\System32\\findstr.exe\" /r /i /x /c:\"{spaced}\" \"%RUSTDESK_OUTPUT_DIR%\\hash.txt\" >nul || exit /b 1\r\n")
}

fn helper_hash(release: &VerifiedRelease) -> ResultType<&str> {
    release.manifest().components[0]
        .files
        .iter()
        .find(|file| file.path == HELPER)
        .map(|file| file.sha256.as_str())
        .ok_or_else(|| anyhow!("Installation does not contain a signed update helper"))
}

fn verified_stage(
    source: &Path,
    release: &VerifiedRelease,
    envelope_hash: &str,
) -> ResultType<String> {
    neardesk_update::HostInstallation::verify_files(source, release).map_err(|e| anyhow!("{e}"))?;
    let mut stage = stage_files(source, release)?;
    stage.push_str(&format!(
        "copy /b /y \"{STAGE}\\{HELPER}\" \"{VERIFIER}\" >nul || exit /b 1\r\n"
    ));
    stage.push_str(&require_hash(VERIFIER, helper_hash(release)?));
    stage.push_str(&require_hash(
        &format!(r"{STAGE}\{MANIFEST}"),
        envelope_hash,
    ));
    stage.push_str(&format!("\"{VERIFIER}\" --verify-bundle \"{STAGE}\" \"{STAGE}\\{MANIFEST}\" NearDesk || exit /b 1\r\n"));
    Ok(stage)
}

const MARKER: &str = ".neardesk-update/fresh-installing";

fn assert_protected(root: &str) -> String {
    // Inherited Program Files ACLs may grant CREATOR OWNER rights on descendants.
    // Check the owner and effective (non-inherit-only) grants on every actual object.
    use hbb_common::base64::{engine::general_purpose::STANDARD, Engine as _};
    let script = include_str!("install_permissions.ps1");
    let encoded = STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    format!("set \"NEARDESK_VERIFY_ROOT={root}\"\r\n\"%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoProfile -NonInteractive -EncodedCommand {encoded} || exit /b 1\r\n")
}

pub(super) fn commands(
    source: &Path,
    destination: &Path,
    name: &str,
) -> ResultType<Option<Commands>> {
    if name != "NearDesk" {
        if name.eq_ignore_ascii_case("NearDesk") || source.join(MANIFEST).try_exists()? {
            bail!("Public installer identity must be NearDesk");
        }
        return Ok(None);
    }
    let canonical = canonical_setup_path()?
        .ok_or_else(|| anyhow!("Missing official installation directory"))?;
    if destination != Path::new(&canonical) {
        bail!("Public NearDesk installs into {canonical}");
    }
    let marker = neardesk_update::checked_path(destination, MARKER).map_err(|e| anyhow!("{e}"))?;
    let (release, envelope_hash) = read_release(source)?;
    let root = canonical.as_str();
    super::validate_install_value(root)?;
    let resume_fresh = destination.try_exists()? && fs::read_dir(destination)?.next().is_some();
    let mut stage = verified_stage(source, &release, &envelope_hash)?;
    let publish = if resume_fresh {
        let mut receipt = String::new();
        if marker.is_file() {
            fs::File::open(&marker)?.take(128).read_to_string(&mut receipt)?;
        }
        if receipt.trim() != envelope_hash {
            bail!("The existing directory does not belong to this unfinished NearDesk installation. Its contents were kept: {root}");
        }
        // An interrupted publication from this same signed release can be resumed.
        // Check permissions before the worker touches the old service or programs.
        stage.push_str(&assert_protected(root));
        stage.push_str(&require_hash(
            &format!(r"{root}\{MANIFEST}"),
            &envelope_hash,
        ));
        stage.push_str(&format!("\"{VERIFIER}\" --verify-bundle \"{root}\" \"{root}\\{MANIFEST}\" NearDesk || exit /b 1\r\n"));
        String::new()
    } else {
        // RD without /s removes only an empty destination, including on a racing install.
        let pending = format!("{root}.install-{}", uuid::Uuid::new_v4().simple());
        format!(
            "md \"{pending}\" || exit /b 1\r\n\
             xcopy \"{STAGE}\\*\" \"{pending}\" /E /H /Y /I >nul || goto :fresh_copy_failed\r\n\
             \"{VERIFIER}\" --verify-bundle \"{pending}\" \"{pending}\\{MANIFEST}\" NearDesk || goto :fresh_copy_failed\r\n\
             md \"{pending}\\.neardesk-update\" || goto :fresh_copy_failed\r\n\
             > \"{pending}\\.neardesk-update\\fresh-installing\" echo {envelope_hash}\r\nif errorlevel 1 goto :fresh_copy_failed\r\n\
             if exist \"{root}\\.\" rd \"{root}\" || goto :fresh_copy_failed\r\n\
             ren \"{pending}\" NearDesk || goto :fresh_copy_failed\r\n\
             goto :fresh_copy_complete\r\n:fresh_copy_failed\r\nrd /s /q \"{pending}\"\r\nexit /b 1\r\n:fresh_copy_complete\r\n")
    };
    Ok(Some(Commands {
        resume_fresh,
        size_kib: release.manifest().components[0].files.iter().map(|file| file.size).sum::<u64>() / 1024,
        stage, publish,
        before_service: format!("> \"{root}\\.neardesk-update\\enrolling\" echo 1\r\nif errorlevel 1 exit /b 1"),
        after_service: format!("\"{VERIFIER}\" --bootstrap-install \"{root}\" \"{root}\\{MANIFEST}\" NearDesk || exit /b 1\r\ndel /q \"{root}\\.neardesk-update\\fresh-installing\" || exit /b 1"),
    }))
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
pub(super) fn upgrade_commands(
    source: &Path,
    destination: &Path,
    name: &str,
) -> ResultType<Option<String>> {
    if name != "NearDesk" {
        return Ok(None);
    }
    if destination
        != Path::new(&canonical_setup_path()?.ok_or_else(|| anyhow!("Missing official directory"))?)
    {
        bail!("NearDesk upgrades use its canonical installation directory");
    }
    let marker = neardesk_update::checked_path(destination, ".neardesk-update/managed.json")
        .map_err(|e| anyhow!("{e}"))?;
    if !marker.is_file() {
        return Ok(None);
    }
    let (release, envelope_hash) = read_release(source)?;
    let root = destination
        .to_str()
        .ok_or_else(|| anyhow!("Installation path is not Unicode"))?;
    super::validate_install_value(root)?;
    let host = neardesk_update::HostInstallation::open(destination, "windows-x86_64")
        .map_err(|e| anyhow!("{e}"))?;
    let bootstrap_pending =
        neardesk_update::checked_path(destination, ".neardesk-update/bootstrap-pending")
            .map_err(|e| anyhow!("{e}"))?;
    if bootstrap_pending.try_exists()? {
        bail!("NearDesk is still confirming startup. Its recovery task will continue; retry setup after it finishes.");
    }
    let previous = host
        .installed_release()
        .map_err(|e| anyhow!("{e}"))?
        .ok_or_else(|| anyhow!("Missing committed NearDesk installation"))?;
    let mut commands = verified_stage(source, &release, &envelope_hash)?;
    // Retain independent validation with the committed helper, anchored to the
    // protected journal's verified release. Run it in a clean directory.
    let prior = r"%RUSTDESK_OUTPUT_DIR%\committed-helper.exe";
    commands.push_str(&format!(
        "copy /b /y \"{root}\\{HELPER}\" \"{prior}\" >nul || exit /b 1\r\n"
    ));
    commands.push_str(&require_hash(prior, helper_hash(&previous)?));
    commands.push_str(&format!(
        "\"{prior}\" --verify-bundle \"{STAGE}\" \"{STAGE}\\{MANIFEST}\" NearDesk || exit /b 1\r\n"));
    commands.push_str(&propagate_update_status(&format!(
        "\"{VERIFIER}\" --install-update \"{root}\" \"{STAGE}\"")));
    commands.push_str(&format!(
        "if exist \"{root}\\.neardesk-update\\fresh-installing\" del /q \"{root}\\.neardesk-update\\fresh-installing\""));
    Ok(Some(commands))
}

// Keep the helper's full Windows exit code across cmd's cleanup commands.
// Clear an inherited variable that could shadow cmd's dynamic ERRORLEVEL.
pub(super) fn propagate_update_status(command: &str) -> String {
    format!("set \"ERRORLEVEL=\"\r\n{command}\r\nif not \"%ERRORLEVEL%\"==\"0\" exit /b %ERRORLEVEL%\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn elevated_digest_check_rejects_changed_bytes_without_running_them() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("candidate.bin");
        fs::write(&file, b"verified bytes").unwrap();
        let commands = require_hash(
            r"%RUSTDESK_OUTPUT_DIR%\candidate.bin",
            &neardesk_update::sha256(b"verified bytes"),
        );
        let script = root.path().join("check.cmd");
        fs::write(&script, format!("@echo off\r\n{commands}exit /b 0\r\n")).unwrap();
        let check = || {
            Command::new(super::super::installer_shell::get_system_executable("cmd.exe").unwrap())
                .args(["/d", "/c"])
                .arg(&script)
                .env("RUSTDESK_OUTPUT_DIR", root.path())
                .status()
                .unwrap()
                .success()
        };
        assert!(check());
        fs::write(&file, b"changed bytes").unwrap();
        assert!(!check());
    }
}
