# Runs only temporary local test fixtures: no drone, user profile, or external service.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
foreach ($name in @('FleetChecks.exe', 'FieldWorkflowChecks.exe', 'DevelopmentWorkflowChecks.exe', 'NativeLinkChecks.exe', 'AgentChecks.exe', 'UpdateChecks.exe')) {
    $program = Join-Path (Join-Path $root 'checks') $name
    if (-not (Test-Path -LiteralPath $program -PathType Leaf)) { throw "Missing check program: $program" }
    & $program --test-threads=1
    if ($LASTEXITCODE -ne 0) { throw "$name failed with exit code $LASTEXITCODE" }
}
Write-Output 'Windows local checks passed. Outdoor connectivity and board collection still require the actual devices.'
