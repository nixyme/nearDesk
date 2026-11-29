$ErrorActionPreference = 'Stop'
$script = [ScriptBlock]::Create($env:NEARDESK_TEST_MAINTENANCE_SCRIPT)
$root = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'NearDesk'
$key = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\NearDesk'
$env:NEARDESK_INSTALLATION_ROOT = $root
$env:NEARDESK_INSTALLATION_VERSION = '1.5.120'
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
function Set-ItemProperty($LiteralPath, $Name, $Value) {
    if ($LiteralPath -ine $key) { throw 'foreign registry write' }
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
$record.InstallLocation = $root + '-other'
$record.UninstallString = 'protected'
try { & $script; throw 'foreign registration accepted' } catch { if ($_.Exception.Message -notlike '*belongs to a different installation*') { throw } }
if ($record.UninstallString -ne 'protected') { throw 'foreign registration was modified' }

$env:NEARDESK_MAINTENANCE_ACTION = 'verify-task'
$task = @{State='Ready'; Principal=@{UserId='SYSTEM'}; Actions=@(@{
    Execute=(Join-Path $root '.neardesk-update\host-helper.exe'); Arguments=('--run "'+$root+'"')})}
function Get-ScheduledTask($TaskPath, $TaskName) {
    if ($TaskPath -ne '\' -or $TaskName -ne 'NearDesk-update-recovery') { throw 'foreign task access' }
    $task
}
& $script
$task.State = 'Running'
try { & $script; throw 'running task accepted' } catch { if ($_.Exception.Message -notlike '*is running*') { throw } }
$task.State = 'Ready'
$task.Actions[0].Execute = $root + '-other\host-helper.exe'
try { & $script; throw 'foreign task accepted' } catch { if ($_.Exception.Message -notlike '*does not belong*') { throw } }
