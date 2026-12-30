<#
.SYNOPSIS
    Verifies PE32 / PE32+ DllCharacteristics hardening flags on a Windows binary.

.DESCRIPTION
    Checks the MZ header, PE signature, OptionalHeader magic (PE32 or PE32+),
    and required DllCharacteristics mitigation flags:
      - PE32+ (0x020B): HIGHENTROPYVA (0x0020), DYNAMICBASE (0x0040), NXCOMPAT (0x0100)
      - PE32  (0x010B): DYNAMICBASE (0x0040), NXCOMPAT (0x0100)
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Path,

    [Parameter(Mandatory = $true)]
    [ValidateSet("PE32", "PE32+")]
    [string]$Format,

    [Parameter(Mandatory = $false)]
    [string]$DisplayName = "",

    [Parameter(Mandatory = $false)]
    [switch]$RequireCfg
)

$ErrorActionPreference = "Stop"

$expectedMagic = if ($Format -eq "PE32+") { [UInt16]0x020B } else { [UInt16]0x010B }
$label = if ($DisplayName) { $DisplayName } else { Split-Path -Leaf $Path }
$bytes = [IO.File]::ReadAllBytes((Resolve-Path $Path).Path)

if ($bytes.Length -lt 0x40 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
    throw "PE hardening check failed: $label is missing MZ header"
}
$peOffset = [BitConverter]::ToInt32($bytes, 0x3C)
if ($peOffset -lt 0 -or $peOffset + 24 + 72 -gt $bytes.Length) {
    throw "PE hardening check failed: $label has invalid PE header offset ($peOffset)"
}
$peSig = [BitConverter]::ToUInt32($bytes, $peOffset)
if ($peSig -ne 0x00004550) {
    throw "PE hardening check failed: $label has invalid PE signature"
}
$optMagic = [BitConverter]::ToUInt16($bytes, $peOffset + 24)
if ($optMagic -ne $expectedMagic) {
    throw "PE hardening check failed: expected $Format (0x$($expectedMagic.ToString('X4'))) for $label, got 0x$($optMagic.ToString('X4'))"
}
# DllCharacteristics is at offset 70 (0x46) in both PE32 and PE32+ OptionalHeader.
$dllChars = [BitConverter]::ToUInt16($bytes, $peOffset + 24 + 70)
if ($expectedMagic -eq 0x020B) {
    $requiredFlags = @(
        @("HIGHENTROPYVA", 0x0020),
        @("DYNAMICBASE",   0x0040),
        @("NXCOMPAT",      0x0100)
    )
} else {
    $requiredFlags = @(
        @("DYNAMICBASE", 0x0040),
        @("NXCOMPAT",    0x0100)
    )
}
if ($RequireCfg) {
    $requiredFlags += ,@("GUARD_CF", 0x4000)
}
foreach ($item in $requiredFlags) {
    if (($dllChars -band $item[1]) -eq 0) {
        throw "PE hardening check failed: $label is missing /$($item[0]) (DllCharacteristics=0x$($dllChars.ToString('X4')))"
    }
}
$flagNames = ($requiredFlags | ForEach-Object { $_[0] }) -join ", "
Write-Host "Verified $Format DllCharacteristics on ${label}: 0x$($dllChars.ToString('X4')) ($flagNames)"
