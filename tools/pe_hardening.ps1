<#
.SYNOPSIS
    Verifies PE32 / PE32+ DllCharacteristics hardening flags and optional static CRT import hygiene on a Windows binary.

.DESCRIPTION
    Checks the MZ header, PE signature, OptionalHeader magic (PE32 or PE32+),
    and required DllCharacteristics mitigation flags:
      - PE32+ (0x020B): HIGHENTROPYVA (0x0020), DYNAMICBASE (0x0040), NXCOMPAT (0x0100)
      - PE32  (0x010B): DYNAMICBASE (0x0040), NXCOMPAT (0x0100)
    Optional switches:
      - -RequireCfg: requires IMAGE_DLLCHARACTERISTICS_GUARD_CF (0x4000) and
        LOAD_CONFIG GuardFlags (IMAGE_GUARD_CF_INSTRUMENTED | IMAGE_GUARD_CF_FUNCTION_TABLE_PRESENT)
      - -RequireNoSeh: requires IMAGE_DLLCHARACTERISTICS_NO_SEH (0x0400)
      - -RequireCet: requires IMAGE_DLLCHARACTERISTICS_EX_CET_COMPAT (0x0001) in
        IMAGE_DEBUG_TYPE_EX_DLLCHARACTERISTICS (debug directory type 20)
    On PE32 (x86), also validates /SAFESEH (SEHandlerTable != 0 && SEHandlerCount > 0
    in IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG) unless IMAGE_DLLCHARACTERISTICS_NO_SEH is set.
    When -ForbidDynamicCrt is specified, parses IMAGE_DIRECTORY_ENTRY_IMPORT and
    IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT via the PE section table and asserts none
    of vcruntime140.dll, vcruntime140_1.dll, msvcp140.dll, msvcp140_1.dll,
    msvcp140_2.dll, vcruntime140d.dll, msvcp140d.dll, or ucrtbased.dll are imported.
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
    [switch]$RequireNoSeh,

    [Parameter(Mandatory = $false)]
    [switch]$RequireCet,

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
if ($RequireNoSeh) {
    $requiredFlags += ,@("NO_SEH", 0x0400)
}
foreach ($item in $requiredFlags) {
    if (($dllChars -band $item[1]) -eq 0) {
        throw "PE hardening check failed: $label is missing /$($item[0]) (DllCharacteristics=0x$($dllChars.ToString('X4')))"
    }
}
$flagNames = ($requiredFlags | ForEach-Object { $_[0] }) -join ", "
Write-Host "Verified $Format DllCharacteristics on ${label}: 0x$($dllChars.ToString('X4')) ($flagNames)"

if ($ForbidDynamicCrt -or $RequireCet -or $RequireCfg -or $Format -eq "PE32") {
    $numSections = [BitConverter]::ToUInt16($bytes, $peOffset + 6)
    $sizeOfOptHdr = [BitConverter]::ToUInt16($bytes, $peOffset + 20)
    $sizeOfHeaders = [BitConverter]::ToUInt32($bytes, $optOffset + 60)
    $sectionTableOffset = $optOffset + $sizeOfOptHdr
    if ($sectionTableOffset + ($numSections * 40) -gt $bytes.Length) {
        throw "PE hardening check failed: $label has truncated section table"
    }

    $sections = New-Object System.Collections.Generic.List[object]
    for ($i = 0; $i -lt $numSections; $i++) {
        $secOff = $sectionTableOffset + ($i * 40)
        $sections.Add([PSCustomObject]@{
            VirtualSize      = [BitConverter]::ToUInt32($bytes, $secOff + 8)
            VirtualAddress   = [BitConverter]::ToUInt32($bytes, $secOff + 12)
            SizeOfRawData    = [BitConverter]::ToUInt32($bytes, $secOff + 16)
            PointerToRawData = [BitConverter]::ToUInt32($bytes, $secOff + 20)
        })
    }

    function Convert-RvaToOffset {
        param([UInt32]$Rva)
        if ($Rva -eq 0) {
            return -1
        }
        if ($Rva -lt $sizeOfHeaders -and $Rva -lt $bytes.Length) {
            return [int64]$Rva
        }
        foreach ($sec in $sections) {
            if ($sec.SizeOfRawData -eq 0) { continue }
            $mappedSize = if ($sec.VirtualSize -gt 0) {
                [Math]::Min([int64]$sec.VirtualSize, [int64]$sec.SizeOfRawData)
            } else {
                [int64]$sec.SizeOfRawData
            }
            if ($mappedSize -eq 0) { continue }
            $start = [int64]$sec.VirtualAddress
            $end = $start + $mappedSize
            if ([int64]$Rva -ge $start -and [int64]$Rva -lt $end) {
                $off = [int64]$sec.PointerToRawData + ([int64]$Rva - $start)
                if ($off -ge 0 -and $off -lt $bytes.Length) {
                    return $off
                }
            }
        }
        return -1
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
        throw "PE hardening check failed: $label has truncated OptionalHeader data directory count"
    }
    $numRvaAndSizes = [BitConverter]::ToUInt32($bytes, $numRvaAndSizesOffset)
}

