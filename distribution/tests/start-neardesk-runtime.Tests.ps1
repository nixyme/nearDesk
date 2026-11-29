param([string]$Launcher = (Join-Path $PSScriptRoot '..\Start-NearDesk.ps1'))
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$tokens = $null
$errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($Launcher, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors | Out-String) }
foreach ($name in @('Assert-PlainPath', 'Assert-Inventory', 'Get-Sha256Text', 'Get-PackageInventory', 'Get-InstalledExecutable', 'Open-Setup')) {
    $definition = $ast.Find({ param($node) $node -is [Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name }, $false)
    if (!$definition) { throw "Missing launcher function: $name" }
    . ([ScriptBlock]::Create($definition.Extent.Text))
}
$script:FixtureService = $null
$script:Passed = 0
function Get-CimInstance { param($ClassName, $Filter, $ErrorAction) return $script:FixtureService }
function Assert-Throws([scriptblock]$Action, [string]$Pattern) {
    $failure = $null
    try { & $Action | Out-Null } catch { $failure = $_.Exception.Message }
    if (!$failure -or $failure -notmatch $Pattern) { throw "Expected rejection $Pattern; got $failure" }
    $script:Passed++
}
function Assert-Equal($Expected, $Actual, [string]$What) {
    if ($Expected -ne $Actual) { throw "$What`: expected $Expected; got $Actual" }
    $script:Passed++
}
function Write-BuildInfo([string]$Path, $Files, [bool]$Development = $true) {
    [IO.File]::WriteAllText(
        (Join-Path $Path 'build-info.json'),
        ([ordered]@{schema_version=1; development_build=$Development; files=$Files} | ConvertTo-Json -Depth 4))
}
function New-FixturePackage([string]$Path, [hashtable]$Files, [string]$Envelope = 'signed envelope') {
    [IO.Directory]::CreateDirectory($Path) | Out-Null
    $inventory = [ordered]@{}
    foreach ($name in $Files.Keys) {
        $file = Join-Path $Path $name
        [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($file)) | Out-Null
        [IO.File]::WriteAllText($file, $Files[$name])
        $inventory[$name] = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash
    }
    Write-BuildInfo $Path $inventory
    [IO.File]::WriteAllText((Join-Path $Path 'update-manifest.json'), $Envelope)
    return $inventory
}
$root = Join-Path ([IO.Path]::GetTempPath()) ('neardesk-launcher-routing-' + [guid]::NewGuid().ToString('N'))
$package = Join-Path $root 'package'
[IO.Directory]::CreateDirectory($root) | Out-Null
try {
    $hashes = New-FixturePackage $package @{
        'NearDesk.exe' = 'fixture exe'
        'neardesk.dll' = 'fixture runtime'
        'flutter_windows.dll' = 'fixture flutter'
        'data\app.so' = 'fixture ui'
    }
    $inventory = Get-PackageInventory $package
    Assert-Inventory $package $inventory.Files
    $script:Passed++
    $envelope = @($inventory.Files | Where-Object { $_.Relative -eq 'update-manifest.json' })
    Assert-Equal 1 $envelope.Count 'signed envelope entries in the staged inventory'
    Assert-Equal (Get-FileHash -LiteralPath (Join-Path $package 'update-manifest.json') -Algorithm SHA256).Hash $envelope[0].Hash 'signed envelope inventory hash'
    $identity = $inventory.Identity
    [IO.File]::WriteAllText((Join-Path $package 'update-manifest.json'), 'resigned envelope')
    if ((Get-PackageInventory $package).Identity -eq $identity) {
        throw 'The runtime identity ignored a refreshed signed envelope'
    }
    $script:Passed++
    [IO.File]::WriteAllText((Join-Path $package 'update-manifest.json'), 'signed envelope')

    [IO.File]::Delete((Join-Path $package 'update-manifest.json'))
    Assert-Throws { Get-PackageInventory $package } 'no signed installation manifest'
    [IO.File]::WriteAllText((Join-Path $package 'update-manifest.json'), 'signed envelope')

    Write-BuildInfo $package $hashes $false
    Assert-Throws { Get-PackageInventory $package } 'requires a NearDesk development package'
    Write-BuildInfo $package $hashes

    Write-BuildInfo $package ([ordered]@{
        'NearDesk.exe' = $hashes['NearDesk.exe']
        'neardesk.dll' = $hashes['neardesk.dll']
        'flutter_windows.dll' = $hashes['flutter_windows.dll']
        '..\app.so' = $hashes['data\app.so']
    })
    Assert-Throws { Get-PackageInventory $package } 'Invalid package inventory entry'
    Write-BuildInfo $package ([ordered]@{
        'NearDesk.exe' = $hashes['NearDesk.exe']
        'flutter_windows.dll' = $hashes['flutter_windows.dll']
    })
    Assert-Throws { Get-PackageInventory $package } 'does not contain a complete NearDesk runtime'
    Write-BuildInfo $package $hashes

    [IO.File]::Delete((Join-Path $package 'data\app.so'))
    Assert-Throws { Assert-Inventory $package $inventory.Files } 'Package file is missing: data\\app\.so'
    [IO.File]::WriteAllText((Join-Path $package 'data\app.so'), 'different ui build')
    Assert-Throws { Assert-Inventory $package $inventory.Files } 'Package file hash mismatch: data\\app\.so'
    [IO.File]::WriteAllText((Join-Path $package 'data\app.so'), 'fixture ui')
    Assert-Inventory $package $inventory.Files
    $script:Passed++

    $script:FixtureService = $null
    Assert-Equal $null (Get-InstalledExecutable) 'no installed service'
    $installed = Join-Path $root 'installed copy'
    [IO.Directory]::CreateDirectory($installed) | Out-Null
    $installedExe = Join-Path $installed 'NearDesk.exe'
    [IO.File]::WriteAllText($installedExe, 'fixture exe')
    $script:FixtureService = [pscustomobject]@{PathName=('"' + $installedExe + '" --service')}
    Assert-Equal ([IO.Path]::GetFullPath($installedExe)) (Get-InstalledExecutable) 'quoted service command line'
    $script:FixtureService = [pscustomobject]@{PathName=($installedExe + ' --service')}
    Assert-Equal ([IO.Path]::GetFullPath($installedExe)) (Get-InstalledExecutable) 'unquoted service command line'
    $script:FixtureService = [pscustomobject]@{PathName=('"' + (Join-Path $installed 'rustdesk.exe') + '" --service')}
    Assert-Throws { Get-InstalledExecutable } 'unexpected executable'
    $script:FixtureService = [pscustomobject]@{PathName=('"' + $installedExe + '" --service --extra')}
    Assert-Throws { Get-InstalledExecutable } 'unexpected command line'

    $script:Launch = $null
    function Start-Process {
        param($FilePath, $ArgumentList, $WorkingDirectory, [switch]$PassThru)
        $script:Launch = @($FilePath, $ArgumentList, $WorkingDirectory)
        $process = [pscustomobject]@{Id=42}
        $process | Add-Member -MemberType ScriptMethod -Name Dispose -Value {}
        return $process
    }
    Assert-Equal 42 (Open-Setup $package) 'setup pid'
    Assert-Equal (Join-Path $package 'NearDesk.exe') $script:Launch[0] 'candidate executable'
    Assert-Equal '--install' $script:Launch[1] 'setup argument'
    Assert-Equal $package $script:Launch[2] 'setup working directory'
    Assert-Equal 'fixture exe' ([IO.File]::ReadAllText($installedExe)) 'installed executable preserved'

    [pscustomobject]@{passed=$script:Passed;failed=0;scope='signed inventory and setup-only launch with mocked service and process'} | ConvertTo-Json -Compress
} finally {
    [IO.Directory]::Delete($root, $true)
}
