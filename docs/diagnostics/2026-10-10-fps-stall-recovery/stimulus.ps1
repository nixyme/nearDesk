$ErrorActionPreference = 'Stop'
$root = 'C:\nearDesk-test\fps-20261010'
$exe = 'C:\Program Files\NearDeskTest\NearDeskTest.exe'
if (-not (Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -eq $exe -and $_.CommandLine -match '--tray' })) { Start-Process $exe -ArgumentList '--tray' }
$edge = 'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe'
if (-not (Test-Path $edge)) { $edge = 'C:\Program Files\Microsoft\Edge\Application\msedge.exe' }
$profile = "$root\edge-profile"
$start = Get-Date
$child = Start-Process $edge -ArgumentList @("--user-data-dir=$profile", '--no-first-run', '--no-default-browser-check', '--force-device-scale-factor=1', '--kiosk', "file:///$($root.Replace('\','/'))/stimulus.html", '--edge-kiosk-type=fullscreen') -PassThru
try {
  $samples = @()
  $prev = @{}
  Get-Process | ForEach-Object { try { $prev[$_.Id] = $_.CPU } catch {} }
  for ($i=0; $i -lt 95; $i++) {
    Start-Sleep -Seconds 1
    $now = Get-Date
    $delta = @()
    Get-Process | ForEach-Object {
      try {
        $cpu = $_.CPU
        if ($prev.ContainsKey($_.Id)) { $delta += [pscustomobject]@{name=$_.ProcessName;id=$_.Id;cpu_s=($cpu-$prev[$_.Id])} }
        $prev[$_.Id]=$cpu
      } catch {}
    }
    $samples += [pscustomobject]@{wall=$now.ToString('o');top=@($delta | Sort-Object cpu_s -Descending | Select-Object -First 6)}
  }
  $samples | ConvertTo-Json -Depth 4 | Set-Content "$root\cpu-samples.json" -Encoding UTF8
} finally {
  Get-CimInstance Win32_Process | Where-Object { $_.Name -eq 'msedge.exe' -and $_.CommandLine -like "*$profile*" } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  [pscustomobject]@{start=$start.ToString('o');end=(Get-Date).ToString('o');pid=$child.Id} | ConvertTo-Json | Set-Content "$root\stimulus-run.json" -Encoding UTF8
}