if ($RequireCfg -or $Format -eq "PE32") {
    $loadCfgOff = -1
    $loadCfgStructSize = [UInt32]0
    # IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG (index 10)
    if ($numRvaAndSizes -gt 10 -and ($dataDirStart + 11 * 8) -le $bytes.Length) {
        $lcRva = [BitConverter]::ToUInt32($bytes, $dataDirStart + 10 * 8)
        $lcDirSize = [BitConverter]::ToUInt32($bytes, $dataDirStart + 10 * 8 + 4)
        if ($lcRva -ne 0 -and $lcDirSize -ge 4) {
            $off = Convert-RvaToOffset $lcRva
            if ($off -lt 0 -or ($off + 4) -gt $bytes.Length) {
                throw "PE LOAD_CONFIG check failed: $label has unmapped or truncated LOAD_CONFIG directory"
            }
            $loadCfgOff = $off
            $loadCfgStructSize = [BitConverter]::ToUInt32($bytes, [int]$loadCfgOff)
        }
    }

    if ($RequireCfg) {
        $guardFlagsOff = if ($expectedMagic -eq 0x020B) { 144 } else { 88 }
        $minCfgSize = [UInt32]($guardFlagsOff + 4)
        if ($loadCfgOff -lt 0 -or $loadCfgStructSize -lt $minCfgSize -or ($loadCfgOff + $minCfgSize) -gt $bytes.Length) {
            throw "PE CFG check failed: $label is missing a valid LOAD_CONFIG directory with GuardFlags (Size=$loadCfgStructSize, need >= $minCfgSize)"
        }
        $guardFlags = [BitConverter]::ToUInt32($bytes, [int]($loadCfgOff + $guardFlagsOff))
        # IMAGE_GUARD_CF_INSTRUMENTED (0x00000100) | IMAGE_GUARD_CF_FUNCTION_TABLE_PRESENT (0x00000400)
        $requiredGuardFlags = [UInt32]0x00000500
        if (($guardFlags -band $requiredGuardFlags) -ne $requiredGuardFlags) {
            throw "PE CFG check failed: $label LOAD_CONFIG GuardFlags=0x$($guardFlags.ToString('X8')) is missing IMAGE_GUARD_CF_INSTRUMENTED|IMAGE_GUARD_CF_FUNCTION_TABLE_PRESENT (0x00000500)"
        }
        Write-Host "Verified $Format LOAD_CONFIG CFG GuardFlags on ${label}: 0x$($guardFlags.ToString('X8'))"
    }

    if ($Format -eq "PE32") {
        if (($dllChars -band 0x0400) -ne 0) {
            Write-Host "Verified PE32 SEH policy on ${label}: NO_SEH (0x0400)"
        } else {
            if ($loadCfgOff -lt 0 -or $loadCfgStructSize -lt 72 -or ($loadCfgOff + 72) -gt $bytes.Length) {
                throw "PE SAFESEH check failed: $label is missing NO_SEH and valid LOAD_CONFIG SEHandlerTable/SEHandlerCount (Size=$loadCfgStructSize)"
            }
            $sehTable = [BitConverter]::ToUInt32($bytes, [int]($loadCfgOff + 64))
            $sehCount = [BitConverter]::ToUInt32($bytes, [int]($loadCfgOff + 68))
            if ($sehTable -eq 0 -or $sehCount -eq 0) {
                throw "PE SAFESEH check failed: $label is missing /SAFESEH (SEHandlerTable=0x$($sehTable.ToString('X8')), SEHandlerCount=$sehCount)"
            }
            Write-Host "Verified PE32 /SAFESEH on ${label}: SEHandlerTable=0x$($sehTable.ToString('X8')), SEHandlerCount=$sehCount"
        }
    }
}

