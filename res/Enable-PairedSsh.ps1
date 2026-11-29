# Runs from the elevated NearDesk installer. Only machine-owned paths are written.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = New-Object Text.UTF8Encoding($false)
$base = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) 'ssh'
$config = Join-Path $base 'sshd_config'
$fresh = !(Test-Path -LiteralPath $config)
$dir = Join-Path $base 'NearDeskTrust'
$ca = Join-Path $dir 'authority'
$marker = Join-Path $dir 'account'
$utf8 = New-Object System.Text.UTF8Encoding($false)
function Assert-MachinePath($path) {
    $item = Get-Item -LiteralPath $path -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Unexpected link: $path" }
    $acl = Get-Acl -LiteralPath $path
    $owner = $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value
    $trusted = @('S-1-5-18','S-1-5-32-544','S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
    if ($trusted -notcontains $owner) { throw "Unexpected owner: $path" }
    foreach ($a in $acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])) {
        if (($a.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -ne 0) { continue }
        if ($a.AccessControlType -eq 'Allow' -and $trusted -notcontains $a.IdentityReference.Value -and
            ([int]$a.FileSystemRights -band 0xD0156)) { throw "Unsafe write permission: $path" }
    }
}
function Invoke-OpenSsh($program, [string[]]$arguments) {
    $out = & $program @arguments
    if ($LASTEXITCODE -ne 0) { throw "OpenSSH operation failed ($LASTEXITCODE)" }
    return $out
}
$receipt = Join-Path $dir 'ownership-v2.json'
$reload = Join-Path $dir 'reload-pending'
$remove = $env:NEARDESK_SSH_OPERATION -eq 'remove'
if ($remove) {
    if (!(Test-Path -LiteralPath $dir)) { return }
    Assert-MachinePath $base
    Assert-MachinePath $dir
    if (!(Test-Path -LiteralPath $receipt) -and !(Test-Path -LiteralPath $marker)) { return }
    $account = if (Test-Path -LiteralPath $marker) { ([IO.File]::ReadAllText($marker)).Trim() }
               else { ([IO.File]::ReadAllText($receipt) | ConvertFrom-Json).account }
    $daemon = Join-Path ([Environment]::SystemDirectory) 'OpenSSH/sshd.exe'
    $service = Get-Service sshd -ErrorAction SilentlyContinue
    if ($service) {
        $serviceInfo = Get-CimInstance Win32_Service -Filter "Name='sshd'"
        if ($serviceInfo.PathName -match '^"([^"]+\.exe)"\s*$' -or $serviceInfo.PathName -match '^(.+\.exe)\s*$') {
            $daemon = $Matches[1]
        } else { throw 'OpenSSH service uses a custom command line' }
    }
} else {
    $account = $env:NEARDESK_SSH_ACCOUNT.ToLowerInvariant()
    if (!$account -or $account.Length -gt 256 -or $account.Trim() -ne $account -or $account.StartsWith('-') -or
        $account -match '[\x00-\x1f\x7f,*?!"\\%$]') { throw 'Invalid local account' }
    $local = Get-LocalUser -Name $account -ErrorAction Stop
    if (!$local.Enabled -or $local.Name -ine $account) { throw 'SSH account is unavailable' }
    $bin = Join-Path ([Environment]::SystemDirectory) 'OpenSSH'
    if (!(Test-Path -LiteralPath (Join-Path $bin 'ssh.exe')) -or !(Test-Path -LiteralPath (Join-Path $bin 'ssh-keygen.exe'))) {
        $cap = Add-WindowsCapability -Online -Name 'OpenSSH.Client~~~~0.0.1.0'
        if ($cap.RestartNeeded) { throw 'OpenSSH client installation is pending a Windows restart' }
    }
    $daemon = Join-Path $bin 'sshd.exe'
    $keygen = Join-Path $bin 'ssh-keygen.exe'
    $service = Get-Service sshd -ErrorAction SilentlyContinue
    $existingService = $null -ne $service
    if ($service -and $service.StartType -eq 'Disabled') { throw 'OpenSSH is disabled by the host' }
    if ($service) {
        $serviceInfo = Get-CimInstance Win32_Service -Filter "Name='sshd'"
        if ($serviceInfo.PathName -match '^"([^"]+\.exe)"\s*$' -or $serviceInfo.PathName -match '^(.+\.exe)\s*$') {
            $daemon = $Matches[1]
            $bin = Split-Path -Parent $daemon
            $keygen = Join-Path $bin 'ssh-keygen.exe'
        } else { throw 'OpenSSH service uses a custom command line' }
    }
    if (!(Test-Path -LiteralPath $daemon)) {
        $cap = Add-WindowsCapability -Online -Name 'OpenSSH.Server~~~~0.0.1.0'
        if ($cap.RestartNeeded) { throw 'OpenSSH installation is pending a Windows restart' }
    }
}

