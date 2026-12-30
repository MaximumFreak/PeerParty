<#
.SYNOPSIS
    Verifies PE32 / PE32+ DllCharacteristics hardening flags and optional static CRT import hygiene on a Windows binary.

.DESCRIPTION
    Checks the MZ header, PE signature, OptionalHeader magic (PE32 or PE32+),
    and required DllCharacteristics mitigation flags:
      - PE32+ (0x020B): HIGHENTROPYVA (0x0020), DYNAMICBASE (0x0040), NXCOMPAT (0x0100)
      - PE32  (0x010B): DYNAMICBASE (0x0040), NXCOMPAT (0x0100)
    When -ForbidDynamicCrt is specified, parses IMAGE_DIRECTORY_ENTRY_IMPORT and
    IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT via the PE section table and asserts none
    of vcruntime140.dll, vcruntime140_1.dll, or msvcp140.dll are imported.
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
    [switch]$RequireCfg,

    [Parameter(Mandatory = $false)]
    [switch]$ForbidDynamicCrt
)

$ErrorActionPreference = "Stop"

$expectedMagic = if ($Format -eq "PE32+") { [UInt16]0x020B } else { [UInt16]0x010B }
$label = if ($DisplayName) { $DisplayName } else { Split-Path -Leaf $Path }
$bytes = [IO.File]::ReadAllBytes((Resolve-Path $Path).Path)

if ($bytes.Length -lt 0x40 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
    throw "PE hardening check failed: $label is missing MZ header"
}
$peOffset = [BitConverter]::ToInt32($bytes, 0x3C)
if ($peOffset -lt 0 -or $peOffset + 24 + 96 -gt $bytes.Length) {
    throw "PE hardening check failed: $label has invalid PE header offset ($peOffset)"
}
$peSig = [BitConverter]::ToUInt32($bytes, $peOffset)
if ($peSig -ne 0x00004550) {
    throw "PE hardening check failed: $label has invalid PE signature"
}
$optOffset = $peOffset + 24
$optMagic = [BitConverter]::ToUInt16($bytes, $optOffset)
if ($optMagic -ne $expectedMagic) {
    throw "PE hardening check failed: expected $Format (0x$($expectedMagic.ToString('X4'))) for $label, got 0x$($optMagic.ToString('X4'))"
}
# DllCharacteristics is at offset 70 (0x46) in both PE32 and PE32+ OptionalHeader.
$dllChars = [BitConverter]::ToUInt16($bytes, $optOffset + 70)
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

