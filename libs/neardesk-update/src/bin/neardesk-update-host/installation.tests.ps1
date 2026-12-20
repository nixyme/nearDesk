$ErrorActionPreference = 'Stop'
$script = [ScriptBlock]::Create($env:NEARDESK_TEST_MAINTENANCE_SCRIPT)
$root = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'NearDesk'
$key = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NearDesk'
$env:NEARDESK_INSTALLATION_ROOT = $root
$env:NEARDESK_MAINTENANCE_ARGUMENT = '1.5.120'
$env:NEARDESK_UNINSTALL_WORKER = 'fixture worker'
$record = @{DisplayName='NearDesk'; InstallLocation=$root; WindowsInstaller=0; UninstallString='legacy'}
$other = @{DisplayName='NearDeskTest'; Running=$true; Shortcut='untouched'}
$record | Add-Member -MemberType ScriptMethod -Name GetValue -Value {param($name, $fallback) if ($this.ContainsKey($name)) { $this[$name] } else { $fallback }}
function Get-CimInstance($ClassName, $Filter) {
    if ($ClassName -ne 'Win32_Service' -or $Filter -cne "Name='NearDesk'") { throw 'foreign service query' }
    @{State='Running'; PathName=('"' + $root + '\NearDesk.exe" --service')}
}
function Test-Path($LiteralPath) { if ($LiteralPath -ine $key) { throw 'foreign path'; }; return $true }
function Get-Item($LiteralPath) { if ($LiteralPath -ine $key) { throw 'foreign registry access' }; $record }
$script:registrationWrites = 0
function Set-ItemProperty($LiteralPath, $Name, $Value) {
    if ($LiteralPath -ine $key) { throw 'foreign registry write' }
    $script:registrationWrites++
    $record[$Name] = $Value
}
function Get-ChildItem { throw 'maintenance enumerated directories' }
function Get-Process { throw 'maintenance enumerated processes' }
function Remove-Item { throw 'maintenance attempted removal' }
function Stop-Service { throw 'maintenance attempted to stop another service' }
$env:NEARDESK_MAINTENANCE_ACTION = 'register'
& $script
if ($record.UninstallWorker -cne 'fixture worker' -or $record.DisplayVersion -ne '1.5.120' -or
    $record.UninstallString -notmatch 'powershell\.exe" -NoLogo -NoProfile.*-Verb RunAs' -or
    $record.UninstallString -notmatch '-PassThru -Wait' -or
    $record.UninstallString -notmatch 'EncodedCommand ([A-Za-z0-9+/=]+)') { throw 'missing independent uninstall registration' }
$inner = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($Matches[1]))
if (!$inner.Contains("GetValue('UninstallWorker')") -or !$inner.Contains("'NearDesk' Remove 0") -or
    $inner.Contains('NearDeskTest') -or !$other.Running -or $other.Shortcut -ne 'untouched') { throw 'uninstaller identity changed' }
$script:registrationWrites = 0
& $script
if ($script:registrationWrites -ne 0) { throw 'matching registration was rewritten' }
$record.Remove('VersionBuild')
& $script
if ($script:registrationWrites -ne 1 -or $record.VersionBuild -ne 120) { throw 'selective repair failed' }
$record.InstallLocation = $root + '-other'
$record.UninstallString = 'protected'
try { & $script; throw 'foreign registration accepted' } catch { if ($_.Exception.Message -notlike '*belongs to a different installation*') { throw } }
if ($record.UninstallString -ne 'protected') { throw 'foreign registration was modified' }

$env:NEARDESK_MAINTENANCE_ACTION = 'verify-task'
$script:registeredTask = @{State='Ready'; Principal=@{UserId='SYSTEM'}; Actions=@(@{
    Execute=(Join-Path $root '.neardesk-update\host-helper.exe'); Arguments=('--run "'+$root+'"')})}
