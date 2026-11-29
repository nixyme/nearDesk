$ErrorActionPreference = 'Stop'
$trusted = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
$sidType = [Security.Principal.SecurityIdentifier]
$write = [Security.AccessControl.FileSystemRights]'Write, Delete, DeleteSubdirectoriesAndFiles, ChangePermissions, TakeOwnership'
function Assert-Protected([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Linked installation entry: $Path" }
    $acl = Get-Acl -LiteralPath $Path
    $descriptor = New-Object Security.AccessControl.RawSecurityDescriptor ($acl.GetSecurityDescriptorBinaryForm(), 0)
    if ($null -eq $descriptor.DiscretionaryAcl) { throw "Missing access controls: $Path" }
    if ($acl.GetOwner($sidType).Value -notin $trusted) { throw "Unexpected installation owner: $Path" }
    foreach ($rule in $acl.GetAccessRules($true, $true, $sidType)) {
        if ($rule.AccessControlType -eq 'Allow' -and $rule.IdentityReference.Value -notin $trusted -and
            ($rule.FileSystemRights -band $write) -ne 0 -and
            ($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -eq 0) {
            throw "Unprotected installation entry: $Path"
        }
    }
    if ($item.PSIsContainer) {
        foreach ($child in Get-ChildItem -LiteralPath $Path -Force) { Assert-Protected $child.FullName }
    }
}
Assert-Protected $env:NEARDESK_VERIFY_ROOT
