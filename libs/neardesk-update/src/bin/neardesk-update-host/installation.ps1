$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-StrictMode -Version Latest
$env:PATHEXT = '.COM;.EXE;.BAT;.CMD'
$root = $env:NEARDESK_INSTALLATION_ROOT
$expectedRoot = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'NearDesk'
if (-not [String]::Equals($root, $expectedRoot, [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Installation reconciliation only supports the canonical NearDesk directory'
}
$apply = $env:NEARDESK_INSTALLATION_APPLY -eq '1'
$state = Join-Path $root '.neardesk-update'
$record = Get-Content (Join-Path $state 'host.json') -Raw | ConvertFrom-Json
if ($record.phase -notin @('committed', 'rolled-back')) { throw 'Current installation is not committed' }
$envelope = if ($record.phase -eq 'committed') { $record.envelope } else { $record.previous_envelope }
$manifest = ($envelope | ConvertFrom-Json).payload | ConvertFrom-Json
$config = Get-Content (Join-Path $state 'managed.json') -Raw | ConvertFrom-Json
if ($config.service -cne 'NearDesk' -or $config.executable -cne 'NearDesk.exe') { throw 'Unexpected current installation identity' }
$currentService = Get-CimInstance Win32_Service -Filter "Name='NearDesk'"
if (-not $currentService -or $currentService.State -ne 'Running' -or
    $currentService.PathName -ine ('"' + (Join-Path $root 'NearDesk.exe') + '" --service')) {
    throw 'Current NearDesk is not running from its canonical installation'
}

$legacy = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'NearDeskTest'
$legacyExe = Join-Path $legacy 'NearDeskTest.exe'
$legacyState = Join-Path $legacy '.neardesk-update'
$legacyService = Get-CimInstance Win32_Service -Filter "Name='NearDeskTest'"
$legacyTask = Get-ScheduledTask -TaskName 'NearDeskTest-update-recovery' -ErrorAction SilentlyContinue
$leases = @()
try {
    if (Test-Path -LiteralPath $legacy) {
        if ((Get-Item -Force $legacy).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Legacy root is a reparse point' }
        Get-ChildItem -LiteralPath $legacy -Force -Recurse | ForEach-Object {
            if ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Legacy installation contains a reparse point' }
        }
        $legacyConfig = Get-Content (Join-Path $legacyState 'managed.json') -Raw | ConvertFrom-Json
        if ($legacyConfig.service -cne 'NearDeskTest' -or $legacyConfig.executable -cne 'NearDeskTest.exe') {
            throw 'Legacy installation identity does not match'
        }
        foreach ($lock in @('request.lock', 'activity.lock')) {
            $leases += [IO.File]::Open((Join-Path $legacyState $lock), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
        }
        $legacyRecord = Get-Content (Join-Path $legacyState 'host.json') -Raw | ConvertFrom-Json
        if ($legacyRecord.phase -notin @('committed', 'rolled-back')) { throw 'Legacy installation has an unfinished update' }
    } elseif ($legacyService -or $legacyTask) {
        throw 'Legacy registrations exist without the expected installation; inspect before removal'
    }
    if ($legacyService -and $legacyService.PathName -ine ('"' + $legacyExe + '" --service')) {
        throw 'Legacy service points to an unexpected executable'
    }
    if ($legacyTask) {
        if (@($legacyTask.Actions).Count -ne 1 -or
            $legacyTask.Actions[0].Execute -ine (Join-Path $legacyState 'host-helper.exe') -or
            $legacyTask.Actions[0].Arguments -ine ('--run "' + $legacy + '"')) {
            throw 'Legacy recovery task has an unexpected action'
        }
    }
    $legacyProcesses = @(Get-CimInstance Win32_Process | Where-Object {
        $_.ExecutablePath -and $_.ExecutablePath.StartsWith($legacy + '\', [StringComparison]::OrdinalIgnoreCase)
    })
    $plan = @{current_version=$manifest.version;current_root=$root;legacy_root=$legacy;legacy_exists=(Test-Path $legacy);legacy_pids=@($legacyProcesses | ForEach-Object { $_.ProcessId });apply=$apply}
    if (-not $apply) { $plan | ConvertTo-Json -Depth 4; return }
    if ($legacyTask) {
        Disable-ScheduledTask -InputObject $legacyTask | Out-Null
        Stop-ScheduledTask -InputObject $legacyTask
        Unregister-ScheduledTask -InputObject $legacyTask -Confirm:$false
    }
    if ($legacyService) {
        Stop-Service -Name NearDeskTest
        (Get-Service NearDeskTest).WaitForStatus('Stopped', [TimeSpan]::FromSeconds(20))
    }
    foreach ($p in $legacyProcesses) {
        $live = Get-Process -Id $p.ProcessId -ErrorAction SilentlyContinue
        if ($live) {
            $null = $live.Handle
            if (-not $live.Path -or -not $live.Path.StartsWith($legacy + '\', [StringComparison]::OrdinalIgnoreCase)) {
                throw 'Legacy process identity changed'
            }
            $live.Kill()
            if (-not $live.WaitForExit(5000)) { throw 'Legacy process did not stop' }
        }
    }
    if ($legacyService) {
        & "$env:SystemRoot\System32\sc.exe" delete NearDeskTest | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Legacy service deletion failed' }
    }
    if (Test-Path -LiteralPath $legacy) {
    $shell = New-Object -ComObject WScript.Shell
    $linkRoots = @([Environment]::GetFolderPath('CommonDesktopDirectory'), [Environment]::GetFolderPath('CommonPrograms'))
    Get-ChildItem (Join-Path $env:SystemDrive 'Users') -Directory | ForEach-Object {
        $linkRoots += Join-Path $_.FullName 'Desktop'
        $linkRoots += Join-Path $_.FullName 'AppData\Roaming\Microsoft\Windows\Start Menu\Programs'
    }
    foreach ($dir in $linkRoots | Select-Object -Unique) {
        if (-not (Test-Path $dir)) { continue }
        Get-ChildItem $dir -Filter '*.lnk' -File -Recurse -ErrorAction SilentlyContinue | ForEach-Object {
            $target = $shell.CreateShortcut($_.FullName).TargetPath
            if ($target -and $target.StartsWith($legacy + '\', [StringComparison]::OrdinalIgnoreCase)) {
                Remove-Item -LiteralPath $_.FullName
            }
        }
    }
    Get-NetFirewallRule -ErrorAction Stop | Get-NetFirewallApplicationFilter | Where-Object {
        $_.Program -and $_.Program.StartsWith($legacy + '\', [StringComparison]::OrdinalIgnoreCase)
    } | Get-NetFirewallRule | Remove-NetFirewallRule
    foreach ($key in @('HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NearDeskTest',
        'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\NearDeskTest')) {
        if (Test-Path $key) {
            $entry = Get-ItemProperty $key
            if ($entry.InstallLocation -ine $legacy) { throw 'Legacy uninstall entry belongs to another directory' }
            Remove-Item $key -Recurse
        }
    }
    }
} finally { foreach ($lease in $leases) { $lease.Dispose() } }
if (-not $apply) { return }
if (Test-Path $legacy) {
    $remaining = @(Get-CimInstance Win32_Process | Where-Object {$_.ExecutablePath -and $_.ExecutablePath.StartsWith($legacy + '\', [StringComparison]::OrdinalIgnoreCase)})
    if ($remaining.Count) { throw 'Legacy processes restarted; installation retained' }
    Remove-Item -LiteralPath $legacy -Recurse -Force
}
# This is metadata for the committed signed release, not a second runnable copy.
$metadataPath = Join-Path $root 'update-manifest.json'
$tmp = Join-Path $root ('manifest-' + [Guid]::NewGuid().ToString('N') + '.tmp')
[IO.File]::WriteAllText($tmp, $envelope, (New-Object Text.UTF8Encoding($false)))
Move-Item -LiteralPath $tmp -Destination $metadataPath -Force
$key = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NearDesk'
if (Test-Path $key) {
    if ((Get-ItemProperty $key).InstallLocation -ine $root) { throw 'Current uninstall entry points to another directory' }
    Set-ItemProperty $key DisplayVersion $manifest.version
    Set-ItemProperty $key Version $manifest.version
    $version = [Version]($manifest.version.Split('-')[0])
    Set-ItemProperty $key VersionMajor $version.Major
    Set-ItemProperty $key VersionMinor $version.Minor
    Set-ItemProperty $key VersionBuild $version.Build
}
@{current_version=$manifest.version;legacy_removed=(-not (Test-Path $legacy));formal_running=((Get-Service NearDesk).Status -eq 'Running');configuration_preserved=$true} | ConvertTo-Json