function Get-ScheduledTask($TaskPath, $TaskName) {
    if ($TaskPath -ne '\' -or $TaskName -ne 'NearDesk-update-recovery') { throw 'foreign task access' }
    $script:registeredTask
}
& $script
$script:registeredTask.State = 'Running'
try { & $script; throw 'running task accepted' } catch { if ($_.Exception.Message -notlike '*is running*') { throw } }
$script:registeredTask.State = 'Ready'
$script:registeredTask.Actions[0].Execute = $root + '-other\host-helper.exe'
try { & $script; throw 'foreign task accepted' } catch { if ($_.Exception.Message -notlike '*does not belong*') { throw } }

$env:NEARDESK_MAINTENANCE_ACTION = 'queued-task'
$script:registeredTask.Actions[0].Execute = Join-Path $root '.neardesk-update\host-helper.exe'
$script:registeredTask.State = 'Running'
if ((& $script) -ne 'present') { throw 'queued installer failed to recognize active recovery' }
$script:registeredTask = $null
if ((& $script) -ne 'missing') { throw 'missing recovery task was not distinguished' }
$script:registered = 0
$script:hash = 'A' * 64
$script:writable = $false
$helper = Join-Path $root '.neardesk-update\host-helper.exe'
function Get-FileHash($LiteralPath,$Algorithm) {
    if ($LiteralPath -ine $helper -or $Algorithm -ne 'SHA256') { throw 'unexpected recovery image' }
    @{Hash=$script:hash}
}
function Get-Item($LiteralPath,[switch]$Force) { @{Attributes=[IO.FileAttributes]::Normal} }
function Get-Acl($LiteralPath) {
    $acl=[Security.AccessControl.DirectorySecurity]::new()
    $sddl=if($script:writable){'O:BAG:SYD:(A;;FA;;;BU)'}else{'O:BAG:SYD:(A;;FA;;;BA)'}
    $acl.SetSecurityDescriptorSddlForm($sddl)
    $acl
}
function New-ScheduledTaskSettingsSet { 'settings' }
function New-ScheduledTaskPrincipal($UserId,$LogonType,$RunLevel) {
    if ($UserId -ne 'SYSTEM' -or $LogonType -ne 'ServiceAccount' -or $RunLevel -ne 'Highest') { throw 'unexpected recovery account' }
    @{UserId=$UserId}
}
function New-ScheduledTaskAction($Execute,$Argument) { @{Execute=$Execute;Arguments=$Argument} }
function New-ScheduledTaskTrigger { 'trigger' }
function Register-ScheduledTask($TaskPath,$TaskName,$Action,$Trigger,$Settings,$Principal,[switch]$Force) {
    if ($Force -or $TaskPath -ne '\' -or $TaskName -ne 'NearDesk-update-recovery' -or $Action.Execute -ine $helper -or
        $Action.Arguments -ne ('--run "'+$root+'"') -or $Trigger.Count -ne 3) { throw 'invalid new recovery task' }
    $script:registered++
    $script:registeredTask=@{State='Ready';Principal=$Principal;Actions=@($Action)}
}
$env:NEARDESK_MAINTENANCE_ACTION='restore-task'
$env:NEARDESK_MAINTENANCE_ARGUMENT='B'*64
try { & $script; throw 'unsigned helper accepted' } catch { if ($_.Exception.Message -notlike '*requires the signed*') { throw } }
$env:NEARDESK_MAINTENANCE_ARGUMENT=$script:hash
$script:writable=$true
try { & $script; throw 'writable helper accepted' } catch { if ($_.Exception.Message -notlike '*Writable recovery target*') { throw } }
$script:writable=$false
if ((& $script) -ne 'present' -or (& $script) -ne 'present' -or $script:registered -ne 1) {
    throw 'repeated recovery repair did not converge'
}

# The explicit maintenance entry must recover a missing task before reporting success.
$record.InstallLocation = $root
function Get-Item($LiteralPath,[switch]$Force) {
    if ($LiteralPath -eq $key) { return $record }
    @{Attributes=[IO.FileAttributes]::Normal}
}
$env:NEARDESK_MAINTENANCE_ACTION='reconcile'
$env:NEARDESK_MAINTENANCE_ARGUMENT=(@{version='1.5.120';helper_sha256=$script:hash} | ConvertTo-Json -Compress)
$script:registeredTask=$null
$record.DisplayVersion='old'
& $script
if ($script:registered -ne 2 -or $record.DisplayVersion -ne '1.5.120') {
    throw 'reconciliation reported success without restoring the enrolled task'
}
$script:registeredTask.State='Running'
& $script
if ($script:registered -ne 2) { throw 'reconciliation replaced an active task' }
