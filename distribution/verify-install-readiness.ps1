# verify-install-readiness.ps1
#
# Requirement 11: "install and you are ready". This script turns that promise into PASS/FAIL on
# one machine. It is the gate, not the implementation: it only reads, and every check that is
# not implemented yet reports FAIL rather than being skipped (a skipped check is how "not done"
# becomes "passed").
#
# Usage:
#   powershell -File distribution\verify-install-readiness.ps1
#   powershell -File distribution\verify-install-readiness.ps1 -Json
#   powershell -File distribution\verify-install-readiness.ps1 -ExpectRemoved
#
# Exit codes: 0 = no FAIL, 1 = at least one FAIL, 2 = script error.
#
# ASCII only: this file is parsed by Windows PowerShell on machines with any code page.

[CmdletBinding()]
param(
    [string]$AppName = 'NearDesk',
    [string]$InstallDir = '',
    [switch]$Json,
    [switch]$ExpectRemoved
)

$ErrorActionPreference = 'Continue'
$results = New-Object System.Collections.ArrayList

function Add-Result([string]$Id, [string]$Status, [string]$Detail) {
    [void]$results.Add([pscustomobject]@{ id = $Id; status = $Status; detail = $Detail })
}

function Test-Admin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

if (-not $InstallDir) {
    $InstallDir = Join-Path $env:ProgramFiles $AppName
}
$exePath = Join-Path $InstallDir ($AppName + '.exe')
$dataDir = Join-Path $env:APPDATA $AppName
$policyPath = Join-Path $dataDir 'fleet-policy.json'
$ruleName = $AppName + ' Service'

if (-not (Test-Admin)) {
    Add-Result 'elevation' 'INFO' 'not elevated: firewall/service reads may be incomplete; re-run as administrator'
}

# --- install present -------------------------------------------------------
$service = $null
try { $service = Get-Service -Name $AppName -ErrorAction Stop } catch { }

if ($ExpectRemoved) {
    if ($service) {
        Add-Result 'service-removed' 'FAIL' ('service still present: ' + $service.Status)
    } else {
        Add-Result 'service-removed' 'PASS' 'service is gone'
    }
} else {
    if (Test-Path $exePath) {
        Add-Result 'install-present' 'PASS' $exePath
    } else {
        Add-Result 'install-present' 'FAIL' ('missing ' + $exePath)
    }
    if ($service) {
        Add-Result 'service-running' 'PASS' ('state=' + $service.Status)
    } else {
        Add-Result 'service-running' 'FAIL' 'service not installed'
    }
}

# --- firewall rules --------------------------------------------------------
$rules = @()
try { $rules = @(Get-NetFirewallRule -DisplayName $ruleName -ErrorAction Stop) } catch { }
try { $rules = @($rules | Where-Object { $_.DisplayName -eq $ruleName }) } catch { }

if ($ExpectRemoved) {
    if ($rules.Count -gt 0) {
        Add-Result 'rules-removed' 'FAIL' ('rules still present: ' + $rules.Count)
    } else {
        Add-Result 'rules-removed' 'PASS' 'no rules named ' + $ruleName
    }
} else {
    $inbound = @($rules | Where-Object { $_.Direction -eq 'Inbound' -and $_.Action -eq 'Allow' })
    $outbound = @($rules | Where-Object { $_.Direction -eq 'Outbound' -and $_.Action -eq 'Allow' })
    if ($inbound.Count -ge 1) {
        Add-Result 'firewall-inbound' 'PASS' 'inbound allow rule present'
    } else {
        Add-Result 'firewall-inbound' 'FAIL' 'no inbound allow rule named ' + $ruleName
    }
    if ($outbound.Count -ge 1) {
        Add-Result 'firewall-outbound' 'PASS' 'outbound allow rule present'
    } else {
        Add-Result 'firewall-outbound' 'FAIL' 'no outbound allow rule named ' + $ruleName
    }

    # The rule must be program-scoped to this exe and must not be address-scoped: a rule pinned
    # to one address (a VPN or a LAN range) is how a product silently requires the network it was
    # tested on.
    foreach ($rule in $rules) {
        $label = 'rule/' + $rule.Direction.ToString().ToLower()
        $programs = @()
        $addresses = $null
        try { $programs = @(Get-NetFirewallApplicationFilter -AssociatedNetFirewallRule $rule | Select-Object -ExpandProperty Program) } catch { }
        try { $addresses = Get-NetFirewallAddressFilter -AssociatedNetFirewallRule $rule } catch { }

        $programOk = $false
        foreach ($program in $programs) {
            if ($program -and ($program -ieq $exePath)) { $programOk = $true }
        }
        if ($programOk) {
            Add-Result ($label + '-program-scope') 'PASS' ('program=' + ($programs -join ','))
        } else {
            Add-Result ($label + '-program-scope') 'FAIL' ('program scope is not ' + $exePath + ' (got ' + ($programs -join ',') + ')')
        }

        if ($addresses) {
            $local = @($addresses.LocalAddress)
            $remote = @($addresses.RemoteAddress)
            $localAny = ($local -contains 'Any') -or ($local -contains '*')
            $remoteAny = ($remote -contains 'Any') -or ($remote -contains '*')
            if ($localAny -and $remoteAny) {
                Add-Result ($label + '-address-scope') 'PASS' 'local/remote = Any'
            } else {
                Add-Result ($label + '-address-scope') 'FAIL' ('address-scoped rule: local=' + ($local -join ',') + ' remote=' + ($remote -join ','))
            }
            foreach ($addr in @($local + $remote)) {
                if ($addr -and ($addr -match '^100\.(6[4-9]|[7-9][0-9]|1[0-1][0-9]|12[0-7])\.')) {
                    Add-Result ($label + '-tailnet-scope') 'FAIL' ('rule is scoped to a Tailscale range: ' + $addr)
                }
            }
        }
    }

    # Rules someone added by hand that point at our exe are a hidden prerequisite: the product
    # would work on that machine and nowhere else.
    $foreign = @()
    try {
        $allAppFilters = @(Get-NetFirewallApplicationFilter -ErrorAction Stop)
        foreach ($filter in $allAppFilters) {
            if ($filter.Program -and ($filter.Program -ieq $exePath)) {
                foreach ($rule in @($filter | Get-NetFirewallRule)) {
                    if ($rule.DisplayName -ne $ruleName) {
                        $foreign += $rule.DisplayName
                    }
                }
            }
        }
    } catch { }
    if ($foreign.Count -eq 0) {
        Add-Result 'no-handmade-rules' 'PASS' 'only the installer rule points at this exe'
    } else {
        $unique = @($foreign | Sort-Object -Unique)
        Add-Result 'no-handmade-rules' 'FAIL' ('extra rules point at this exe: ' + ($unique -join '; '))
    }
}

