# Remote install command embedded into the client. Data comes from the paired SSH stream.
param($hash, $runtime, $workerLength)
$target = $env:COMPUTERNAME
if ($hash -cnotmatch '^[0-9a-f]{64}$' -or $runtime -cnotmatch '^[0-9a-f]{64}$') { throw 'Invalid digest' }
$dir = 'D:\NearDesk-Tools'
$user = [Security.Principal.WindowsIdentity]::GetCurrent().User
if (![IO.Directory]::Exists($dir)) {
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetOwner($user)
    $acl.SetAccessRuleProtection($true, $false)
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($user,'FullControl','ContainerInherit,ObjectInherit','None','Allow'))
    $null = [IO.Directory]::CreateDirectory($dir, $acl)
}
$folder = Get-Item -LiteralPath $dir -Force
$access = $folder.GetAccessControl()
if (($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
    $access.GetOwner([Security.Principal.SecurityIdentifier]) -ne $user -or
    !$access.AreAccessRulesProtected -or
    @($access.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier]) |
        Where-Object { $_.IdentityReference -ne $user }).Count) { throw 'Unexpected tool directory access' }
$file = Join-Path $dir "Desktop-$hash.exe"
$data = $inputData.ReadBytes($workerLength)
$sky = $inputData.ReadBytes($buffer.Length - $buffer.Position)
$sha = [Security.Cryptography.SHA256]::Create()
if ([BitConverter]::ToString($sha.ComputeHash($data)).Replace('-','') -ne $hash -or
    [BitConverter]::ToString($sha.ComputeHash($sky)).Replace('-','') -ne $runtime) {
    throw 'Transfer digest mismatch'
}
# Publish the verified runtime as one directory. Never overwrite a running installation.
$env:TEMP = $env:TMP = $env:TMPDIR = $dir
Add-Type -AssemblyName System.IO.Compression
$dest = Join-Path $dir "Opensky-$runtime"
$base = $dest
if (![IO.Directory]::Exists($dest)) {
    $base = Join-Path $dir ([guid]::NewGuid().ToString('N'))
    $null = New-Item -ItemType Directory -Path $base
}
if ((Get-Item -LiteralPath $base -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Unexpected directory' }
$archive = [IO.Compression.ZipArchive]::new([IO.MemoryStream]::new($sky, $false))
try {
    foreach ($entry in $archive.Entries) {
        if ($entry.FullName -cnotmatch '^[a-zA-Z0-9_@./-]+$' -or $entry.FullName -match '(^|/)\.{0,2}(/|$)') {
            throw 'Invalid runtime path'
        }
        $path = Join-Path $base $entry.FullName
        $parent = [IO.Path]::GetDirectoryName($path)
        if ($base -ne $dest) { $null = [IO.Directory]::CreateDirectory($parent) }
        while ($parent -ne $base) {
            if ([IO.File]::GetAttributes($parent) -band [IO.FileAttributes]::ReparsePoint) { throw 'Unexpected link' }
            $parent = [IO.Path]::GetDirectoryName($parent)
        }
        if ($base -ne $dest) {
            $source = $entry.Open()
            $output = [IO.File]::Open($path, 'CreateNew', 'Write', 'None')
            try { $source.CopyTo($output) } finally { $output.Dispose(); $source.Dispose() }
        }
        $source = $entry.Open()
        try { $expected = [BitConverter]::ToString($sha.ComputeHash($source)).Replace('-','') }
        finally { $source.Dispose() }
        if (([IO.File]::GetAttributes($path) -band [IO.FileAttributes]::ReparsePoint) -or
            (Get-FileHash -LiteralPath $path).Hash -ne $expected) { throw 'Installed OpenSky file mismatch' }
    }
} finally { $archive.Dispose(); $sha.Dispose() }
if ($base -ne $dest) { [IO.Directory]::Move($base, $dest) }
if (![IO.File]::Exists($file)) {
    $stream = [IO.File]::Open($file, 'CreateNew', 'Write', 'None')
    try { $stream.Write($data, 0, $data.Length) } finally { $stream.Dispose() }
}
if (((Get-Item -LiteralPath $file -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -or
    (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash -ne $hash) { throw 'Installed file mismatch' }
[Console]::WriteLine("verified $target $hash $runtime")
