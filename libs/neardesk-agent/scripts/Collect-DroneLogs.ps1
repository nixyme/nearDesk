# Collect a closed board log directory through the laptop's existing SSH configuration.
# Run by an explicitly granted command; this script does not change services or flight state.
[CmdletBinding()]
param(
    [ValidatePattern('^[A-Za-z0-9_.-]+$')][string]$SshHost = 'aidrone',
    [ValidatePattern('^/[A-Za-z0-9_./-]+$')][string]$LogDirectory = '/mnt/data/aifpv_user/logs',
    [Parameter(Mandatory = $true)][string]$OutputFile,
    [ValidateRange(1, 540)][int]$TimeoutSeconds = 120
)
$ErrorActionPreference = 'Stop'
$ssh = (Get-Command ssh.exe -ErrorAction Stop).Source
$output = [IO.Path]::GetFullPath($OutputFile)
$folder = [IO.Path]::GetDirectoryName($output)
if (-not [IO.Directory]::Exists($folder)) { throw "Output directory does not exist: $folder" }
$partial = Join-Path $folder ('.neardesk-collect-' + [Guid]::NewGuid().ToString('N') + '.partial')
$process = New-Object Diagnostics.Process
$process.StartInfo.FileName = $ssh
$process.StartInfo.UseShellExecute = $false
$process.StartInfo.CreateNoWindow = $true
$process.StartInfo.RedirectStandardOutput = $true
$process.StartInfo.RedirectStandardError = $true
# Both interpolated remote values are constrained above. Host keys and login must already
# be configured; an unattended collection never accepts a new host key or prompts for a password.
$process.StartInfo.Arguments = "-T -o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=15 $SshHost `"tar -czf - -C '$LogDirectory' .`""
$file = $null
try {
    $file = [IO.File]::Open($partial, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    if (-not $process.Start()) { throw 'ssh did not start' }
    $errorTask = $process.StandardError.ReadToEndAsync()
    # Binary CopyToAsync is required: PowerShell 5.1 redirection would decode/re-encode tar bytes.
    $copyTask = $process.StandardOutput.BaseStream.CopyToAsync($file)
    if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
        $process.Kill()
        $process.WaitForExit()
        throw 'Log collection timed out'
    }
    $copyTask.GetAwaiter().GetResult()
    $errorText = $errorTask.GetAwaiter().GetResult()
    if ($process.ExitCode -ne 0) { throw "ssh/tar failed ($($process.ExitCode)): $errorText" }
    $file.Flush($true)
    $file.Dispose()
    $file = $null
    if ((Get-Item -LiteralPath $partial).Length -eq 0) { throw 'Empty log archive' }
    # Preserve the prior archive; only this command's newly collected output gets the fixed name.
    if (Test-Path -LiteralPath $output) {
        $previous = $output + '.previous-' + [Guid]::NewGuid().ToString('N')
        [IO.File]::Move($output, $previous)
    }
    [IO.File]::Move($partial, $output)
    $hash = (Get-FileHash -LiteralPath $output -Algorithm SHA256).Hash.ToLowerInvariant()
    @{ path = $output; bytes = (Get-Item -LiteralPath $output).Length; sha256 = $hash } | ConvertTo-Json -Compress
} finally {
    if ($file) { $file.Dispose() }
    $process.Dispose()
    # Only the uniquely named partial created by this invocation can be removed.
    if ([IO.File]::Exists($partial)) { [IO.File]::Delete($partial) }
}
