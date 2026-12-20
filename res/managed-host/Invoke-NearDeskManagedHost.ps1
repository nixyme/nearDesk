param(
    [Parameter(Mandatory = $true)]
    [string]$RequestPath
)

$ErrorActionPreference = 'Stop'
$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

function Write-Result([hashtable]$Result) {
    $Result['finished_at'] = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $Result | ConvertTo-Json -Depth 32 -Compress
}

function Fail-Result([string]$Code, [string]$Message, [hashtable]$Result) {
    $Result['status'] = 'failed'
    $Result['errors'] = @(@{ code = $Code; message = $Message })
    Write-Result $Result
    exit 0
}

function Test-Allowed([string]$Operation, $Request) {
    if ($null -eq $Request.allowed_operations) { return $false }
    return @($Request.allowed_operations) -contains $Operation
}

function Assert-SafeId([string]$Value, [string]$Name) {
    if ([string]::IsNullOrWhiteSpace($Value) -or $Value -notmatch '^[A-Za-z0-9_.-]{1,128}$') {
        throw "$Name is invalid"
    }
}

function Get-FileHashValue([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Write-AtomicText([string]$Path, [string]$Text) {
    $parent = Split-Path -Parent $Path
    New-Item -ItemType Directory -Force -Path $parent | Out-Null
    $temp = "$Path.pending.$([Guid]::NewGuid().ToString('N'))"
    [System.IO.File]::WriteAllText($temp, $Text, $Utf8NoBom)
    Move-Item -LiteralPath $temp -Destination $Path -Force
}

function Copy-Backup([string]$Path, [string]$BackupRoot, [hashtable]$Manifest, [string]$Name) {
    $entry = @{ name = $Name; path = $Path; existed = $false; before_hash = $null; after_hash = $null; backup = $null }
    if (Test-Path -LiteralPath $Path -PathType Leaf) {
        $entry.existed = $true
        $entry.before_hash = Get-FileHashValue $Path
        $backup = Join-Path $BackupRoot $Name
        Copy-Item -LiteralPath $Path -Destination $backup -Force
        $entry.backup = $backup
    }
    $Manifest.files += $entry
    return $entry
}

function Get-AdminState {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    $admin = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    $integrity = 'Unknown'
    try {
        $groups = whoami.exe /groups /fo csv 2>$null | ConvertFrom-Csv
        $row = $groups | Where-Object { $_.'Group Name' -match 'Mandatory Label\\(High|System) Mandatory Level' } | Select-Object -First 1
        if ($row.'Group Name' -match 'System') { $integrity = 'System' }
        elseif ($row.'Group Name' -match 'High') { $integrity = 'High' }
        elseif ($row) { $integrity = 'Medium' }
    } catch {}
    return @{ user = "$env:USERDOMAIN\$env:USERNAME"; is_admin = $admin; integrity_level = $integrity }
}

function Get-OpenSshState {
    $sshd = Join-Path $env:WINDIR 'System32\OpenSSH\sshd.exe'
    $capability = $null
    try { $capability = Get-WindowsCapability -Online -Name 'OpenSSH.Server~~~~0.0.1.0' -ErrorAction Stop } catch {}
    $service = Get-Service -Name sshd -ErrorAction SilentlyContinue
    return @{
        installed = (Test-Path -LiteralPath $sshd -PathType Leaf) -or ($null -ne $capability -and $capability.State -eq 'Installed')
        sshd_path = $sshd
        capability_state = if ($capability) { [string]$capability.State } else { 'Unknown' }
        service_exists = $null -ne $service
        service_status = if ($service) { [string]$service.Status } else { 'Missing' }
        startup_type = if ($service) { [string]$service.StartType } else { 'Missing' }
    }
}

function Get-ManagedBlock([string]$User) {
    $lines = @(
        '# BEGIN NearDesk managed policy v1'
        'PubkeyAuthentication yes'
        'PasswordAuthentication no'
        'KbdInteractiveAuthentication no'
        'AuthorizedKeysFile __PROGRAMDATA__/ssh/administrators_authorized_keys'
    )
    if (-not [string]::IsNullOrWhiteSpace($User)) { $lines += "AllowUsers $User" }
    $lines += '# END NearDesk managed policy v1'
    return ($lines -join "`r`n") + "`r`n"
}

function Merge-ManagedBlock([string]$Text, [string]$Block) {
    $begin = '# BEGIN NearDesk managed policy v1'
    $end = '# END NearDesk managed policy v1'
    $pattern = '(?ms)^' + [regex]::Escape($begin) + '.*?^' + [regex]::Escape($end) + '\r?\n?'
    if ([regex]::IsMatch($Text, $pattern)) { return [regex]::Replace($Text, $pattern, $Block) }
    if ($Text.Length -gt 0 -and -not $Text.EndsWith("`n")) { $Text += "`r`n" }
    return $Text + $Block
}

function Patch-CodexToml([string]$Path, [string]$ApprovalPolicy, [string]$SandboxMode) {
    $text = if (Test-Path -LiteralPath $Path -PathType Leaf) { [System.IO.File]::ReadAllText($Path) } else { '' }
    $newline = if ($text.Contains("`r`n")) { "`r`n" } else { "`n" }
    $lines = [System.Collections.Generic.List[string]]::new()
    if ($text.Length -gt 0) { foreach ($line in ($text -split "`r?`n", 0)) { [void]$lines.Add($line) } }
    $rootEnd = $lines.Count
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match '^\s*\[') { $rootEnd = $i; break }
    }
    $wanted = @{}
    if ($ApprovalPolicy) { $wanted['approval_policy'] = $ApprovalPolicy }
    if ($SandboxMode) { $wanted['sandbox_mode'] = $SandboxMode }
    foreach ($key in $wanted.Keys) {
        $found = $false
        for ($i = 0; $i -lt $rootEnd; $i++) {
            if ($lines[$i] -match ('^\s*' + [regex]::Escape($key) + '\s*=')) {
                $lines[$i] = "$key = `"$($wanted[$key])`""
                $found = $true
                break
            }
        }
        if (-not $found) { $lines.Insert(0, "$key = `"$($wanted[$key])`"") ; $rootEnd++ }
    }
    return ($lines -join $newline).TrimEnd("`r", "`n") + $newline
}

function Get-AuthorizedKeyPath($Profile) {
    if ($Profile.authorized_keys_path) { return [string]$Profile.authorized_keys_path }
    return (Join-Path $env:ProgramData 'ssh\administrators_authorized_keys')
}

function Add-AuthorizedKey([string]$Path, [string]$PublicKey, [string]$BackupRoot, [hashtable]$Manifest) {
    if ([string]::IsNullOrWhiteSpace($PublicKey) -or $PublicKey -match '[\r\n]') { throw 'public_key must be one SSH public-key line' }
    if ($PublicKey -notmatch '^ssh-ed25519\s+[^\s]+(?:\s+.*)?$') { throw 'only an Ed25519 public key is accepted' }
    $entry = Copy-Backup $Path $BackupRoot $Manifest 'administrators_authorized_keys.before'
    $old = if ($entry.existed) { [System.IO.File]::ReadAllText($Path) } else { '' }
    $lines = @($old -split "`r?`n" | Where-Object { $_ -and $_.Trim() })
    $same = $lines | Where-Object { ($_ -split '\s+')[0..1] -join ' ' -eq (($PublicKey -split '\s+')[0..1] -join ' ') }
    $added = $false
    if (-not $same) { $lines += $PublicKey.Trim(); $added = $true }
    Write-AtomicText $Path (($lines -join "`r`n") + "`r`n")
    $entry.after_hash = Get-FileHashValue $Path
    $Manifest.key_added = $added
    $Manifest.public_key = $PublicKey.Trim()
    return @{ added = $added; path = $Path; hash = $entry.after_hash }
}

function Set-AuthorizedKeyAcl([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { throw "authorized keys file is missing: $Path" }
    & icacls.exe $Path /inheritance:r /grant:r 'SYSTEM:(F)' 'Administrators:(F)' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls failed with exit code $LASTEXITCODE" }
    return @{ path = $Path; acl = 'SYSTEM:F,Administrators:F' }
}

function Set-ManagedFirewall([string]$HostId, [string[]]$Sources, [hashtable]$Manifest) {
    if (-not $Sources -or $Sources.Count -eq 0) { throw 'source_addresses must contain at least one address' }
    $name = "NearDesk Managed SSH - $HostId"
    $existing = Get-NetFirewallRule -DisplayName $name -ErrorAction SilentlyContinue
    if ($existing -and $existing.Group -ne 'NearDesk Managed Host') { throw "firewall rule already exists with a different owner: $name" }
    if (-not $existing) {
        New-NetFirewallRule -DisplayName $name -Group 'NearDesk Managed Host' -Direction Inbound -Action Allow -Protocol TCP -LocalPort 22 -RemoteAddress $Sources -Profile Any | Out-Null
        $Manifest.firewall_created = $true
    } else {
        $filter = Get-NetFirewallAddressFilter -AssociatedNetFirewallRule $existing
        $Manifest.firewall_modified = $true
        $Manifest.firewall_before = @($filter.RemoteAddress)
        Set-NetFirewallRule -DisplayName $name -RemoteAddress $Sources -Enabled True | Out-Null
        $Manifest.firewall_created = $false
    }
    $Manifest.firewall_name = $name
    $Manifest.firewall_after = @($Sources)
    return @{ name = $name; sources = @($Sources); enabled = $true }
}

function Get-CodexCheck($Profile) {
    if (-not $Profile.codex_path) { return @{ configured = $false; reason = 'codex_path_not_provided' } }
    $path = [string]$Profile.codex_path
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return @{ configured = $false; reason = 'codex_config_missing'; path = $path } }
    $text = [System.IO.File]::ReadAllText($path)
    return @{
        configured = $true
        path = $path
        approval_policy = ([regex]::Match($text, '(?m)^\s*approval_policy\s*=\s*"([^"]+)"')).Groups[1].Value
        sandbox_mode = ([regex]::Match($text, '(?m)^\s*sandbox_mode\s*=\s*"([^"]+)"')).Groups[1].Value
        hash = Get-FileHashValue $path
    }
}

function Get-Checks($Profile, $KeyPath, $FirewallName) {
    $ssh = Get-OpenSshState
    $syntax = $false
    $sshd = $ssh.sshd_path
    $config = Join-Path $env:ProgramData 'ssh\sshd_config'
    if (Test-Path -LiteralPath $sshd -PathType Leaf -and Test-Path -LiteralPath $config -PathType Leaf) {
        & $sshd -t -f $config 2>$null
        $syntax = $LASTEXITCODE -eq 0
    }
    $keyPresent = $false
    if ($Profile.public_key -and (Test-Path -LiteralPath $KeyPath -PathType Leaf)) {
        $keyPresent = [System.IO.File]::ReadAllLines($KeyPath) -contains ([string]$Profile.public_key).Trim()
    }
    $firewall = if ($FirewallName) { Get-NetFirewallRule -DisplayName $FirewallName -ErrorAction SilentlyContinue } else { $null }
    return @{
        host = $env:COMPUTERNAME
        identity = Get-AdminState
        openssh = $ssh
        sshd_syntax_valid = $syntax
        authorized_key_present = $keyPresent
        firewall_rule_present = $null -ne $firewall
        firewall_rule_enabled = if ($firewall) { [string]$firewall.Enabled -eq 'True' } else { $false }
        codex = Get-CodexCheck $Profile
    }
}

try {
    $request = Get-Content -LiteralPath $RequestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    Assert-SafeId ([string]$request.request_id) 'request_id'
    $mode = [string]$request.mode
    $hostId = [string]$request.host_id
    if ($hostId) { Assert-SafeId $hostId 'host_id' }
    $started = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $result = @{
        host_id = $hostId
        hostname = $env:COMPUTERNAME
        bootstrap_version = [string]$request.bootstrap_version
        request_id = [string]$request.request_id
        started_at = $started
        status = 'unknown'
        actions = @()
        checks = @{}
        errors = @()
        warnings = @()
    }
    $permission = Get-AdminState
    $result.checks.identity = $permission

    if ($mode -eq 'probe') {
        $result.status = 'healthy'
        $result.checks.openssh = Get-OpenSshState
        $result.checks.codex = Get-CodexCheck $request.profile
        Write-Result $result
        exit 0
    }

    if ($mode -eq 'verify') {
        $keyPath = Get-AuthorizedKeyPath $request.profile
        $ruleName = if ($request.profile.firewall_rule_name) { [string]$request.profile.firewall_rule_name } else { "NearDesk Managed SSH - $hostId" }
        $result.checks = Get-Checks $request.profile $keyPath $ruleName
        $healthy = $result.checks.identity.is_admin -eq $true -and $result.checks.openssh.installed -eq $true -and $result.checks.sshd_syntax_valid -eq $true -and $result.checks.authorized_key_present -eq $true
        if ($request.profile.source_addresses -and $request.profile.source_addresses.Count -gt 0) { $healthy = $healthy -and $result.checks.firewall_rule_present }
        if ($request.profile.codex_path -and $request.profile.codex_approval_policy) { $healthy = $healthy -and $result.checks.codex.approval_policy -eq $request.profile.codex_approval_policy }
        if ($request.profile.codex_path -and $request.profile.codex_sandbox_mode) { $healthy = $healthy -and $result.checks.codex.sandbox_mode -eq $request.profile.codex_sandbox_mode }
        $result.status = if ($healthy) { 'healthy' } else { 'drifted' }
        Write-Result $result
        exit 0
    }

    if ($mode -eq 'rotate_keys') {
        if (-not $permission.is_admin) { Fail-Result 'administrator_required' 'Key rotation requires an elevated Administrator or SYSTEM session' $result }
        $newKey = [string]$request.new_public_key
        if ([string]::IsNullOrWhiteSpace($newKey) -or $newKey -notmatch '^ssh-ed25519\s+[^\s]+(?:\s+.*)?$' -or $newKey -match '[\r\n]') { Fail-Result 'invalid_public_key' 'new_public_key must be one Ed25519 SSH public-key line' $result }
        $keyPath = Get-AuthorizedKeyPath $request.profile
        $backupRoot = Join-Path (Join-Path $env:ProgramData 'NearDesk\managed-hosts\backups') ([string]$request.request_id)
        New-Item -ItemType Directory -Force -Path $backupRoot | Out-Null
        $manifest = @{ request_id = $request.request_id; host_id = $hostId; files = @(); firewall_created = $false; firewall_modified = $false; firewall_name = $null; firewall_before = @(); firewall_after = @(); key_added = $false; public_key = $newKey }
        $entry = Copy-Backup $keyPath $backupRoot $manifest 'administrators_authorized_keys.before'
        $oldText = if ($entry.existed) { [System.IO.File]::ReadAllText($keyPath) } else { '' }
        $oldKey = [string]$request.profile.public_key
        $lines = @($oldText -split "`r?`n" | Where-Object { $_ -and $_.Trim() })
        $newIdentity = ($newKey -split '\s+')[0..1] -join ' '
        if (-not (($lines | ForEach-Object { ($_ -split '\s+')[0..1] -join ' ' }) -contains $newIdentity)) {
            $lines += $newKey.Trim()
            $manifest.key_added = $true
        }
        if ($request.remove_old -eq $true -and $oldKey) {
            $oldIdentity = ($oldKey -split '\s+')[0..1] -join ' '
            $lines = @($lines | Where-Object { (($_ -split '\s+')[0..1] -join ' ') -ne $oldIdentity })
        }
        Write-AtomicText $keyPath (($lines -join "`r`n") + "`r`n")
        $entry.after_hash = Get-FileHashValue $keyPath
        Set-AuthorizedKeyAcl $keyPath | Out-Null
        $manifestPath = Join-Path $backupRoot 'manifest.json'
        $manifest | ConvertTo-Json -Depth 16 | Set-Content -LiteralPath $manifestPath -Encoding UTF8
        $request.profile.public_key = $newKey
        $result.checks = Get-Checks $request.profile $keyPath $null
        $result.backup_id = $request.request_id
        $result.status = if ($result.checks.authorized_key_present) { 'healthy' } else { 'drifted' }
        Write-Result $result
        exit 0
    }

    if (-not $permission.is_admin) {
        Fail-Result 'administrator_required' 'Bootstrap requires an elevated Administrator or SYSTEM session' $result
    }
    $backupRoot = Join-Path (Join-Path $env:ProgramData 'NearDesk\managed-hosts\backups') ([string]$request.request_id)
    New-Item -ItemType Directory -Force -Path $backupRoot | Out-Null
    $manifestPath = Join-Path $backupRoot 'manifest.json'
    if ($mode -eq 'rollback') {
        if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) { Fail-Result 'backup_not_found' "No NearDesk backup exists for request $($request.request_id)" $result }
        $manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $conflicts = @()
        foreach ($entry in @($manifest.files)) {
            $current = Get-FileHashValue ([string]$entry.path)
            if ($current -ne $entry.after_hash) { $conflicts += [string]$entry.path; continue }
            if ($entry.existed) { Copy-Item -LiteralPath $entry.backup -Destination $entry.path -Force }
            elseif (Test-Path -LiteralPath $entry.path -PathType Leaf) { Remove-Item -LiteralPath $entry.path -Force }
        }
        if ($manifest.firewall_name) {
            if ($manifest.firewall_created) {
                Remove-NetFirewallRule -DisplayName $manifest.firewall_name -ErrorAction SilentlyContinue
            } elseif ($manifest.firewall_modified) {
                $rule = Get-NetFirewallRule -DisplayName $manifest.firewall_name -ErrorAction SilentlyContinue
                if (-not $rule) { $conflicts += "firewall:$($manifest.firewall_name)" }
                else {
                    $filter = Get-NetFirewallAddressFilter -AssociatedNetFirewallRule $rule
                    $current = @($filter.RemoteAddress)
                    $expected = @($manifest.firewall_after)
                    $different = Compare-Object -ReferenceObject $expected -DifferenceObject $current
                    if ($different) { $conflicts += "firewall:$($manifest.firewall_name)" }
                    else { Set-NetFirewallRule -DisplayName $manifest.firewall_name -RemoteAddress @($manifest.firewall_before) | Out-Null }
                }
            }
        }
        if ($conflicts.Count -gt 0) { $result.status = 'rollback_conflict'; $result.errors = @(@{code='rollback_conflict';message='Files changed after bootstrap';paths=$conflicts}) }
        else { $result.status = 'rolled_back' }
        Write-Result $result
        exit 0
    }

    $dryRun = $request.dry_run -eq $true
    if (-not $dryRun -and ($mode -eq 'bootstrap' -or $mode -eq 'rotate_keys') -and (Test-Path -LiteralPath $manifestPath -PathType Leaf)) {
        $existing = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
        if ([string]$existing.host_id -ne $hostId) { Fail-Result 'request_id_reused' 'request_id already belongs to another host' $result }
        if ($mode -eq 'rotate_keys' -and $existing.public_key) { $request.profile.public_key = [string]$existing.public_key }
        $keyPath = Get-AuthorizedKeyPath $request.profile
        $result.checks = Get-Checks $request.profile $keyPath ("NearDesk Managed SSH - $hostId")
        $result.backup_id = $request.request_id
        $result.idempotent_reuse = $true
        $healthy = $result.checks.authorized_key_present -and (($mode -eq 'rotate_keys') -or $result.checks.sshd_syntax_valid)
        $result.status = if ($healthy) { 'healthy' } else { 'drifted' }
        Write-Result $result
        exit 0
    }
    $actions = New-Object System.Collections.Generic.List[string]
    if (Test-Allowed 'install_openssh' $request) { [void]$actions.Add('install_openssh') }
    if (Test-Allowed 'configure_sshd' $request) { [void]$actions.Add('configure_sshd') }
    if (Test-Allowed 'authorized_keys' $request) { [void]$actions.Add('authorized_keys') }
    if (Test-Allowed 'firewall' $request) { [void]$actions.Add('firewall') }
    if (Test-Allowed 'codex' $request) { [void]$actions.Add('codex') }
    if (Test-Allowed 'restart_sshd' $request) { [void]$actions.Add('restart_sshd') }
    $result.actions = @($actions)
    if ($dryRun) {
        $result.status = 'dry_run'
        $result.checks.openssh = Get-OpenSshState
        $result.checks.codex = Get-CodexCheck $request.profile
        $result.plan = @($actions | ForEach-Object { @{ operation = $_; effect = 'would_apply'; reversible = $true } })
        Write-Result $result
        exit 0
    }

    $manifest = @{ request_id = $request.request_id; host_id = $hostId; files = @(); firewall_created = $false; firewall_modified = $false; firewall_name = $null; firewall_before = @(); firewall_after = @(); key_added = $false; public_key = $null }
    $configPath = Join-Path $env:ProgramData 'ssh\sshd_config'
    $keyPath = Get-AuthorizedKeyPath $request.profile
    if ($actions -contains 'install_openssh') {
        $state = Get-OpenSshState
        if (-not $state.installed) {
            Add-WindowsCapability -Online -Name 'OpenSSH.Server~~~~0.0.1.0' | Out-Null
        }
    }
    if ($actions -contains 'configure_sshd') {
        $entry = Copy-Backup $configPath $backupRoot $manifest 'sshd_config.before'
        $old = if ($entry.existed) { [System.IO.File]::ReadAllText($configPath) } else { '' }
        Write-AtomicText $configPath (Merge-ManagedBlock $old (Get-ManagedBlock ([string]$request.profile.ssh_user)))
        $entry.after_hash = Get-FileHashValue $configPath
        $sshd = Join-Path $env:WINDIR 'System32\OpenSSH\sshd.exe'
        & $sshd -t -f $configPath 2>$null
        if ($LASTEXITCODE -ne 0) { throw 'sshd_config syntax validation failed. The previous file remains in the NearDesk backup.' }
    }
    if ($actions -contains 'authorized_keys') {
        Add-AuthorizedKey $keyPath ([string]$request.profile.public_key) $backupRoot $manifest | Out-Null
        Set-AuthorizedKeyAcl $keyPath | Out-Null
    }
    if ($actions -contains 'firewall') {
        Set-ManagedFirewall $hostId @($request.profile.source_addresses) $manifest | Out-Null
    }
    if ($actions -contains 'codex') {
        $codex = [string]$request.profile.codex_path
        if ([string]::IsNullOrWhiteSpace($codex)) { throw 'codex_path is required when codex is selected' }
        $entry = Copy-Backup $codex $backupRoot $manifest 'codex_config.before'
        Write-AtomicText $codex (Patch-CodexToml $codex ([string]$request.profile.codex_approval_policy) ([string]$request.profile.codex_sandbox_mode))
        $entry.after_hash = Get-FileHashValue $codex
    }
    if ($actions -contains 'restart_sshd') {
        Set-Service -Name sshd -StartupType Automatic
        Restart-Service -Name sshd -Force
    } elseif ($actions -contains 'configure_sshd' -or $actions -contains 'authorized_keys') {
        Set-Service -Name sshd -StartupType Automatic
        if ((Get-Service -Name sshd).Status -ne 'Running') { Start-Service -Name sshd }
    }
    $manifest | ConvertTo-Json -Depth 16 | Set-Content -LiteralPath $manifestPath -Encoding UTF8
    $result.checks = Get-Checks $request.profile $keyPath ("NearDesk Managed SSH - $hostId")
    $result.backup_id = $request.request_id
    $result.status = if ($result.checks.sshd_syntax_valid -and $result.checks.authorized_key_present) { 'healthy' } else { 'drifted' }
    if (Test-Path -LiteralPath $manifestPath -PathType Leaf) { $result.manifest_path = $manifestPath }
    Write-Result $result
} catch {
    $result = if ($result) { $result } else { @{ status = 'failed'; errors = @() } }
    Fail-Result 'bootstrap_failed' $_.Exception.Message $result
}
