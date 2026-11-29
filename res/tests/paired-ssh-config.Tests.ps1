$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\PairedSshConfig.ps1')
$base = "Port 22`r`nPasswordAuthentication yes`r`nMatch User other`r`n    AllowTcpForwarding no`r`n"
$withPaired = Add-PairedSshBlock $base 'office'
if (!$withPaired.StartsWith($base) -or !$withPaired.Contains('Match User "office" Address 127.0.0.1,::1')) { throw 'Lost host policy or loopback scope' }
if ((Add-PairedSshBlock $withPaired 'office') -cne $withPaired) { throw 'Repeated install changed the file' }
if ((Remove-PairedSshBlock $withPaired 'office') -cne $base) { throw 'Uninstall did not restore original settings' }
$later = "Match User later`r`n    PasswordAuthentication yes`r`n"
if ((Add-PairedSshBlock ($withPaired + $later) 'office') -cne ($withPaired + $later)) { throw 'Repair reordered administrator settings' }
if ((Remove-PairedSshBlock ($withPaired + $later) 'office') -cne ($base + $later)) { throw 'Lost later host changes' }
$old = $base + "# NearDesk paired SSH v1`r`nMatch User `"office`"`r`n    TrustedUserCAKeys __PROGRAMDATA__/ssh/NearDeskTrust/authority.pub`r`n"
if ((Add-PairedSshBlock $old 'office') -cne $withPaired) { throw 'Legacy block migration failed' }
foreach ($edited in @($withPaired.Replace('KbdInteractiveAuthentication no', 'KbdInteractiveAuthentication yes'),
    ($old + '    AllowTcpForwarding yes'), ($withPaired + $withPaired), ($old + (Get-PairedSshBlock 'office')))) {
    $rejected = $false
    try { Remove-PairedSshBlock $edited 'office' | Out-Null } catch { $rejected = $true }
    if (!$rejected) { throw 'Ambiguous shared configuration was changed' }
}
$errors = $null
$null = [Management.Automation.Language.Parser]::ParseFile((Join-Path $PSScriptRoot '..\Enable-PairedSsh.ps1'), [ref]$null, [ref]$errors)
if ($errors.Count) { throw ($errors | Out-String) }
'10 SSH configuration cases passed'
