use super::*;
use hbb_common::base64::{engine::general_purpose::STANDARD, Engine as _};

const WORKER: &str = include_str!("uninstall.ps1");
const POWERSHELL: &str = r"WindowsPowerShell\v1.0\powershell.exe";

fn encode_command(command: &str) -> String {
    let command = format!("$env:PSModulePath=$PSHOME+'\\Modules';{command}");
    STANDARD.encode(
        command
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )
}

fn ps_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn check_key(key: &str, name: &str) -> ResultType<()> {
    validate_install_app_name(name)?;
    if [false, true]
        .into_iter()
        .any(|wow| key == get_subkey(name, wow) || key == get_subkey(IS1, wow))
    {
        Ok(())
    } else {
        bail!("Unrecognized EXE registration for {name}")
    }
}

fn validated_root(root: &str) -> ResultType<&Path> {
    use std::path::{Component, Prefix};
    validate_install_value(root)?;
    let path = Path::new(root);
    let mut parts = path.components();
    if !matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        || !matches!(parts.next(), Some(Component::RootDir))
        || path.file_name().is_none()
        || !parts.all(|part| matches!(part, Component::Normal(_)))
        || root
            .split(['\\', '/'])
            .any(|s| s == "." || s == ".." || s.ends_with([' ', '.']))
    {
        bail!("Unsafe installation directory: {root}")
    }
    Ok(path)
}

fn owned_root(key: &str, name: &str) -> ResultType<String> {
    check_key(key, name)?;
    if !get_reg_string_of(key, "DisplayName")?.is_some_and(|v| v.eq_ignore_ascii_case(name)) {
        bail!("Missing or mismatched product registration for {name}");
    }
    let root = get_reg_string_of(key, "InstallLocation")?
        .ok_or_else(|| anyhow!("Missing installation location for {name}"))?;
    let root = root.trim_end_matches('\\').to_owned();
    validated_root(&root)?;
    Ok(root)
}

// Both the Control Panel entry and the shortcut start a system process. It survives
// removal of the product image and returns the checked worker's actual exit status.
pub(super) struct Launcher {
    pub program: String,
    pub arguments: String,
    key: String,
    name: String,
}

impl Launcher {
    pub fn new(key: &str, name: &str) -> ResultType<Self> {
        check_key(key, name)?;
        let key = format!("Registry::{key}");
        let inner = encode_command(&format!(
            "$ErrorActionPreference='Stop';try{{$k=Get-Item {}; & ([ScriptBlock]::Create($k.GetValue('UninstallWorker'))) $k.PSPath {} Remove 0;exit 0}}catch{{[Console]::Error.WriteLine($_);exit 1}}",
            ps_literal(&key), ps_literal(name)
        ));
        let arguments = format!(
            "-NoLogo -NoProfile -Command \"try{{$p=Start-Process -FilePath (Join-Path ([Environment]::SystemDirectory) '{}') -Verb RunAs -ArgumentList '-NoLogo -NoProfile -EncodedCommand {inner}' -PassThru -Wait -ErrorAction Stop;exit $p.ExitCode}}catch{{[Console]::Error.WriteLine($_);exit 1}}\"",
            POWERSHELL
        );
        let program = installer_shell::get_system_executable(POWERSHELL)?
            .to_string_lossy()
            .into_owned();
        Ok(Self {
            key,
            name: name.into(),
            program,
            arguments,
        })
    }

    fn commands(&self, mode: &str, skip: u32) -> String {
        let script = format!(
            "$ErrorActionPreference='Stop';try {{ & ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String([IO.File]::ReadAllText((Join-Path $env:RUSTDESK_OUTPUT_DIR 'uninstall.b64')))))) {} {} {mode} {skip};exit 0 }} catch {{ [Console]::Error.WriteLine($_);exit 1 }}",
            ps_literal(&self.key), ps_literal(&self.name)
        );
        format!(
            "{}\r\n\"{}\" -NoProfile -EncodedCommand {} || exit /b 1",
            stage_worker(),
            self.program,
            encode_command(&script)
        )
    }

    pub fn register(&self, root: &str, inventory: bool) -> ResultType<String> {
        validated_root(root)?;
        let full = format!("\"{}\" {}", self.program, self.arguments);
        let script = format!(
            "$ErrorActionPreference='Stop';try {{$k=Get-Item -LiteralPath {};if($k.GetValue('InstallLocation') -ine {}){{throw 'InstallLocation changed'}};$worker=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String([IO.File]::ReadAllText((Join-Path $env:RUSTDESK_OUTPUT_DIR 'uninstall.b64'))));{};Set-ItemProperty -LiteralPath $k.PSPath -Name UninstallWorker -Value $worker;Set-ItemProperty -LiteralPath $k.PSPath -Name UninstallString -Value {};exit 0}}catch{{[Console]::Error.WriteLine($_);exit 1}}",
            ps_literal(&self.key), ps_literal(root),
            if inventory { format!("& ([scriptblock]::Create($worker)) $k.PSPath {} Inventory 0", ps_literal(&self.name)) } else { String::new() },
            ps_literal(&full)
        );
        // Keep even long shortcut arguments and Unicode paths below cmd's line limit.
        let encoded = encode_command(&script);
        Ok(format!("{}\r\n{}\r\n\"{}\" -NoProfile -Command \"try {{ & ([ScriptBlock]::Create([Text.Encoding]::Unicode.GetString([Convert]::FromBase64String([IO.File]::ReadAllText((Join-Path $env:RUSTDESK_OUTPUT_DIR 'register.b64')))))) }} catch {{exit 1}}\" || exit /b 1", stage_worker(), stage_encoded(&encoded, "register"), self.program))
    }
}

