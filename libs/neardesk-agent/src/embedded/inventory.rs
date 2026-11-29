use serde_json::{json, Value};

#[cfg(windows)]
const WINDOWS_SCRIPT: &str = r#"$ErrorActionPreference='Stop'; [Console]::OutputEncoding=New-Object Text.UTF8Encoding($false); $ports=@(Get-PnpDevice -PresentOnly | Where-Object { $_.Class -eq 'Ports' } | ForEach-Object { $match=[regex]::Match([string]$_.FriendlyName,'\(COM[0-9]+\)'); if($match.Success){ [pscustomobject]@{DeviceID=$match.Value.Trim('(',')');Name=$_.FriendlyName;PNPDeviceID=$_.InstanceId} } }); $usb=@(Get-CimInstance Win32_PnPEntity -Filter "PNPDeviceID LIKE 'USB%'" | Select-Object Name,PNPDeviceID,Status,ConfigManagerErrorCode); $net=@(Get-NetAdapter | Select-Object Name,InterfaceDescription,Status,ifIndex); @{hostname=$env:COMPUTERNAME;platform='windows';serial=$ports;usb=$usb;network=$net} | ConvertTo-Json -Depth 5 -Compress"#;

#[cfg(windows)]
pub(super) fn read() -> Result<Value, String> {
    use nearlink_fleet::{backend::Backend, backends::term::TermBackend, grants::TermConfig};
    let program = std::env::var_os("SystemRoot").ok_or("SystemRoot is unavailable")?;
    let program = std::path::PathBuf::from(program)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe")
        .to_string_lossy()
        .into_owned();
    let backend = TermBackend::new(TermConfig {
        allow_programs: vec![program.clone()],
        cwd_roots: vec![],
        default_timeout_ms: 30_000,
        max_output_bytes: 256 * 1024,
        ..TermConfig::default()
    })?;
    let script = WINDOWS_SCRIPT.replace("@{hostname=", r#"
$wslPorts = @()
$distros = @()
$wsl = Join-Path $env:SystemRoot 'System32/wsl.exe'
if (Test-Path -LiteralPath $wsl) {
    $listed = @(& $wsl --list --running --quiet 2>$null)
    if ($LASTEXITCODE -eq 0) {
        $distros = @($listed | ForEach-Object { ([string]$_).Replace([char]0,'').Trim() } | Where-Object { $_ } | Select-Object -First 8)
    }
    $probe = @'
for p in /dev/ttyACM* /dev/ttyUSB*; do
  [ -c "$p" ] || continue
  stable=""
  for link in /dev/serial/by-id/*; do
    [ -L "$link" ] && [ "$(readlink -f "$link")" = "$p" ] && { stable="$link"; break; }
  done
  printf '%s\t%s\n' "$p" "$stable"
done
'@
    foreach ($distro in $distros) {
        $rows = @($probe.Replace("`r",'') | & $wsl --distribution $distro --exec /bin/sh 2>$null)
        if ($LASTEXITCODE -eq 0) { foreach ($row in $rows) {
            $fields = ([string]$row).Split([char]9)
            if ($fields.Count -eq 2 -and $fields[0].StartsWith('/dev/')) {
                $wslPorts += [pscustomobject]@{port=$fields[0];stable_id=$fields[1];environment="WSL · $distro"}
            }
        } }
    }
}
@{wsl_running=$distros;wsl_serial=$wslPorts;hostname="#);
    let result=backend.handle("exec",&json!({"program":program,"args":["-NoProfile","-NonInteractive","-Command",script],"timeout_ms":30000})).map_err(|e|e.to_string())?;
    if result["exit_code"] != 0
        || result["timed_out"] != false
        || result["stdout_truncated"] != false
    {
        return Err(format!("device inventory failed: {}", result["stderr"]));
    }
    let mut result: Value = serde_json::from_str(
        result["stdout"]
            .as_str()
            .ok_or("missing inventory output")?
            .trim_start_matches('\u{feff}'),
    )
    .map_err(|e| e.to_string())?;
    for kind in ["serial","usb"] {
        if let Some(rows) = result[kind].as_array_mut() {
            for row in rows {
                row["stable_id"] = row["PNPDeviceID"].as_str().map(|id| json!(format!("pnp:{id}"))).unwrap_or(Value::Null);
                row["environment"] = json!("Windows");
            }
        }
    }
    Ok(result)
}

#[cfg(windows)]
pub(super) fn resolve_serial(id: &str, inventory: &Value) -> Result<String,String> {
    let mut found = inventory["serial"].as_array().into_iter().flatten().filter(|p|
        p["stable_id"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(id)));
    let port = found.next().and_then(|p| p["DeviceID"].as_str()).ok_or("已配置的串口设备当前未连接")?;
    if found.next().is_some() || !port.strip_prefix("COM").is_some_and(|n| n.parse::<u16>().is_ok_and(|v| v > 0)) {
        return Err("串口设备标识不唯一或端口号无效".into());
    }
    Ok(port.into())
}
#[cfg(target_os = "linux")]
pub(super) fn read() -> Result<Value, String> {
    use std::{fs, path::Path};
    fn value(path: &Path, name: &str) -> Option<String> {
        fs::read_to_string(path.join(name))
            .ok()
            .map(|s| s.trim().to_owned())
    }
    let mut serial = Vec::new();
    let mut by_id = std::collections::BTreeMap::new();
    if let Ok(entries) = fs::read_dir("/dev/serial/by-id") {
        for link in entries.flatten() {
            if let Ok(path) = link.path().canonicalize() { by_id.insert(path, link.path()); }
        }
    }
    let environment = if fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().to_lowercase().contains("microsoft") { "WSL" } else { "Linux" };
    for item in fs::read_dir("/sys/class/tty").map_err(|e| e.to_string())? {
        let item = item.map_err(|e| e.to_string())?;
        if item.path().join("device").exists() {
            let name = item.file_name().to_string_lossy().into_owned();
            let port = std::path::PathBuf::from(format!("/dev/{name}"));
            serial.push(json!({"name":name,"port":port,"stable_id":by_id.get(&port),"environment":environment,
                "device":item.path().join("device").canonicalize().ok()}));
        }
    }
    let mut usb = Vec::new();
    for item in fs::read_dir("/sys/bus/usb/devices").map_err(|e| e.to_string())? {
        let path = item.map_err(|e| e.to_string())?.path();
        if path.join("idVendor").exists() {
            usb.push(json!({"path":path,"vendor":value(&path,"idVendor"),"product_id":value(&path,"idProduct"),"product":value(&path,"product"),"serial":value(&path,"serial")}));
        }
    }
    let mut network = Vec::new();
    for item in fs::read_dir("/sys/class/net").map_err(|e| e.to_string())? {
        let item = item.map_err(|e| e.to_string())?;
        network.push(json!({"name":item.file_name().to_string_lossy(),"state":value(&item.path(),"operstate")}));
    }
    Ok(
        json!({"hostname":fs::read_to_string("/proc/sys/kernel/hostname").map_err(|e|e.to_string())?.trim(),"platform":"linux","serial":serial,"usb":usb,"network":network}),
    )
}
#[cfg(not(any(windows, target_os = "linux")))]
pub(super) fn read() -> Result<Value, String> {
    Err("device inventory is implemented for Windows and Linux".into())
}

#[cfg(all(test, windows))]
#[path = "inventory_tests.rs"]
mod tests;