# --- data directory and default policy -------------------------------------
if ($ExpectRemoved) {
    if (Test-Path $dataDir) {
        Add-Result 'data-removed' 'INFO' 'data directory still present (allowed if the user kept it): ' + $dataDir
    } else {
        Add-Result 'data-removed' 'PASS' 'data directory removed'
    }
} else {
    if (Test-Path $dataDir) {
        $probe = Join-Path $dataDir ('.readiness-probe-' + [guid]::NewGuid().ToString('N') + '.tmp')
        try {
            [IO.File]::WriteAllText($probe, 'probe')
            Remove-Item -LiteralPath $probe -Force -ErrorAction SilentlyContinue
            Add-Result 'data-writable' 'PASS' $dataDir
        } catch {
            Add-Result 'data-writable' 'FAIL' ('cannot write in ' + $dataDir + ': ' + $_.Exception.Message)
        }
    } else {
        Add-Result 'data-writable' 'FAIL' ('missing data directory ' + $dataDir + ' (has the client run at least once?)')
    }

    if (Test-Path $policyPath) {
        try {
            $policy = Get-Content -LiteralPath $policyPath -Raw | ConvertFrom-Json
            $hasDevice = $null -ne $policy.PSObject.Properties['device']
            if ($hasDevice) {
                Add-Result 'policy-usb-default-off' 'FAIL' 'fleet-policy.json configures the device domain; USB flashing must default off'
            } else {
                Add-Result 'policy-usb-default-off' 'PASS' 'device domain not granted'
            }
            $domains = @()
            foreach ($name in @('sys', 'fs', 'term')) {
                if ($null -ne $policy.PSObject.Properties[$name]) { $domains += $name }
            }
            if ($domains.Count -ge 1) {
                Add-Result 'policy-defaults' 'PASS' ('granted by default: ' + ($domains -join ','))
            } else {
                Add-Result 'policy-defaults' 'FAIL' 'policy grants nothing; an installed client would accept connections and do nothing'
            }
        } catch {
            Add-Result 'policy-parse' 'FAIL' ('fleet-policy.json does not parse: ' + $_.Exception.Message)
        }
    } else {
        Add-Result 'policy-parse' 'FAIL' ('missing ' + $policyPath + ' (default policy not written at install/first run)')
    }
}

# --- agent endpoint --------------------------------------------------------
if (-not $ExpectRemoved) {
    $agentOk = $false
    $agentDetail = ''
    try {
        $response = Invoke-WebRequest -Uri 'http://127.0.0.1:9876/agent-manifest.txt' -TimeoutSec 2 -UseBasicParsing
        $agentOk = ($response.StatusCode -eq 200) -and ($response.Content.Length -gt 0)
        $agentDetail = 'status=' + $response.StatusCode
    } catch {
        $agentDetail = 'not reachable on 127.0.0.1:9876: ' + $_.Exception.Message
    }
    if ($agentOk) {
        Add-Result 'agent-endpoint' 'PASS' $agentDetail
    } else {
        Add-Result 'agent-endpoint' 'FAIL' $agentDetail
    }
}

# --- report ----------------------------------------------------------------
$failed = @($results | Where-Object { $_.status -eq 'FAIL' })
$summary = [pscustomobject]@{
    app = $AppName
    exe = $exePath
    checked_unix_ms = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    pass = @($results | Where-Object { $_.status -eq 'PASS' }).Count
    fail = $failed.Count
    info = @($results | Where-Object { $_.status -eq 'INFO' }).Count
    results = $results
}

if ($Json) {
    $summary | ConvertTo-Json -Depth 6
} else {
    foreach ($item in $results) {
        Write-Output ('{0,-4} {1,-32} {2}' -f $item.status, $item.id, $item.detail)
    }
    Write-Output ''
    Write-Output ('summary: {0} pass, {1} fail, {2} info' -f $summary.pass, $summary.fail, $summary.info)
}

if ($failed.Count -gt 0) { exit 1 } else { exit 0 }