fn stage_encoded(encoded: &str, name: &str) -> String {
    installer_shell::write_base64_lines(&format!("%RUSTDESK_OUTPUT_DIR%\\{name}.b64"), encoded)
}

fn stage_worker() -> String {
    stage_encoded(&STANDARD.encode(WORKER.as_bytes()), "uninstall")
}

pub(super) fn prepare_install(target: &str, resume_fresh: bool) -> ResultType<String> {
    let path = validated_root(target)?;
    let key = get_valid_subkey();
    let name = crate::get_app_name();
    if let Some(root) = get_reg_string_of(&key, "InstallLocation")? {
        let owned = owned_root(&key, &name)?;
        if !owned.eq_ignore_ascii_case(target) || !path.join(format!("{name}.exe")).is_file() {
            bail!(
                "Existing {name} registration at {root} does not match the requested installation"
            );
        }
        return Ok(Launcher::new(&key, &name)?.commands("Stop", std::process::id()));
    }
    if !resume_fresh && path.try_exists()? && fs::read_dir(path)?.next().is_some() {
        bail!("Installation directory is not empty: {target}");
    }
    Ok(Launcher::new(&key, &name)?.commands("Fresh", std::process::id()))
}

pub(super) fn stop_installed() -> ResultType<()> {
    let key = get_valid_subkey();
    let name = crate::get_app_name();
    owned_root(&key, &name)?;
    run_cmds(
        Launcher::new(&key, &name)?.commands("Stop", std::process::id()),
        false,
        "before_uninstall",
    )
}

pub(super) fn remove() -> ResultType<()> {
    let key = get_valid_subkey();
    let name = crate::get_app_name();
    validate_install_app_name(&name)?;
    let state = get_windows_installer_state(&key)?;
    if let Some(code) = get_msi_product_code(&key, state)? {
        get_msi_uninstall_subkey(&code)?;
        return run_cmds(build_msi_uninstall_command(&code), false, "uninstall_msi");
    }
    let root = owned_root(&key, &name)?;
    let launcher = Launcher::new(&key, &name)?;
    // Migrate old registrations before touching files. A failed removal can be
    // retried from Installed Apps even after the old application image is gone.
    run_cmds(
        launcher.register(&root, false)?,
        false,
        "register_uninstall",
    )?;
    let current = std::env::current_exe()?.canonicalize()?;
    if Path::new(&root)
        .canonicalize()
        .is_ok_and(|p| current.starts_with(p))
    {
        // The mapped image prevents synchronous deletion. Hand off to the newly
        // registered independent uninstaller and report pending to CLI callers.
        let worker = encode_command(&format!(
            "$ErrorActionPreference='Stop';try {{$p=Get-Process -Id {} -ErrorAction SilentlyContinue;if($p -and !$p.WaitForExit(30000)){{throw 'Uninstall caller did not exit'}};$k=Get-Item {}; & ([ScriptBlock]::Create($k.GetValue('UninstallWorker'))) $k.PSPath {} Remove 0;exit 0}}catch{{[Console]::Error.WriteLine($_);exit 1}}",
            std::process::id(), ps_literal(&launcher.key), ps_literal(&name)));
        let command = format!(
            "start \"\" \"{}\" -NoProfile -EncodedCommand {worker} || exit /b 1",
            launcher.program
        );
        run_cmds(command, false, "start_uninstall")?;
        std::process::exit(997); // ERROR_IO_PENDING
    }
    run_cmds(
        launcher.commands("Remove", std::process::id()),
        false,
        "uninstall",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uninstall_rejects_ambiguous_roots_and_foreign_keys() {
        for root in [
            r"C:\",
            r"..\NearDesk",
            r"C:\app\..\Windows",
            r"\\host\share\app",
            r"C:\Apps.\NearDesk",
        ] {
            assert!(validated_root(root).is_err(), "{root}");
        }
        assert!(validated_root(r"C:\Program Files\NearDesk").is_ok());
        assert!(check_key(&get_subkey("RustDesk", false), "NearDesk").is_err());
    }

    #[test]
    fn uninstall_worker_preserves_user_files_and_retries_locked_files() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR"));
        let temp = std::env::temp_dir();
        let fixture = base.join("src/platform/windows/tests/uninstall.ps1");
        let worker = base.join("src/platform/windows/uninstall.ps1");
        let command = format!("$ErrorActionPreference='Stop'; & ([ScriptBlock]::Create([IO.File]::ReadAllText({}))) {} {}",
            ps_literal(&fixture.to_string_lossy()), ps_literal(&worker.to_string_lossy()), ps_literal(&temp.to_string_lossy()));
        let result =
            std::process::Command::new(installer_shell::get_system_executable(POWERSHELL).unwrap())
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-EncodedCommand",
                    &encode_command(&command),
                ])
                .output()
                .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn staged_worker_is_complete_and_within_cmd_limits() {
        let cmds = stage_worker();
        assert!(cmds.lines().all(|line| line.len() < 2048));
        let joined: String = cmds
            .lines()
            .map(|line| line.split_once(" echo ").unwrap().1)
            .collect();
        assert_eq!(STANDARD.decode(joined).unwrap(), WORKER.as_bytes());
    }
}
