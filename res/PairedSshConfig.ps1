# These functions operate only on text. Installation and removal must agree on
# the exact block before editing a machine's shared sshd configuration.
function Get-PairedSshBlock([string]$account) {
    "# BEGIN NearDesk paired SSH v2`r`nMatch User `"$account`" Address 127.0.0.1,::1`r`n    PasswordAuthentication no`r`n    KbdInteractiveAuthentication no`r`n    TrustedUserCAKeys __PROGRAMDATA__/ssh/NearDeskTrust/authority.pub`r`n# END NearDesk paired SSH v2"
}
function Remove-PairedSshBlock([string]$text, [string]$account) {
    $v1 = "# NearDesk paired SSH v1`r`nMatch User `"$account`"`r`n    TrustedUserCAKeys __PROGRAMDATA__/ssh/NearDeskTrust/authority.pub"
    $ownedBlocks = 0
    foreach ($block in @((Get-PairedSshBlock $account), $v1)) {
        $pattern = '(?m)^' + ((($block -split '\r?\n') | ForEach-Object { [Regex]::Escape($_) }) -join '\r?\n') + '(?:\r?\n|\z)'
        $found = [regex]::Matches($text, $pattern)
        $ownedBlocks += $found.Count
        if ($ownedBlocks -gt 1) { throw 'Duplicate NearDesk SSH configuration' }
        if ($found.Count -eq 1) {
            $m = $found[0]
            # An administrator may have extended our Match section. Removing its
            # header would otherwise turn those additions into global settings.
            $after = $text.Substring($m.Index + $m.Length)
            if ($after -notmatch '(?is)\A(?:[ \t]*(?:#[^\n]*)?\r?\n)*[ \t]*(?:\z|Match\s)') {
                throw 'The NearDesk SSH block contains additional administrator settings'
            }
            $text = $text.Remove($m.Index, $m.Length)
        }
    }
    if ($text -match '(?im)^# (?:BEGIN |END )?NearDesk paired SSH v[12]') {
        throw 'The NearDesk SSH block has been edited; the shared configuration was preserved'
    }
    return $text
}
function Add-PairedSshBlock([string]$text, [string]$account) {
    $clean = Remove-PairedSshBlock $text $account
    if ($text -match '(?m)^# BEGIN NearDesk paired SSH v2\r?$') { return $text }
    if ($clean.Length -gt 0 -and !$clean.EndsWith("`n")) { $clean += "`r`n" }
    return $clean + (Get-PairedSshBlock $account) + "`r`n"
}