if (!(Test-Path -LiteralPath $base)) { [void][IO.Directory]::CreateDirectory($base) }
Assert-MachinePath $base
if (!(Test-Path -LiteralPath $dir)) {
    $acl = New-Object Security.AccessControl.DirectorySecurity
    $acl.SetAccessRuleProtection($true,$false)
    foreach ($sid in 'S-1-5-18','S-1-5-32-544') {
        $id = New-Object Security.Principal.SecurityIdentifier($sid)
        $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule($id,'FullControl','ContainerInherit,ObjectInherit','None','Allow')))
    }
    $users = New-Object Security.Principal.SecurityIdentifier('S-1-5-32-545')
    $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule($users,'ReadAndExecute','ContainerInherit,ObjectInherit','None','Allow')))
    $acl.SetOwner((New-Object Security.Principal.SecurityIdentifier('S-1-5-32-544')))
    [void][IO.Directory]::CreateDirectory($dir,$acl)
}
Assert-MachinePath $dir
$lock = [IO.File]::Open((Join-Path $dir 'install.lock'),'OpenOrCreate','ReadWrite','None')
try {
    if (Test-Path -LiteralPath $marker) {
        if (([IO.File]::ReadAllText($marker)).Trim() -ine $account) { throw 'SSH is already bound to another local account' }
    }
    $state = if (Test-Path -LiteralPath $receipt) { [IO.File]::ReadAllText($receipt) | ConvertFrom-Json }
    if ($state -and $state.account -ine $account) { throw 'SSH ownership record names another local account' }
    if ($remove) {
        if (Test-Path -LiteralPath $config) {
            Assert-MachinePath $config
            $raw = [IO.File]::ReadAllText($config)
            $clean = Remove-PairedSshBlock $raw $account
            $candidate = Join-Path $dir ([Guid]::NewGuid().ToString() + '.conf')
            $backup = $candidate + '.bak'
            try {
                # Keep a newly provisioned listener loopback-only. Removing its
                # configuration could cause Windows to recreate a public default.
                if ($raw -cne $clean) {
                    [IO.File]::WriteAllText($candidate,$clean,$utf8)
                    if ($service) { Invoke-OpenSsh -program $daemon -arguments @('-t','-f',$candidate) }
                    [IO.File]::WriteAllText($reload,'',$utf8)
                    [IO.File]::Replace($candidate,$config,$backup)
                }
                if ($service -and $service.Status -eq 'Running' -and
                    [IO.File]::Exists($reload)) {
                    if ($state -and !$state.wasRunning -and $state.createdListener -and $state.listenerConfig -ceq $clean) {
                        Stop-Service sshd -ErrorAction Stop
                    } else { Restart-Service sshd -ErrorAction Stop }
                }
                if ($state -and $state.createdListener -and $state.listenerConfig -ceq $clean -and
                    $service -and $state.startType -eq 'Manual' -and $service.StartType -eq 'Automatic') {
                    Set-Service sshd -StartupType Manual
                }
            } finally {
                if ([IO.File]::Exists($candidate)) { [IO.File]::Delete($candidate) }
                if ([IO.File]::Exists($backup)) { [IO.File]::Delete($backup) }
            }
        }
        foreach ($file in @($ca, "$ca.pub", (Join-Path $dir 'port'), $reload, $marker, $receipt)) {
            if ([IO.File]::Exists($file)) { Assert-MachinePath $file; [IO.File]::Delete($file) }
        }
        return
    }
    $hasConfig = Test-Path -LiteralPath $config
    if ($hasConfig) { Assert-MachinePath $config }
    # Scope certificate-only access to the paired account on loopback. The
    # existing listener and authentication policy for other callers stay intact.
    if ($fresh -and $state -and $state.createdListener -and $state.listenerConfig) {
        $raw = $state.listenerConfig
    } elseif ($fresh) {
        $listener = New-Object Net.Sockets.TcpListener([Net.IPAddress]::Loopback,0)
        try {
            $listener.Start()
            $availablePort = $listener.LocalEndpoint.Port
        } finally { $listener.Stop() }
        $raw = "Port $availablePort`r`nListenAddress 127.0.0.1`r`nPasswordAuthentication no`r`nKbdInteractiveAuthentication no`r`nSubsystem sftp internal-sftp`r`n"
    } else {
        $raw = [IO.File]::ReadAllText($config)
    }
    # Certificate-only access is the NearDesk default. An existing listener keeps its
    # port and address, but password logins are switched off at the top of the file so
    # the first matching keyword decides; the operation is rolled back on any failure.
    $prepended = $false
    if (!$fresh) {
        $policy = @(Invoke-OpenSsh -program $daemon -arguments (@('-T','-C',"user=$account,host=localhost,addr=127.0.0.1",'-f',$config)))
        if ($policy -notcontains 'passwordauthentication no' -or $policy -notcontains 'kbdinteractiveauthentication no') {
            $raw = "PasswordAuthentication no`r`nKbdInteractiveAuthentication no`r`n" + $raw
            $prepended = $true
        }
    }
    if (!(Test-Path -LiteralPath $receipt)) {
        if (!(Test-Path -LiteralPath $marker) -and ((Test-Path -LiteralPath $ca) -or (Test-Path -LiteralPath "$ca.pub"))) {
            throw 'Existing SSH authority has no NearDesk ownership record'
        }
        $state = @{account=$account; createdListener=$fresh; serviceExisted=$existingService;
            wasRunning=($existingService -and $service.Status -eq 'Running'); startType=$(if ($existingService) { [string]$service.StartType } else { 'Manual' });
            listenerConfig=$(if ($fresh) { $raw } else { '' })}
        $tempReceipt = Join-Path $dir ([Guid]::NewGuid().ToString() + '.json')
        try {
            [IO.File]::WriteAllText($tempReceipt,($state | ConvertTo-Json -Compress),$utf8)
            [IO.File]::Move($tempReceipt,$receipt)
        } finally { if ([IO.File]::Exists($tempReceipt)) { [IO.File]::Delete($tempReceipt) } }
    }
    if (!(Test-Path -LiteralPath $ca)) {
        # Windows PowerShell 5.1 needs literal quotes for an empty native argv element.
        Invoke-OpenSsh -program $keygen -arguments @('-q','-t','ed25519','-N','""','-C','NearDesk','-f',$ca)
    }
    $keyAcl = New-Object Security.AccessControl.FileSecurity
    $keyAcl.SetAccessRuleProtection($true,$false)
    foreach ($sid in 'S-1-5-18','S-1-5-32-544') {
        $id = New-Object Security.Principal.SecurityIdentifier($sid)
        $keyAcl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule($id,'FullControl','Allow')))
    }
    $keyAcl.SetOwner((New-Object Security.Principal.SecurityIdentifier('S-1-5-32-544')))
    Set-Acl -LiteralPath $ca -AclObject $keyAcl
    Assert-MachinePath $ca
    $hostKey = Join-Path $base 'ssh_host_ed25519_key.pub'
    if (!(Test-Path -LiteralPath $hostKey)) { Invoke-OpenSsh -program $keygen -arguments @('-A') }
    $candidate = Join-Path $dir ([Guid]::NewGuid().ToString() + '.conf')
    $backup = Join-Path $dir ([Guid]::NewGuid().ToString() + '.bak')
    $updated = Add-PairedSshBlock $raw $account
    $changed = $prepended -or ($updated -cne $raw)
    [IO.File]::WriteAllText($candidate,$updated,$utf8)
    try {
        Invoke-OpenSsh -program $daemon -arguments @('-t','-f',$candidate)
        $selection = @('-T','-C',"user=$account,host=localhost,addr=127.0.0.1")
        $effective = @(Invoke-OpenSsh -program $daemon -arguments ($selection + @('-f',$candidate)))
        if (!($effective -match '^trustedusercakeys .*[/\\]NearDeskTrust[/\\]authority\.pub$')) { throw 'Existing OpenSSH policy selects a different CA' }
        if (!($effective -contains 'pubkeyauthentication yes') -or !($effective -contains 'authorizedprincipalsfile none')) { throw 'Existing OpenSSH principal policy requires host configuration' }
        if ($effective -notcontains 'passwordauthentication no' -or $effective -notcontains 'kbdinteractiveauthentication no') {
            throw 'Existing OpenSSH policy conflicts with certificate-only paired access'
        }
        if ($hasConfig -and $raw -ceq (Remove-PairedSshBlock $raw $account)) {
            $prior = @(Invoke-OpenSsh -program $daemon -arguments ($selection + @('-f',$config)))
            if (!($prior -contains 'trustedusercakeys none')) { throw 'Existing OpenSSH CA is already configured' }
        }
        $port = ($effective | Where-Object { $_ -match '^port [0-9]+$' } | Select-Object -First 1) -replace '^port ',''
        if (!$port) { throw 'Unable to find the effective OpenSSH port' }
        if ($changed) {
            if (!$hasConfig) { [IO.File]::Move($candidate,$config) } else { [IO.File]::Replace($candidate,$config,$backup) }
        }
        try {
            $sshd = Get-Service sshd
            if ($sshd.Status -eq 'Running') { if ($changed) { Restart-Service sshd -ErrorAction Stop } }
            else { Start-Service sshd -ErrorAction Stop }
            if ($fresh -or !$existingService) { Set-Service sshd -StartupType Automatic }
        } catch {
            if ($changed -and $hasConfig) { [IO.File]::Replace($backup,$config,$null) }
            if ($changed -and !$hasConfig) { [IO.File]::Move($config,$candidate) }
            if ($changed -and $existingService -and $sshd.Status -eq 'Running') { Start-Service sshd -ErrorAction SilentlyContinue }
            throw
        }
        [IO.File]::WriteAllText((Join-Path $dir 'port'),$port,$utf8)
        [IO.File]::WriteAllText($marker,$account,$utf8)
    } finally {
        if ([IO.File]::Exists($candidate)) { [IO.File]::Delete($candidate) }
        if ([IO.File]::Exists($backup)) { [IO.File]::Delete($backup) }
    }
} finally {
    $lock.Dispose()
    if ($remove -and ![IO.File]::Exists($marker) -and ![IO.File]::Exists($receipt)) {
        [IO.File]::Delete((Join-Path $dir 'install.lock'))
        if (([IO.Directory]::GetFileSystemEntries($dir)).Length -eq 0) { [IO.Directory]::Delete($dir) }
    }
}
