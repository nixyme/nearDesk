[CmdletBinding()]
param(
    [string]$PackageDirectory = $PSScriptRoot,
    [switch]$PrepareOnly
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

# Development-package entry point. Every launch opens NearDesk setup. An existing
# installation is uninstalled first, because the managed update transaction
# refuses the same or an older development build. The uninstaller deliberately
# leaves %APPDATA%\NearDesk untouched, so the reinstall keeps user settings,
# identity and peers.

function Assert-PlainPath([string]$Path) {
    $part = [IO.Path]::GetFullPath($Path)
    while ($part) {
        if (Test-Path -LiteralPath $part) {
            $item = Get-Item -LiteralPath $part -Force
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Linked paths are not supported: $part"
            }
        }
        $parent = [IO.Directory]::GetParent($part)
        if ($null -eq $parent) { break }
        $part = $parent.FullName
    }
}

function Assert-Inventory([string]$Directory, $Files) {
    foreach ($entry in $Files) {
        $path = Join-Path $Directory $entry.Relative
        Assert-PlainPath $path
        if (!(Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "Package file is missing: $($entry.Relative)"
        }
        if ((Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $entry.Hash) {
            throw "Package file hash mismatch: $($entry.Relative)"
        }
    }
}

function Get-Sha256Text([byte[]]$Bytes) {
    $digest = [Security.Cryptography.SHA256]::Create()
    try {
        return ([BitConverter]::ToString($digest.ComputeHash($Bytes))).Replace('-', '').ToLowerInvariant()
    } finally {
        $digest.Dispose()
    }
}

function Get-PackageInventory([string]$Package) {
    $manifestPath = Join-Path $Package 'build-info.json'
    Assert-PlainPath $manifestPath
    $manifestBytes = [IO.File]::ReadAllBytes($manifestPath)
    $manifest = [Text.Encoding]::UTF8.GetString($manifestBytes) | ConvertFrom-Json
    if ($manifest.development_build -ne $true -or $manifest.schema_version -ne 1) {
        throw 'This launcher requires a NearDesk development package.'
    }
    # The signed envelope is what makes this package installable. Newer packagers
    # write it after build-info.json, so it is not always listed in the inventory;
    # require it and append it, because setup needs it beside the payload.
    $envelopePath = Join-Path $Package 'update-manifest.json'
    if (!(Test-Path -LiteralPath $envelopePath -PathType Leaf)) {
        throw 'This package has no signed installation manifest (update-manifest.json) and cannot install NearDesk.'
    }
    Assert-PlainPath $envelopePath
    $envelopeBytes = [IO.File]::ReadAllBytes($envelopePath)

    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    $files = @($manifest.files.PSObject.Properties | ForEach-Object {
        $relative = $_.Name.Replace('/', '\')
        $segments = $relative.Split('\')
        if ([IO.Path]::IsPathRooted($relative) -or $relative -match '[\x00-\x1f:*?"<>|]' -or
            @($segments | Where-Object { !$_ -or $_ -eq '.' -or $_ -eq '..' -or $_ -match '[. ]$' }).Count -gt 0 -or
            !$seen.Add($relative) -or [string]$_.Value -notmatch '\A[0-9a-fA-F]{64}\z') {
            throw "Invalid package inventory entry: $($_.Name)"
        }
        [pscustomobject]@{Relative=$relative;Hash=[string]$_.Value}
    })
    if (!$seen.Contains('NearDesk.exe') -or !$seen.Contains('neardesk.dll') -or !$seen.Contains('flutter_windows.dll')) {
        throw 'The package inventory does not contain a complete NearDesk runtime.'
    }
    if (!$seen.Contains('update-manifest.json')) {
        $files += [pscustomobject]@{Relative='update-manifest.json';Hash=(Get-Sha256Text $envelopeBytes)}
    }
    [pscustomobject]@{
        Files = $files
        BuildInfoBytes = $manifestBytes
        BuildInfoHash = Get-Sha256Text $manifestBytes
        # A staged runtime is an immutable unit of payload and signed envelope;
        # a refreshed envelope must never reuse a copy that carries the old one.
        Identity = Get-Sha256Text ([byte[]]($manifestBytes + $envelopeBytes))
    }
}

function Get-InstalledExecutable {
    # An installation is identified by the service every supported installer
    # registers. Its command line is also the authoritative executable path, so
    # this works for fresh, managed and MSI installations, including ones
    # installed outside the default directory.
    $service = Get-CimInstance Win32_Service -Filter "Name='NearDesk'" -ErrorAction Stop
    if ($null -eq $service) {
        return $null
    }
    $match = [regex]::Match($service.PathName, '^\s*(?:"([^"\r\n]+)"|(.+?\.exe))\s+--service\s*$')
    if (!$match.Success) { throw 'The installed NearDesk service has an unexpected command line.' }
    $serviceExe = if ($match.Groups[1].Success) { $match.Groups[1].Value } else { $match.Groups[2].Value }
    $serviceExe = [IO.Path]::GetFullPath($serviceExe)
    if ([IO.Path]::GetFileName($serviceExe) -ine 'NearDesk.exe') {
        throw 'The installed NearDesk service uses an unexpected executable.'
    }
    Assert-PlainPath $serviceExe
    return $serviceExe
}

function Remove-OldInstallation([string]$Executable) {
    # Uninstall through the installed build's own entry point: it stops and
    # deletes the service, removes the installation directory, URI and firewall
    # registrations, shortcuts and the update recovery task in one transaction.
    # No step of it touches %APPDATA%\NearDesk.
    if (!(Test-Path -LiteralPath $Executable -PathType Leaf)) {
        throw "The installed NearDesk executable is missing: $Executable"
    }
    $directory = [IO.Path]::GetDirectoryName($Executable)
    $uninstall = Start-Process -FilePath $Executable -ArgumentList '--uninstall' -PassThru
    $uninstall.WaitForExit()
    # A successful uninstall terminates every NearDesk.exe process, including
    # this uninstaller, so it never exits on its own. Exit code 0 therefore means
    # the elevation prompt was declined or the uninstaller refused before
    # removing anything: never install over a surviving installation.
    if ($uninstall.ExitCode -eq 0) {
        throw 'The installed NearDesk did not uninstall. Accept the Windows elevation prompt and run Start-NearDesk.cmd again.'
    }
    # The elevated script continues after killing the uninstaller, so wait for
    # the installation to actually disappear before opening setup.
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    while ($true) {
        $service = Get-CimInstance Win32_Service -Filter "Name='NearDesk'" -ErrorAction Stop
        if ($null -eq $service -and !(Test-Path -LiteralPath $directory) -and !(Test-Path -LiteralPath $Executable)) {
            return
        }
        if ([DateTime]::UtcNow -ge $deadline) {
            throw "The installed NearDesk at '$directory' could not be removed. Close NearDesk, accept the elevation prompt and run Start-NearDesk.cmd again."
        }
        Start-Sleep -Milliseconds 500
    }
}

function Assert-InstallBundle([string]$Runtime) {
    $helper = Join-Path $Runtime 'neardesk-update-host.exe'
    $manifest = Join-Path $Runtime 'update-manifest.json'
    # Hash inventory alone is not publisher authentication. Reuse the same
    # pinned-key verifier as installation; an invalid bundle never opens setup.
    $verification = & $helper --verify-bundle $Runtime $manifest NearDesk
    if ($LASTEXITCODE -ne 0) { throw 'The signed NearDesk installation bundle failed verification.' }
    $verified = ($verification -join "`n") | ConvertFrom-Json
    if (!$verified.version -or $verified.digest -notmatch '\A[0-9a-fA-F]{64}\z') {
        throw 'The NearDesk bundle verifier returned an invalid receipt.'
    }
    return $verified
}

try {
    # A script opened by Explorer runs in the ordinary user's interpreter. An exe
    # on a Low-IL build drive would instead lower the new process's integrity.
    $groups = & "$env:SystemRoot\System32\whoami.exe" /groups /fo csv /nh
    $integrity = [regex]::Match(($groups -join "`n"), 'S-1-16-(\d+)')
    if ($LASTEXITCODE -ne 0 -or !$integrity.Success -or [int]$integrity.Groups[1].Value -lt 8192) {
        throw 'Open Start-NearDesk.cmd from Windows Explorer in your normal Windows session.'
    }

    $package = [IO.Path]::GetFullPath($PackageDirectory)
    Assert-PlainPath $package
    $inventory = Get-PackageInventory $package
    Assert-Inventory $package $inventory.Files

    $local = [Environment]::GetFolderPath('LocalApplicationData')
    $base = Join-Path $local 'NearDesk\DevelopmentBuilds'
    Assert-PlainPath $base
    [IO.Directory]::CreateDirectory($base) | Out-Null
    $runtime = Join-Path $base $inventory.Identity
    Assert-PlainPath $runtime
    if (!(Test-Path -LiteralPath $runtime)) {
        $stage = Join-Path $base ('.prepare-' + [guid]::NewGuid().ToString('N'))
        [IO.Directory]::CreateDirectory($stage) | Out-Null
        foreach ($entry in $inventory.Files) {
            $source = Join-Path $package $entry.Relative
            $target = Join-Path $stage $entry.Relative
            Assert-PlainPath $source
            [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($target)) | Out-Null
            # New files inherit the destination's ordinary user permissions;
            # never copy security labels from the build/export directory.
            $inputFile = [IO.File]::OpenRead($source)
            try {
                $outputFile = [IO.File]::Open($target, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
                try { $inputFile.CopyTo($outputFile); $outputFile.Flush($true) }
                finally { $outputFile.Dispose() }
            } finally { $inputFile.Dispose() }
        }
        [IO.File]::WriteAllBytes((Join-Path $stage 'build-info.json'), $inventory.BuildInfoBytes)
        Assert-Inventory $stage $inventory.Files
        try { [IO.Directory]::Move($stage, $runtime) }
        catch {
            if (!(Test-Path -LiteralPath $runtime -PathType Container)) { throw }
            # Another launch may have published the same immutable build. Its
            # full inventory is checked below before any executable is started.
        }
    }
    Assert-PlainPath $runtime
    Assert-Inventory $runtime $inventory.Files
    if ((Get-FileHash -LiteralPath (Join-Path $runtime 'build-info.json') -Algorithm SHA256).Hash -ne $inventory.BuildInfoHash) {
        throw 'The prepared runtime belongs to a different package.'
    }

    $verified = Assert-InstallBundle $runtime

    $result = [ordered]@{
        runtime=$runtime
        runtime_identity_sha256=$inventory.Identity
        files_verified=$inventory.Files.Count
        install_version=$verified.version
        action='install'
        uninstalled=$false
        launched=$false
    }
    if (!$PrepareOnly) {
        $installed = Get-InstalledExecutable
        if ($null -ne $installed) {
            [Console]::WriteLine("Removing the installed NearDesk at '$([IO.Path]::GetDirectoryName($installed))'. User settings in %APPDATA%\NearDesk are kept.")
            Remove-OldInstallation $installed
            $result.uninstalled = $true
        }
        $executable = Join-Path $runtime 'NearDesk.exe'
        $start = New-Object Diagnostics.ProcessStartInfo
        $start.FileName = $executable
        $start.Arguments = '--install'
        $start.WorkingDirectory = $runtime
        $start.UseShellExecute = $false
        [Console]::WriteLine('Opening NearDesk setup. Accept installation to install this build.')
        $process = [Diagnostics.Process]::Start($start)
        $result.pid = $process.Id
        $result.launched = $true
        $process.Dispose()
    }
    [pscustomobject]$result | ConvertTo-Json -Compress
} catch {
    [Console]::Error.WriteLine('NearDesk setup failed: ' + $_.Exception.Message)
    exit 1
}
