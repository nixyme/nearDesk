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

if ($env:NEARDESK_MAINTENANCE_ACTION -eq 'verify-task') {
    $task = Get-ScheduledTask -TaskPath '\' -TaskName 'NearDesk-update-recovery'
    if ($task.State -eq 'Running') { throw 'Recovery task is running; retry the installer' }
    if ($task.Principal.UserId -notin 'SYSTEM','NT AUTHORITY\SYSTEM','S-1-5-18' -or
        @($task.Actions).Count -ne 1 -or
        $task.Actions[0].Execute -ine (Join-Path $root '.neardesk-update\host-helper.exe') -or
        $task.Actions[0].Arguments -ine ('--run "' + $root + '"')) {
        throw 'Recovery task does not belong to this installation'
    }
    return
}
if ($env:NEARDESK_MAINTENANCE_ACTION -ne 'register') { throw 'Invalid maintenance action' }

$key = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NearDesk'
$versionText = $env:NEARDESK_INSTALLATION_VERSION
$version = [Version]($versionText.Split('-')[0])
if (Test-Path -LiteralPath $key) {
    $entry = Get-Item -LiteralPath $key
    if ($entry.GetValue('DisplayName') -ine 'NearDesk' -or $entry.GetValue('InstallLocation') -ine $root) {
        throw 'Uninstall entry belongs to a different installation'
    }
    if ($entry.GetValue('WindowsInstaller', 0) -ne 0) { throw 'Installation is managed by Windows Installer' }
} else {
    throw 'Current installation has no EXE uninstall registration'
}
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
