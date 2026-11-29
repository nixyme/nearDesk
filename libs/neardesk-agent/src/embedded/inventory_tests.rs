use super::WINDOWS_SCRIPT;
use serde_json::Value;
use std::{
    path::PathBuf,
    process::{Command, Output},
};

fn run(pnp_body: &str) -> Output {
    let prelude = format!(
        r#"function Get-PnpDevice {{
            param([switch]$PresentOnly, [string]$Class)
            {pnp_body}
            $found = @($devices | Where-Object {{ $_.Present -or -not $PresentOnly }} | Where-Object {{ -not $Class -or $_.Class -eq $Class }})
            if ($Class -and $found.Count -eq 0) {{ throw 'No matching PnP devices found' }}
            $found
        }}
        function Get-CimInstance {{ @() }}
        function Get-NetAdapter {{ @() }}
        "#
    );
    Command::new(
        PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
    )
    .args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &format!("{prelude}{WINDOWS_SCRIPT}"),
    ])
    .output()
    .unwrap()
}

#[test]
fn inventory_accepts_no_ports_and_includes_present_ftdi_ports() {
    let empty = run("$devices=@([pscustomobject]@{Class='Display';Present=$true})");
    assert!(
        empty.status.success(),
        "{}",
        String::from_utf8_lossy(&empty.stderr)
    );
    let value: Value = serde_json::from_slice(&empty.stdout).unwrap();
    assert_eq!(value["serial"], serde_json::json!([]));

    let ports = run(r#"$devices=@(
        [pscustomobject]@{Class='Ports';Present=$true;FriendlyName='USB Serial Port (COM9)';InstanceId='FTDIBUS\FIXTURE'},
        [pscustomobject]@{Class='Ports';Present=$true;FriendlyName='USB Serial Device (COM7)';InstanceId='USB\FIXTURE'},
        [pscustomobject]@{Class='Ports';Present=$false;FriendlyName='Disconnected (COM8)';InstanceId='USB\ABSENT'},
        [pscustomobject]@{Class='Ports';Present=$true;FriendlyName='Printer Port (LPT1)';InstanceId='ACPI\FIXTURE'}
    )"#);
    assert!(
        ports.status.success(),
        "{}",
        String::from_utf8_lossy(&ports.stderr)
    );
    let value: Value = serde_json::from_slice(&ports.stdout).unwrap();
    let serial = value["serial"].as_array().unwrap();
    assert_eq!(serial.len(), 2);
    assert_eq!(serial[0]["DeviceID"], "COM9");
    assert_eq!(serial[0]["PNPDeviceID"], "FTDIBUS\\FIXTURE");
    assert_eq!(serial[1]["DeviceID"], "COM7");
}

#[test]
fn inventory_does_not_hide_enumeration_failures() {
    let result = run("throw 'enumeration access denied'");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("enumeration access denied"));
}
#[test]
fn serial_replug_resolves_the_stable_device_or_fails_closed() {
    let snapshot = serde_json::json!({"serial":[{"DeviceID":"COM7","stable_id":"pnp:usb-a"},{"DeviceID":"COM5","stable_id":"pnp:usb-b"}]});
    assert_eq!(super::resolve_serial("pnp:USB-A",&snapshot).unwrap(),"COM7");
    assert!(super::resolve_serial("pnp:absent",&snapshot).is_err());
    let duplicate = serde_json::json!({"serial":[{"DeviceID":"COM5","stable_id":"pnp:a"},{"DeviceID":"COM7","stable_id":"pnp:a"}]});
    assert!(super::resolve_serial("pnp:a",&duplicate).is_err());
}

