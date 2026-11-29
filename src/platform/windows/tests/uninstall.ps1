param([string]$Worker, [string]$TemporaryRoot)
$ErrorActionPreference = 'Stop'
$Name = 'NearDeskUninstallFixture'
$Root = Join-Path $TemporaryRoot ([Guid]::NewGuid().ToString('N'))
$null = [IO.Directory]::CreateDirectory($Root)
$Exe = Join-Path $Root "$Name.exe"
$Unknown = Join-Path $Root 'work-notes.txt'
$Nested = Join-Path $Root 'data\payload.dll'
$script:values = @{DisplayName=$Name; InstallLocation=$Root}
$script:entryExists = $true
$script:foreignService = $false
$script:fakeKey = 'NearDeskFixtureRegistry'
$script:record = New-Object PSObject
$script:record | Add-Member ScriptMethod GetValue { param($n,$fallback); if ($script:values.ContainsKey($n)) { return ,$script:values[$n] }; return ,$fallback }
$script:record | Add-Member ScriptMethod Close {}
$code = [scriptblock]::Create([IO.File]::ReadAllText($Worker))
function Get-Item { param($LiteralPath); if ($LiteralPath -ne $script:fakeKey -or !$script:entryExists) { throw "Unexpected registry read $LiteralPath" }; return $script:record }
function New-ItemProperty { param($LiteralPath,$Name,$PropertyType,[switch]$Force,$Value); if ($LiteralPath -ne $script:fakeKey) { throw 'Unexpected registry write' }; $script:values[$Name]=$Value }
function Get-CimInstance { param($ClassName,$Filter); if ($ClassName -ne 'Win32_Service') { throw 'Unexpected external query' }; if ($script:foreignService) { return @{PathName='C:\unrelated\NearDesk.exe --service'} } }
function Get-Process {}
function Get-NetFirewallRule { param($PolicyStore); process {} }
function Get-NetFirewallApplicationFilter { process {} }
function Remove-NetFirewallRule { process { if ($_) { throw 'Unexpected external deletion' } } }
function Test-Path { param($LiteralPath,$PathType)
    if ($LiteralPath -eq $script:fakeKey) { return $script:entryExists }
    if ($LiteralPath -notlike "$Root*") { return $false }
    return [IO.File]::Exists($LiteralPath) -or [IO.Directory]::Exists($LiteralPath)
}
function Remove-Item { param($LiteralPath,[switch]$Recurse,[switch]$Force)
    if ($LiteralPath -ne $script:fakeKey) { throw "Unexpected removal $LiteralPath" }
    $script:entryExists=$false
}
try {
    [IO.File]::WriteAllText($Exe,'binary')
    $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Nested))
    [IO.File]::WriteAllText($Nested,'payload')
    & $code $script:fakeKey $Name Inventory 0
    [IO.File]::WriteAllText($Unknown,'user file added after installation')
    $script:foreignService = $true
    $failed = $false
    try { & $code $script:fakeKey $Name Remove 0 } catch { $failed=$true }
    if (!$failed -or !$script:entryExists -or ![IO.File]::Exists($Exe)) { throw 'Foreign service ownership was ignored' }
    $script:foreignService = $false
    $lock = [IO.File]::Open($Nested,'Open','Read','None')
    try {
        $failed = $false
        try { & $code $script:fakeKey $Name Remove 0 } catch { $failed=$true }
        if (!$failed -or !$script:entryExists) { throw 'Locked file deletion reported success' }
    } finally { $lock.Dispose() }
    & $code $script:fakeKey $Name Remove 0
    if ($script:entryExists -or [IO.File]::Exists($Nested) -or [IO.File]::Exists($Exe)) { throw 'Retry left installed files or registration behind' }
    if ([IO.File]::ReadAllText($Unknown) -ne 'user file added after installation') { throw 'User file was modified' }
    Write-Output 'PASS uninstall ownership, locked-file retry, final registration, and unrelated file preservation'
} finally {
    # Only the randomly created fixture can be removed here.
    [IO.Directory]::Delete($Root,$true)
}