if ($RequireCet) {
    $cetVerified = $false
    $exDllChars = [UInt32]0
    $exDllCharsCount = 0
    # IMAGE_DIRECTORY_ENTRY_DEBUG (index 6)
    if ($numRvaAndSizes -gt 6 -and ($dataDirStart + 7 * 8) -le $bytes.Length) {
        $debugRva = [BitConverter]::ToUInt32($bytes, $dataDirStart + 6 * 8)
        $debugSize = [BitConverter]::ToUInt32($bytes, $dataDirStart + 6 * 8 + 4)
        if ($debugRva -ne 0 -and $debugSize -ge 28) {
            $dbgOff = Convert-RvaToOffset $debugRva
            if ($dbgOff -lt 0 -or ($dbgOff + [int64]$debugSize) -gt $bytes.Length) {
                throw "PE CET check failed: $label has unmapped or truncated debug directory"
            }
            $entryCount = [int][Math]::Floor($debugSize / 28)
            for ($i = 0; $i -lt $entryCount; $i++) {
                $entryOff = [int]($dbgOff + ($i * 28))
                $dbgType = [BitConverter]::ToUInt32($bytes, $entryOff + 12)
                # IMAGE_DEBUG_TYPE_EX_DLLCHARACTERISTICS == 20
                if ($dbgType -eq 20) {
                    $sizeOfData = [BitConverter]::ToUInt32($bytes, $entryOff + 16)
                    $addrOfRawData = [BitConverter]::ToUInt32($bytes, $entryOff + 20)
                    $ptrToRawData = [BitConverter]::ToUInt32($bytes, $entryOff + 24)
                    if ($ptrToRawData -eq 0 -and $addrOfRawData -eq 0) {
                        throw "PE CET check failed: $label has EX_DLLCHARACTERISTICS debug entry with zero PointerToRawData and AddressOfRawData"
                    }
                    $dataOff = if ($ptrToRawData -ne 0 -and $addrOfRawData -ne 0) {
                        $rvaOff = Convert-RvaToOffset $addrOfRawData
                        if ($rvaOff -ne [int64]$ptrToRawData) {
                            throw "PE CET check failed: $label has mismatched EX_DLLCHARACTERISTICS debug entry offsets (PointerToRawData=0x$($ptrToRawData.ToString('X8')), AddressOfRawData=0x$($addrOfRawData.ToString('X8')) -> $rvaOff)"
                        }
                        [int64]$ptrToRawData
                    } elseif ($ptrToRawData -ne 0) {
                        [int64]$ptrToRawData
                    } else {
                        Convert-RvaToOffset $addrOfRawData
                    }
                    if ($sizeOfData -lt 4 -or $dataOff -lt 0 -or ($dataOff + 4) -gt $bytes.Length) {
                        throw "PE CET check failed: $label has invalid EX_DLLCHARACTERISTICS debug data"
                    }
                    $entryVal = [BitConverter]::ToUInt32($bytes, [int]$dataOff)
                    if ($exDllCharsCount -gt 0) {
                        if ($entryVal -ne $exDllChars) {
                            throw "PE CET check failed: $label has multiple disagreeing EX_DLLCHARACTERISTICS debug entries (0x$($exDllChars.ToString('X8')) vs 0x$($entryVal.ToString('X8')))"
                        }
                        throw "PE CET check failed: $label has multiple EX_DLLCHARACTERISTICS debug entries ($($exDllCharsCount + 1))"
                    }
                    $exDllCharsCount++
                    $exDllChars = $entryVal
                    # IMAGE_DLLCHARACTERISTICS_EX_CET_COMPAT == 0x0001
                    if (($exDllChars -band 0x0001) -ne 0) {
                        $cetVerified = $true
                    }
                }
            }
        }
    }
    if (-not $cetVerified) {
        throw "PE hardening check failed: $label is missing /CETCOMPAT (IMAGE_DLLCHARACTERISTICS_EX_CET_COMPAT=0x0001 in debug directory type 20; got 0x$($exDllChars.ToString('X8')))"
    }
    Write-Host "Verified $Format CET_COMPAT on ${label}: 0x$($exDllChars.ToString('X8'))"
}

if ($ForbidDynamicCrt) {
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
        if ($end -ge $maxEnd) {
            throw "PE import check failed: $label has unterminated ASCII DLL name at file offset 0x$($Offset.ToString('X'))"
        }
        if ($end -eq $Offset) {
            return ""
        }
        return [Text.Encoding]::ASCII.GetString($bytes, [int]$Offset, [int]($end - $Offset))
    }

    $forbidden = @(
        "vcruntime140.dll",
        "vcruntime140_1.dll",
        "msvcp140.dll",
        "msvcp140_1.dll",
        "msvcp140_2.dll",
        "vcruntime140d.dll",
        "msvcp140d.dll",
        "ucrtbased.dll"
    )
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
                # IMAGE_DELAYLOAD_DESCRIPTOR is 32 bytes (8 x DWORD) on both PE32 and PE32+;
                # DllNameRVA at +4 is always a 32-bit field (never a 64-bit pointer).
                $nameField = [UInt64][BitConverter]::ToUInt32($bytes, [int]$descOff + 4)
                if (($attrs -band 1) -ne 0) {
                    $nameRva = [UInt32]$nameField
                } else {
                    $delta = [int64]$nameField - [int64]$imageBase
                    if ($nameField -ne 0 -and ($delta -lt 0 -or $delta -gt [UInt32]::MaxValue)) {
                        throw "PE import check failed: $label has out-of-range delay-load DLL name VA 0x$($nameField.ToString('X8')) for imageBase 0x$($imageBase.ToString('X'))"
                    }
                    $nameRva = if ($nameField -eq 0) { [UInt32]0 } else { [UInt32]$delta }
                }
                if ($attrs -eq 0 -and $nameField -eq 0) {
                    break
                }
                if ($nameField -ne 0) {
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
