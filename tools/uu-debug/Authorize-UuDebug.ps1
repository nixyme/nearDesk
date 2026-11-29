[CmdletBinding(SupportsShouldProcess = $true, ConfirmImpact = 'Medium')]
param(
    [Parameter(Mandatory = $true)][string]$PublicKeyPath,
    [Parameter(Mandatory = $true)][string]$ExpectedComputerName,
    [Parameter(Mandatory = $true)][string]$ExpectedUserName,
    [switch]$AllowSharedAdministratorKeys
)

# Run on the SSH server as the account being authorized. This script changes
# only AuthorizedKeysFile. It does not install/start SSH or change its policy.
$ErrorActionPreference = 'Stop'
if ($env:COMPUTERNAME -ine $ExpectedComputerName -or $env:USERNAME -ine $ExpectedUserName) {
    throw 'Computer/account does not match the requested SSH target.'
}
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
$adminSid = New-Object Security.Principal.SecurityIdentifier('S-1-5-32-544')
$systemSid = New-Object Security.Principal.SecurityIdentifier('S-1-5-18')
$sshd = Join-Path $env:WINDIR 'System32\OpenSSH\sshd.exe'
$keygen = Join-Path $env:WINDIR 'System32\OpenSSH\ssh-keygen.exe'
$key = [IO.File]::ReadAllText((Resolve-Path -LiteralPath $PublicKeyPath).Path).Trim()
if ($key -notmatch '^ssh-ed25519 [A-Za-z0-9+/]+={0,2}( [^\r\n]*)?$') {
    throw 'Expected one Ed25519 public key, never a private key.'
}
$fingerprint = & $keygen -l -f $PublicKeyPath
if ($LASTEXITCODE -ne 0) { throw 'Invalid public key.' }
$configuration = @(& $sshd -T -C "user=$ExpectedUserName,host=localhost,addr=127.0.0.1,laddr=127.0.0.1,lport=22")
if ($LASTEXITCODE -ne 0) { throw 'Cannot inspect the effective SSH server configuration.' }
$entry = @($configuration | Where-Object { $_ -match '^authorizedkeysfile ' })
if ($entry.Count -ne 1) { throw 'Cannot determine AuthorizedKeysFile.' }
$configured = $entry[0].Substring('authorizedkeysfile '.Length).Trim().Replace('\', '/')
$shared = $configured -ieq '__PROGRAMDATA__/ssh/administrators_authorized_keys'
if ($shared) {
    if (-not $AllowSharedAdministratorKeys) {
        throw 'This SSH configuration shares keys among administrator accounts. Review that scope, then explicitly pass -AllowSharedAdministratorKeys to authorize it.'
    }
    if (-not $principal.IsInRole($adminSid)) { throw 'Run in an elevated PowerShell for administrator keys.' }
    $destination = Join-Path $env:ProgramData 'ssh\administrators_authorized_keys'
} elseif ($configured -in @('.ssh/authorized_keys', '%h/.ssh/authorized_keys')) {
    $destination = Join-Path $env:USERPROFILE '.ssh\authorized_keys'
} else {
    throw "Custom AuthorizedKeysFile requires manual review: $configured"
}
$parent = Split-Path -Parent $destination
$cursor = $destination
while ($cursor) {
    if (Test-Path -LiteralPath $cursor) {
        if ((Get-Item -Force -LiteralPath $cursor).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Refusing a reparse point: $cursor"
        }
    }
    $next = Split-Path -Parent $cursor
    if ($next -eq $cursor) { break }
    $cursor = $next
}
$existing = if (Test-Path -LiteralPath $destination) { [IO.File]::ReadAllText($destination) } else { '' }
$blob = ($key -split ' ')[1]
$alreadyPresent = @($existing -split '\r?\n' | Where-Object { $_ -match ('(^|\s)ssh-ed25519\s+' + [regex]::Escape($blob) + '(\s|$)') }).Count -gt 0
if ($alreadyPresent) {
    [pscustomobject]@{ state='already_present'; path=$destination; fingerprint=[string]$fingerprint } | ConvertTo-Json -Compress
    return
}
Write-Host "Target: $env:COMPUTERNAME / $env:USERNAME"
Write-Host "Key: $fingerprint"
if ($shared) { Write-Host 'Scope: all administrator accounts using the shared AuthorizedKeysFile.' }
if (-not $PSCmdlet.ShouldProcess($destination, 'Append this SSH public key')) { return }
if (-not (Test-Path -LiteralPath $parent)) { [void][IO.Directory]::CreateDirectory($parent) }
$backup = $null
if (Test-Path -LiteralPath $destination) {
    $backup = $destination + '.uu-debug-' + [Guid]::NewGuid().ToString('N') + '.bak'
    [IO.File]::Copy($destination, $backup, $false)
    Set-Acl -LiteralPath $backup -AclObject (Get-Acl -LiteralPath $destination)
} else {
    $file = [IO.File]::Open($destination, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
    $file.Dispose()
    $acl = New-Object Security.AccessControl.FileSecurity
    $acl.SetAccessRuleProtection($true, $false)
    $owner = if ($shared) { $adminSid } else { $identity.User }
    $acl.SetOwner($owner)
    foreach ($sid in @($owner, $adminSid, $systemSid)) {
        $rule = New-Object Security.AccessControl.FileSystemAccessRule($sid, 'FullControl', 'Allow')
        $acl.AddAccessRule($rule)
    }
    Set-Acl -LiteralPath $destination -AclObject $acl
}
# Lock while appending, then re-read to preserve additions made since inspection.
$stream = [IO.File]::Open($destination, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::Read)
try {
    $reader = New-Object IO.StreamReader($stream, [Text.Encoding]::UTF8, $true, 4096, $true)
    $current = $reader.ReadToEnd()
    $reader.Dispose()
    if ($current -notmatch ('(?m)(^|\s)ssh-ed25519\s+' + [regex]::Escape($blob) + '(\s|$)')) {
        $prefix = if ($stream.Length -gt 0 -and -not $current.EndsWith("`n")) { "`r`n" } else { '' }
        $bytes = [Text.Encoding]::UTF8.GetBytes($prefix + $key + "`r`n")
        [void]$stream.Seek(0, [IO.SeekOrigin]::End)
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush($true)
    }
} finally { $stream.Dispose() }
[pscustomobject]@{ state='authorized'; path=$destination; backup=$backup; fingerprint=[string]$fingerprint } | ConvertTo-Json -Compress
