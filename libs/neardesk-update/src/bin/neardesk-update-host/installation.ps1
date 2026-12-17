$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-StrictMode -Version Latest
$system = [Environment]::SystemDirectory
$env:PSModulePath = Join-Path $system 'WindowsPowerShell\v1.0\Modules'
$env:PATH = "$system;$system\Wbem;$system\WindowsPowerShell\v1.0"
$root = $env:NEARDESK_INSTALLATION_ROOT
$expected = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'NearDesk'
if ($root -ine $expected) { throw 'Unexpected managed installation root' }
$exe = Join-Path $root 'NearDesk.exe'
$service = Get-CimInstance -ClassName Win32_Service -Filter "Name='NearDesk'"
if (!$service -or $service.State -ne 'Running' -or $service.PathName -ine ('"' + $exe + '" --service')) {
    throw 'Current NearDesk service does not own this installation'
}

$action = $env:NEARDESK_MAINTENANCE_ACTION
if ($action -in 'register','reconcile') {
    $key = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NearDesk'
    if (!(Test-Path -LiteralPath $key)) { throw 'Current installation has no EXE uninstall registration' }
    $entry = Get-Item -LiteralPath $key
    if ($entry.GetValue('DisplayName') -ine 'NearDesk' -or $entry.GetValue('InstallLocation') -ine $root) {
        throw 'Uninstall entry belongs to a different installation'
    }
    if ($entry.GetValue('WindowsInstaller', 0) -ne 0) { throw 'Installation is managed by Windows Installer' }
    $versionText = $env:NEARDESK_MAINTENANCE_ARGUMENT
    if ($action -eq 'reconcile') {
        $registration = $versionText | ConvertFrom-Json
        $versionText = $registration.version
    }
    $version = [Version]($versionText.Split('-')[0])
}

if ($action -in 'verify-task','queued-task','restore-task','reconcile') {
    $helper = Join-Path $root '.neardesk-update\host-helper.exe'
    try { $task = Get-ScheduledTask -TaskPath '\' -TaskName 'NearDesk-update-recovery' -ErrorAction Stop }
    catch {
        if ($_.FullyQualifiedErrorId -ne 'CmdletizationQuery_NotFound,Get-ScheduledTask' -or
            $_.CategoryInfo.Category -ne 'ObjectNotFound') { throw }
        $task = $null
    }
    if (!$task) {
        if ($action -notin 'restore-task','reconcile') { Write-Output 'missing'; return }
        $digest = if ($action -eq 'reconcile') { $registration.helper_sha256 } else { $env:NEARDESK_MAINTENANCE_ARGUMENT }
        if ($digest -notmatch '^[a-fA-F0-9]{64}$' -or (Get-FileHash -LiteralPath $helper -Algorithm SHA256).Hash -ine $digest) {
            throw 'Recovery registration requires the signed installer helper'
        }
        # The service will execute this path after the installer releases its lease.
        $trusted = @('S-1-5-18','S-1-5-32-544','S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
        $write = [Security.AccessControl.FileSystemRights]'Write,Delete,DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership'
        foreach ($p in $root,([IO.Path]::GetDirectoryName($helper)),$helper) {
            if ((Get-Item -LiteralPath $p -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Unexpected recovery link: $p" }
            $acl = Get-Acl -LiteralPath $p
            if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $trusted) { throw "Unexpected recovery owner: $p" }
            foreach ($ace in $acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])) {
                if ($ace.AccessControlType -eq 'Allow' -and ($ace.FileSystemRights -band $write) -and
                    !($ace.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -and
                    $ace.IdentityReference.Value -notin $trusted) { throw "Writable recovery target: $p" }
            }
        }
        $null = Register-EnrolledRecovery $root $helper
        $task = Get-ScheduledTask -TaskPath '\' -TaskName 'NearDesk-update-recovery' -ErrorAction Stop
    }
    if ($task.State -eq 'Running' -and $action -eq 'verify-task') { throw 'Recovery task is running; retry the installer' }
    if ($task.Principal.UserId -notin 'SYSTEM','NT AUTHORITY\SYSTEM','S-1-5-18' -or
        @($task.Actions).Count -ne 1 -or
        $task.Actions[0].Execute -ine (Join-Path $root '.neardesk-update\host-helper.exe') -or
        $task.Actions[0].Arguments -ine ('--run "' + $root + '"')) {
        throw 'Recovery task does not belong to this installation'
    }
    if ($action -ne 'reconcile') { Write-Output 'present'; return }
}
if ($action -notin 'register','reconcile') { throw 'Invalid maintenance action' }
# Publish the worker before pointing Installed Apps at it. The system launcher survives
# product-file removal and propagates cancellation, partial cleanup, and retry results.
$inner = @'
$env:PSModulePath=$PSHOME+'\Modules';$ErrorActionPreference='Stop';try{$k=Get-Item 'Registry::HKEY_LOCAL_MACHINE\Software\Microsoft\Windows\CurrentVersion\Uninstall\NearDesk'; & ([ScriptBlock]::Create($k.GetValue('UninstallWorker'))) $k.PSPath 'NearDesk' Remove 0;exit 0}catch{[Console]::Error.WriteLine($_);exit 1}
'@
$encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($inner))
$program = Join-Path $system 'WindowsPowerShell\v1.0\powershell.exe'
$arguments = @'
-NoLogo -NoProfile -Command "try{$p=Start-Process -FilePath (Join-Path ([Environment]::SystemDirectory) 'WindowsPowerShell\v1.0\powershell.exe') -Verb RunAs -ArgumentList '-NoLogo -NoProfile -EncodedCommand ENCODED_WORKER' -PassThru -Wait -ErrorAction Stop;exit $p.ExitCode}catch{[Console]::Error.WriteLine($_);exit 1}"
'@
$command = '"' + $program + '" ' + $arguments.Replace('ENCODED_WORKER', $encoded)
Set-ItemProperty -LiteralPath $key -Name UninstallWorker -Value $env:NEARDESK_UNINSTALL_WORKER
Set-ItemProperty -LiteralPath $key -Name UninstallString -Value $command
Set-ItemProperty -LiteralPath $key -Name DisplayVersion -Value $versionText
Set-ItemProperty -LiteralPath $key -Name Version -Value $versionText
Set-ItemProperty -LiteralPath $key -Name VersionMajor -Value $version.Major
Set-ItemProperty -LiteralPath $key -Name VersionMinor -Value $version.Minor
Set-ItemProperty -LiteralPath $key -Name VersionBuild -Value $version.Build
