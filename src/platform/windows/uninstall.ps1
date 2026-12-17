param([string]$KeyPath, [string]$Name, [string]$Mode, [int]$CallerPid)
$ErrorActionPreference = 'Stop'
$system = [Environment]::SystemDirectory
# Installed Apps also invokes this worker outside the installer's clean environment.
$env:PSModulePath = Join-Path $system 'WindowsPowerShell\v1.0\Modules'
$env:PATH = "$system;$system\Wbem;$system\WindowsPowerShell\v1.0"
if ($Name -notmatch '^[a-zA-Z0-9-]+$' -or $Mode -notin 'Inventory','Fresh','Stop','Remove') { throw 'Invalid uninstall request' }

function Assert-PlainPath([string]$path) {
    for ($p = $path; $p; $p = [IO.Path]::GetDirectoryName($p)) {
        try { $attr = [IO.File]::GetAttributes($p) }
        catch [IO.FileNotFoundException] { continue }
        catch [IO.DirectoryNotFoundException] { continue }
        if ($attr -band [IO.FileAttributes]::ReparsePoint) { throw "Refusing reparse point: $p" }
    }
}
function Get-ServiceRecord {
    Get-CimInstance -ClassName Win32_Service -Filter "Name='$Name'"
}
function Get-RecoveryTask {
    if ($Name -ine 'NearDesk') { return }
    Get-ScheduledTask -TaskPath '\' | Where-Object TaskName -eq "$Name-update-recovery"
}
function Get-FolderSyncTasks([string]$exe) {
    if ($Name -ine 'NearDesk') { return }
    foreach ($task in Get-ScheduledTask -TaskPath '\') {
        if ($task.TaskName -notmatch '^NearDesk-folder-sync-(S-1-(?:\d+-)*\d+)$' -or
            $task.Source -ne 'NearDesk folder synchronization' -or
            $task.Principal.LogonType -ne 'S4U' -or $task.Principal.RunLevel -ne 'Limited' -or
            @($task.Actions).Count -ne 1 -or $task.Actions[0].Execute -ine $exe -or
            $task.Actions[0].Arguments -ne '--sync-worker' -or
            $task.Actions[0].WorkingDirectory -ine ([IO.Path]::GetDirectoryName($exe))) { continue }
        $sid = $task.TaskName.Substring('NearDesk-folder-sync-'.Length)
        if ($task.Principal.UserId -ine $sid) {
            try { $actual = ([Security.Principal.NTAccount]::new($task.Principal.UserId)).Translate([Security.Principal.SecurityIdentifier]).Value }
            catch [Security.Principal.IdentityNotMappedException] { continue }
            if ($actual -ne $sid) { continue }
        }
        $task
    }
}
if ($Mode -eq 'Fresh') {
    if ((Get-ServiceRecord) -or (Get-RecoveryTask)) { throw 'Existing service or task has no matching product registration' }
    return
}
$entry = Get-Item -LiteralPath $KeyPath
if ($entry.GetValue('DisplayName') -ine $Name) { throw 'Product registration changed' }
$raw = [string]$entry.GetValue('InstallLocation')
if ($raw -notmatch '^[a-zA-Z]:\\[^:]+' -or $raw -match '(^|[\\/])\.\.?([\\/]|$)' -or $raw.Substring(2).Contains(':')) { throw 'Invalid registered installation root' }
$root = [IO.Path]::GetFullPath($raw).TrimEnd('\')
foreach ($known in 'Windows','System','ProgramFiles','ProgramFilesX86','CommonApplicationData','UserProfile','CommonPrograms','CommonDesktopDirectory') {
    $p = [Environment]::GetFolderPath($known)
    if ($p -and ($root -ieq $p -or $p.StartsWith($root + '\', [StringComparison]::OrdinalIgnoreCase))) { throw "Reserved installation root: $root" }
}
Assert-PlainPath $root
$exe = Join-Path $root "$Name.exe"
$state = Join-Path $root '.neardesk-update'
function Get-OwnedPath([string]$relative) {
    if (!$relative -or $relative -match '[:*?"<>|]' -or $relative -match '(^|[\\/])(\.|\.\.|)([\\/]|$)') { throw "Invalid product inventory entry: $relative" }
    $p = [IO.Path]::GetFullPath((Join-Path $root $relative))
    if (!$p.StartsWith($root + '\',[StringComparison]::OrdinalIgnoreCase)) { throw 'Inventory leaves product root' }
    Assert-PlainPath $p
    return $p
}
function Get-TreeFiles([string]$dir) {
    # Walk one level at a time so a junction is rejected before enumeration.
    Assert-PlainPath $dir
    foreach ($child in Get-ChildItem -LiteralPath $dir -Force) {
        Assert-PlainPath $child.FullName
        if ($child.PSIsContainer) { Get-TreeFiles $child.FullName }
        else { $child.FullName.Substring($root.Length + 1) }
    }
}
if ($Mode -eq 'Inventory') {
    if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'Installed product executable is missing' }
    New-ItemProperty -LiteralPath $KeyPath -Name UninstallFiles -PropertyType MultiString -Force -Value ([string[]]@(Get-TreeFiles $root)) | Out-Null
    return
}

$svc = Get-ServiceRecord
if ($svc -and $svc.PathName -ine ('"' + $exe + '" --service') -and $svc.PathName -ine ($exe + ' --service')) {
    throw "Service $Name points to a different installation"
}
$task = Get-RecoveryTask
if ($task -and (@($task.Actions).Count -ne 1 -or $task.Actions[0].Execute -ine (Join-Path $state 'host-helper.exe') -or $task.Actions[0].Arguments -ine ('--run "' + $root + '"'))) {
    throw 'Recovery task points to a different installation'
}
$owned = @("$Name.exe",'RuntimeBroker_rustdesk.exe',"Uninstall $Name.lnk")
if ($Mode -eq 'Remove') {
    $owned += @($entry.GetValue('UninstallFiles', [string[]]@()))
    if (Test-Path -LiteralPath $state) {
        $canonical = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'NearDesk'
        $stateFiles = @(Get-TreeFiles $state)
        if ($Name -ine 'NearDesk' -or $root -ine $canonical) { throw 'Unexpected managed installation root' }
        $owned += $stateFiles
        $journal = Join-Path $state 'host.json'
        if (Test-Path -LiteralPath $journal) {
            $record = Get-Content -LiteralPath $journal -Raw | ConvertFrom-Json
            if ($record.phase -notin 'committed','rolled-back') { throw 'Installation update is incomplete' }
            $envelope = if ($record.phase -eq 'committed') { $record.envelope } else { $record.previous_envelope }
            $manifest = ($envelope | ConvertFrom-Json).payload | ConvertFrom-Json
            $owned += @($manifest.components[0].files | ForEach-Object { $_.path })
        }
        $owned += 'update-manifest.json'
    } elseif (!$entry.GetValue('UninstallFiles')) {
        # Pre-receipt EXE installations did not record optional files or source
        # directories. Remove known application binaries and keep unknown contents.
        $owned += 'neardesk.dll','rustdesk.dll','flutter_windows.dll'
    }
    $files = @($owned | Sort-Object -Unique | ForEach-Object { Get-OwnedPath $_ })
}
foreach ($syncTask in Get-FolderSyncTasks $exe) {
    Disable-ScheduledTask -InputObject $syncTask | Out-Null
    Stop-ScheduledTask -InputObject $syncTask
    Unregister-ScheduledTask -InputObject $syncTask -Confirm:$false
}
if ($task) {
    Disable-ScheduledTask -InputObject $task | Out-Null
    Stop-ScheduledTask -InputObject $task
    Unregister-ScheduledTask -InputObject $task -Confirm:$false
    if (Get-RecoveryTask) { throw 'Recovery task still exists' }
}
if ($svc) {
    $control = Get-Service -Name $Name
    try {
        if ($control.Status -ne 'Stopped') { $control.Stop(); $control.WaitForStatus('Stopped',[TimeSpan]::FromSeconds(30)) }
    } finally { $control.Dispose() }
    & (Join-Path $system 'sc.exe') delete $Name | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Could not delete service $Name" }
    $limit = [DateTime]::UtcNow.AddSeconds(15)
    while (Get-ServiceRecord) {
        if ([DateTime]::UtcNow -ge $limit) { throw "Service $Name is still registered" }
        Start-Sleep -Milliseconds 200
    }
}
$images = @($exe, (Join-Path $root 'RuntimeBroker_rustdesk.exe'), (Join-Path $state 'host-helper.exe'), (Join-Path $root 'neardesk-update-host.exe'))
foreach ($process in Get-Process) {
    try {
        if ($process.Id -eq $CallerPid -or $process.ProcessName -notin @($Name,'RuntimeBroker_rustdesk','host-helper','neardesk-update-host')) { continue }
        try { $null = $process.Handle; $image = $process.Path } catch { continue }
        if ($image -in $images -and !$process.HasExited) {
            $process.Kill()
            if (!$process.WaitForExit(5000)) { throw "Installed process did not exit: $image" }
        }
    } finally { $process.Dispose() }
}
if ($Mode -eq 'Stop') { return }

$sshMarker = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) 'ssh\NearDeskTrust'
if ($Name -ieq 'NearDesk' -and ((Test-Path -LiteralPath (Join-Path $sshMarker 'ownership-v2.json')) -or (Test-Path -LiteralPath (Join-Path $sshMarker 'account')))) {
    if ($root -ine (Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'NearDesk')) { throw 'Cannot verify the SSH cleanup executable' }
    Assert-PlainPath $exe
    $ssh = Start-Process -FilePath $exe -ArgumentList '--agent ssh-uninstall' -Wait -PassThru
    if ($ssh.ExitCode -ne 0) { throw 'Paired SSH cleanup failed' }
}
$printerKey = "Registry::HKEY_LOCAL_MACHINE\Software\Classes\.$Name"
if ((Test-Path -LiteralPath $printerKey) -and (Get-Item -LiteralPath $printerKey).GetValue('PRINTER') -eq '1') {
    $queue = "$Name Printer"
    $printer = Get-CimInstance Win32_Printer -Filter "Name='$queue'"
    if ($printer -and $printer.DriverName -eq 'RustDesk v4 Printer Driver' -and $printer.PortName -eq $queue) {
        Remove-CimInstance -InputObject $printer
    }
    $port = Get-PrinterPort | Where-Object Name -eq $queue
    if ($port -and !(Get-CimInstance Win32_Printer -Filter "PortName='$queue'")) { Remove-PrinterPort -InputObject $port }
}
$ext = $Name.ToLowerInvariant()
foreach ($assoc in $ext, ".$ext") {
    $key = "Registry::HKEY_LOCAL_MACHINE\Software\Classes\$assoc"
    $cmd = "$key\shell\open\command"
    if ((Test-Path -LiteralPath $cmd) -and (Get-Item -LiteralPath $cmd).GetValue('').StartsWith('"' + $exe + '" ', [StringComparison]::OrdinalIgnoreCase)) {
        Remove-Item -LiteralPath $key -Recurse -Force
    }
}
Get-NetFirewallRule -PolicyStore PersistentStore | Where-Object DisplayName -eq "$Name Service" |
    Get-NetFirewallApplicationFilter | Where-Object Program -eq $exe | Get-NetFirewallRule | Remove-NetFirewallRule

$shell = $null
$menu = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) $Name
$links = @((Join-Path $menu "$Name.lnk"), (Join-Path $menu "Uninstall $Name.lnk"),
    (Join-Path ([Environment]::GetFolderPath('CommonDesktopDirectory')) "$Name.lnk"),
    (Join-Path ([Environment]::GetFolderPath('CommonStartup')) "$Name Tray.lnk"))
foreach ($link in $links) {
    Assert-PlainPath $link
    if (Test-Path -LiteralPath $link) {
        if (!$shell) { $shell = New-Object -ComObject WScript.Shell }
        $shortcut = $shell.CreateShortcut($link)
        $full = '"' + $shortcut.TargetPath + '" ' + $shortcut.Arguments
        if ($shortcut.TargetPath -ieq $exe -or $full -ieq $entry.GetValue('UninstallString')) { [IO.File]::Delete($link) }
    }
}
if ([IO.Directory]::Exists($menu) -and !@(Get-ChildItem -LiteralPath $menu -Force).Count) { [IO.Directory]::Delete($menu) }

# Persist the plan first. A sharing violation halfway through removal must not
# lose the journal/inventory used to finish a subsequent uninstall.
New-ItemProperty -LiteralPath $KeyPath -Name UninstallFiles -PropertyType MultiString -Force -Value ([string[]]@($owned | Sort-Object -Unique)) | Out-Null
$dirs = @{}
foreach ($file in $files) {
    Assert-PlainPath $file
    if ([IO.Directory]::Exists($file)) { throw "Expected an installed file: $file" }
    if (Test-Path -LiteralPath $file) { [IO.File]::Delete($file) }
    if (Test-Path -LiteralPath $file) { throw "Installed file remains: $file" }
    for ($dir = [IO.Path]::GetDirectoryName($file); $dir.StartsWith($root + '\',[StringComparison]::OrdinalIgnoreCase); $dir = [IO.Path]::GetDirectoryName($dir)) { $dirs[$dir] = $true }
}
foreach ($dir in @($dirs.Keys | Sort-Object Length -Descending) + @($root)) {
    if ([IO.Directory]::Exists($dir) -and !@(Get-ChildItem -LiteralPath $dir -Force).Count) { [IO.Directory]::Delete($dir) }
}
if ((Get-ServiceRecord) -or (Get-RecoveryTask) -or (Test-Path -LiteralPath $exe)) { throw 'Product cleanup is incomplete' }
$entry.Close()
Remove-Item -LiteralPath $KeyPath -Recurse -Force
if (Test-Path -LiteralPath $KeyPath) { throw 'Uninstall registration still exists' }
