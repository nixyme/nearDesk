$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-StrictMode -Version Latest
$env:PATHEXT = '.COM;.EXE;.BAT;.CMD'
$root = $env:NEARDESK_BOOTSTRAP_ROOT
$name = $env:NEARDESK_BOOTSTRAP_NAME
if ($name -cne 'NearDesk') { throw 'Public setup supports the NearDesk identity only' }
$programFiles = [Environment]::GetFolderPath('ProgramFiles')
if (-not $root.StartsWith($programFiles + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Managed installation must be beneath Program Files'
}
$exe = Join-Path $root ($name + '.exe')
$sourceHelper = Join-Path $root 'neardesk-update-host.exe'
$manifest = Join-Path $root 'update-manifest.json'
$state = Join-Path $root '.neardesk-update'
$helper = Join-Path $state 'host-helper.exe'
$taskName = $name + '-update-recovery'

function Write-Json([string]$Path, $Value) {
    [IO.File]::WriteAllText($Path, ($Value | ConvertTo-Json -Depth 8), (New-Object Text.UTF8Encoding($false)))
}
function Native([string]$File, [string[]]$Arguments) {
    $output = & $File @Arguments
    if ($LASTEXITCODE -ne 0) { throw "Update helper exited with $LASTEXITCODE" }
    return ($output | ConvertFrom-Json)
}
function Assert-Protected([string]$Path) {
    $item = Get-Item -Force -LiteralPath $Path
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point: $Path" }
    $mask = [Security.AccessControl.FileSystemRights]::Write -bor [Security.AccessControl.FileSystemRights]::Delete -bor
        [Security.AccessControl.FileSystemRights]::ChangePermissions -bor [Security.AccessControl.FileSystemRights]::TakeOwnership -bor
        [Security.AccessControl.FileSystemRights]::DeleteSubdirectoriesAndFiles
    $rules = (Get-Acl -LiteralPath $Path).GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])
    foreach ($rule in $rules) {
        if ($rule.IdentityReference.Value -in @('S-1-1-0','S-1-5-11','S-1-5-32-545') -and
            $rule.AccessControlType -eq 'Allow' -and ($rule.FileSystemRights -band $mask) -ne 0 -and
            ($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -eq 0) {
            throw "Installation grants ordinary users write access: $Path"
        }
    }
}

Assert-Protected $root
Assert-Protected $state
Get-ChildItem -LiteralPath $root -Force -Recurse | ForEach-Object { Assert-Protected $_.FullName }
if (Test-Path -LiteralPath (Join-Path $state 'managed.json')) {
    throw 'Installation is already managed; use its update command'
}
if (-not (Test-Path -LiteralPath (Join-Path $state 'enrolling'))) {
    throw 'Fresh installer admission marker is missing'
}
$baseline = Native $sourceHelper @('--verify-bundle', $root, $manifest, $name)
$serviceRecord = Get-CimInstance Win32_Service -Filter "Name = '$name'"
if (-not $serviceRecord -or $serviceRecord.PathName -ine ('"{0}" --service' -f $exe)) {
    throw 'Service executable does not match the verified installation'
}
$service = Get-Service -Name $name
if ($service.Status -ne 'Stopped') {
    Stop-Service -Name $name
    $service.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(20))
}
Get-Process -Name $name -ErrorAction SilentlyContinue | Where-Object {
    $_.Path -and [String]::Equals($_.Path, $exe, [StringComparison]::OrdinalIgnoreCase)
} | ForEach-Object {
    $null = $_.Handle
    $null = $_.CloseMainWindow()
    if (-not $_.WaitForExit(3000)) {
        $_.Kill()
        if (-not $_.WaitForExit(5000)) { throw 'Installed process did not exit' }
    }
}
Copy-Item -LiteralPath $sourceHelper -Destination $helper
$helperHash = (Get-FileHash -LiteralPath $sourceHelper -Algorithm SHA256).Hash
if ((Get-FileHash -LiteralPath $helper -Algorithm SHA256).Hash -ine $helperHash) {
    throw 'Independent recovery helper copy differs'
}
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew -ExecutionTimeLimit (New-TimeSpan -Minutes 10)
$principal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
$action = New-ScheduledTaskAction -Execute $helper -Argument ('--run "{0}"' -f $root)
$triggers = @((New-ScheduledTaskTrigger -AtStartup), (New-ScheduledTaskTrigger -AtLogOn), (New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes 1)))
Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $triggers -Settings $settings -Principal $principal -Force | Out-Null
Write-Json (Join-Path $state 'recovery-task.json') @{task_name=$taskName; executable=$helper; arguments=$action.Arguments; helper_sha256=$helperHash}
$enrolled = Native $helper @('--enroll', $root, $manifest, $name)
if ($enrolled.digest -ne $baseline.digest) { throw 'Enrolled release differs from the verified bundle' }

# The SYSTEM recovery task also finishes interrupted bootstrap. A failed or interrupted
# setup retains admission markers; it never labels a partially installed host ready.
Start-ScheduledTask -TaskName $taskName
$ready = Join-Path $state 'bootstrap-result.json'
$deadline = (Get-Date).AddSeconds(80)
while (-not (Test-Path -LiteralPath $ready) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
if (-not (Test-Path -LiteralPath $ready)) { throw 'Installation has not confirmed a healthy service; recovery remains pending' }
$receipt = Get-Content -Raw -LiteralPath $ready | ConvertFrom-Json
if ($receipt.digest -ne $baseline.digest -or $receipt.state -ne 'bootstrap-ready') {
    throw 'Startup confirmation belongs to another release'
}
Write-Json (Join-Path $state 'bootstrap-install.json') @{baseline=$baseline; health=$receipt; completed_utc=[DateTime]::UtcNow.ToString('o')}
$receipt | ConvertTo-Json -Compress