if ($ForbidDynamicCrt) {
    $numSections = [BitConverter]::ToUInt16($bytes, $peOffset + 6)
    $sizeOfOptHdr = [BitConverter]::ToUInt16($bytes, $peOffset + 20)
    $sizeOfHeaders = [BitConverter]::ToUInt32($bytes, $optOffset + 60)
    $sectionTableOffset = $optOffset + $sizeOfOptHdr
    if ($sectionTableOffset + ($numSections * 40) -gt $bytes.Length) {
        throw "PE import check failed: $label has truncated section table"
    }

    $sections = New-Object System.Collections.Generic.List[object]
    for ($i = 0; $i -lt $numSections; $i++) {
        $secOff = $sectionTableOffset + ($i * 40)
        $sections.Add([PSCustomObject]@{
            VirtualAddress   = [BitConverter]::ToUInt32($bytes, $secOff + 12)
            SizeOfRawData    = [BitConverter]::ToUInt32($bytes, $secOff + 16)
            PointerToRawData = [BitConverter]::ToUInt32($bytes, $secOff + 20)
        })
    }

    function Convert-RvaToOffset {
        param([UInt32]$Rva)
        if ($Rva -lt $sizeOfHeaders -and $Rva -lt $bytes.Length) {
            return [int64]$Rva
        }
        foreach ($sec in $sections) {
            if ($sec.SizeOfRawData -eq 0) { continue }
            $start = [int64]$sec.VirtualAddress
            $end = $start + [int64]$sec.SizeOfRawData
            if ([int64]$Rva -ge $start -and [int64]$Rva -lt $end) {
                $off = [int64]$sec.PointerToRawData + ([int64]$Rva - $start)
                if ($off -ge 0 -and $off -lt $bytes.Length) {
                    return $off
                }
            }
        }
        return -1
    }

    function Read-CStringAscii {
        param([int64]$Offset)
        if ($Offset -lt 0 -or $Offset -ge $bytes.Length) {
            return $null
        }
        $maxEnd = [Math]::Min([int64]$bytes.Length, $Offset + 260)
        $end = $Offset
        while ($end -lt $maxEnd -and $bytes[$end] -ne 0) {
            $end++
        }
        if ($end -eq $Offset) {
            return ""
        }
        return [Text.Encoding]::ASCII.GetString($bytes, [int]$Offset, [int]($end - $Offset))
    }

    if ($expectedMagic -eq 0x020B) {
        $numRvaAndSizesOffset = $optOffset + 108
        $dataDirStart = $optOffset + 112
        $imageBase = [BitConverter]::ToUInt64($bytes, $optOffset + 24)
    } else {
        $numRvaAndSizesOffset = $optOffset + 92
        $dataDirStart = $optOffset + 96
        $imageBase = [UInt64][BitConverter]::ToUInt32($bytes, $optOffset + 28)
    }
    if ($numRvaAndSizesOffset + 4 -gt $bytes.Length) {
        throw "PE import check failed: $label has truncated OptionalHeader data directory count"
    }
    $numRvaAndSizes = [BitConverter]::ToUInt32($bytes, $numRvaAndSizesOffset)

    $forbidden = @("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll")
    $importedDlls = New-Object System.Collections.Generic.List[string]
    $violations = New-Object System.Collections.Generic.List[string]

    # IMAGE_DIRECTORY_ENTRY_IMPORT (index 1)
    if ($numRvaAndSizes -gt 1 -and ($dataDirStart + 16) -le $bytes.Length) {
        $importRva = [BitConverter]::ToUInt32($bytes, $dataDirStart + 8)
        if ($importRva -ne 0) {
            $descOff = Convert-RvaToOffset $importRva
            if ($descOff -lt 0) {
                throw "PE import check failed: $label has unmapped import directory RVA 0x$($importRva.ToString('X8'))"
            }
            while ($descOff + 20 -le $bytes.Length) {
                $oft = [BitConverter]::ToUInt32($bytes, [int]$descOff)
                $ts = [BitConverter]::ToUInt32($bytes, [int]$descOff + 4)
                $fwd = [BitConverter]::ToUInt32($bytes, [int]$descOff + 8)
                $nameRva = [BitConverter]::ToUInt32($bytes, [int]$descOff + 12)
                $ft = [BitConverter]::ToUInt32($bytes, [int]$descOff + 16)
                if ($oft -eq 0 -and $ts -eq 0 -and $fwd -eq 0 -and $nameRva -eq 0 -and $ft -eq 0) {
                    break
                }
                if ($nameRva -ne 0) {
                    $nameOff = Convert-RvaToOffset $nameRva
                    $dllName = Read-CStringAscii $nameOff
                    if ($null -eq $dllName) {
                        throw "PE import check failed: $label has unmapped import DLL name RVA 0x$($nameRva.ToString('X8'))"
                    }
                    $importedDlls.Add($dllName)
                    if ($forbidden -contains $dllName.ToLowerInvariant()) {
                        $violations.Add("import:$dllName")
                    }
                }
                $descOff += 20
            }
        }
    }

    # IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT (index 13)
    if ($numRvaAndSizes -gt 13 -and ($dataDirStart + 14 * 8) -le $bytes.Length) {
        $delayRva = [BitConverter]::ToUInt32($bytes, $dataDirStart + 13 * 8)
        if ($delayRva -ne 0) {
            $descOff = Convert-RvaToOffset $delayRva
            if ($descOff -lt 0) {
                throw "PE import check failed: $label has unmapped delay-load directory RVA 0x$($delayRva.ToString('X8'))"
            }
            while ($descOff + 32 -le $bytes.Length) {
                $attrs = [BitConverter]::ToUInt32($bytes, [int]$descOff)
                $nameField = [BitConverter]::ToUInt32($bytes, [int]$descOff + 4)
                if ($attrs -eq 0 -and $nameField -eq 0) {
                    break
                }
                if ($nameField -ne 0) {
                    $nameRva = if (($attrs -band 1) -ne 0) {
                        $nameField
                    } else {
                        $delta = [int64][UInt64]$nameField - [int64]$imageBase
                        if ($delta -lt 0 -or $delta -gt [UInt32]::MaxValue) { 0 } else { [UInt32]$delta }
                    }
                    $nameOff = Convert-RvaToOffset $nameRva
                    $dllName = Read-CStringAscii $nameOff
                    if ($null -eq $dllName) {
                        throw "PE import check failed: $label has unmapped delay-load DLL name RVA 0x$($nameRva.ToString('X8'))"
                    }
                    $importedDlls.Add("delay:$dllName")
                    if ($forbidden -contains $dllName.ToLowerInvariant()) {
                        $violations.Add("delay-import:$dllName")
                    }
                }
                $descOff += 32
            }
        }
    }

    if ($violations.Count -gt 0) {
        $found = ($violations | Sort-Object -Unique) -join ", "
        throw "PE static CRT check failed: $label imports forbidden dynamic CRT DLL(s): $found"
    }
    Write-Host "Verified $Format import table on ${label}: $($importedDlls.Count) import(s), no dynamic CRT DLLs ($($forbidden -join ', '))"
}
