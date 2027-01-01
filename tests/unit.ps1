# Fast workspace unit and loopback tests without building/embedding hook DLLs into the
# launcher. App unit tests never inject, so `PEERPARTY_HOOKS=none` avoids spawning
# nested x64 + x86 `peerparty_hook` builds from `app/build.rs`.
#
# Usage:
#   tests\unit.ps1
#   tests\unit.ps1 -p peerparty_hook log::
#   tests\unit.ps1 -NoNextest -- --nocapture

param(
    [switch]$Help,
    [switch]$NoNextest,
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$CargoArgs = @()
)

function Show-Usage {
    @'
Usage: tests\unit.ps1 [OPTIONS] [-- CARGO_TEST_ARGS...]

Run fast workspace unit and loopback tests without building/embedding hook DLLs.

Options:
  -Help, -h, --help         Show this help message and exit.
  -NoNextest                Use `cargo test` instead of `cargo nextest`.
  -p, --package PKG         Run tests for the specified package (repeatable).
  --workspace               Run tests for all workspace packages.
  --exclude PKG             Exclude a package (repeatable).
  --manifest-path PATH      Path to Cargo.toml.
  --test-threads N          Override test thread count (default cap of 6 for peerparty_core).
  --                        Stop parsing wrapper options and forward the rest to cargo/test binary.
'@ | Write-Output
}

if ($Help) {
    Show-Usage
    exit 0
}

$ErrorActionPreference = 'Continue'
$root = Split-Path $PSScriptRoot
$savedHooks = [Environment]::GetEnvironmentVariable('PEERPARTY_HOOKS', 'Process')
$savedLoopback = [Environment]::GetEnvironmentVariable('PEERPARTY_LOOPBACK', 'Process')
$savedTestTurns = [Environment]::GetEnvironmentVariable('PEERPARTY_TEST_TURNS', 'Process')
$savedNoBuildSha = [Environment]::GetEnvironmentVariable('PEERPARTY_NO_BUILD_SHA', 'Process')

$hasTarget = $false
$hasWorkspace = $false
$hasManifestPath = $false
$targetsCore = $false
$excludesCore = $false
$hasTestThreads = $false
$explicitPkgs = [System.Collections.Generic.List[string]]::new()
$excludedPkgs = [System.Collections.Generic.List[string]]::new()
$restArgs = [System.Collections.Generic.List[string]]::new()
for ($i = 0; $i -lt $CargoArgs.Count; $i++) {
    $a = $CargoArgs[$i]
    if ($a -eq '--') {
        for ($j = $i; $j -lt $CargoArgs.Count; $j++) {
            if ($CargoArgs[$j] -eq '--test-threads' -or $CargoArgs[$j] -like '--test-threads=*') {
                $hasTestThreads = $true
            }
            $restArgs.Add($CargoArgs[$j])
        }
        break
    }
    elseif ($a -eq '-h' -or $a -eq '--help') {
        Show-Usage
        exit 0
    }
    elseif ($a -eq '-p' -or $a -eq '--package') {
        $hasTarget = $true
        if ($i + 1 -lt $CargoArgs.Count) {
            $pkg = $CargoArgs[$i + 1]
            $explicitPkgs.Add($pkg)
            if ($pkg -eq 'peerparty_core') { $targetsCore = $true }
            $i++
        }
        else {
            [Console]::Error.WriteLine("error: option '$a' requires a package name")
            exit 2
        }
    }
    elseif ($a -like '-p=*' -or $a -like '--package=*') {
        $hasTarget = $true
        $pkg = $a.Substring($a.IndexOf('=') + 1)
        $explicitPkgs.Add($pkg)
        if ($pkg -eq 'peerparty_core') { $targetsCore = $true }
    }
    elseif ($a -eq '--exclude') {
        if ($i + 1 -lt $CargoArgs.Count) {
            $pkg = $CargoArgs[$i + 1]
            $excludedPkgs.Add($pkg)
            if ($pkg -eq 'peerparty_core') { $excludesCore = $true }
            $i++
        }
        else {
            [Console]::Error.WriteLine("error: option '$a' requires a package name")
            exit 2
        }
    }
    elseif ($a -like '--exclude=*') {
        $pkg = $a.Substring($a.IndexOf('=') + 1)
        $excludedPkgs.Add($pkg)
        if ($pkg -eq 'peerparty_core') { $excludesCore = $true }
    }
    elseif ($a -eq '--test-threads') {
        $hasTestThreads = $true
        $restArgs.Add($a)
        if ($i + 1 -lt $CargoArgs.Count) {
            $restArgs.Add($CargoArgs[$i + 1])
            $i++
        }
    }
    elseif ($a -like '--test-threads=*') {
        $hasTestThreads = $true
        $restArgs.Add($a)
    }
    elseif ($a -eq '--workspace') {
        $hasTarget = $true
        $hasWorkspace = $true
        $targetsCore = $true
    }
    elseif ($a -eq '--manifest-path') {
        $hasTarget = $true
        $hasManifestPath = $true
        $restArgs.Add($a)
        if ($i + 1 -lt $CargoArgs.Count) {
            $restArgs.Add($CargoArgs[$i + 1])
            $i++
        }
    }
    elseif ($a -like '--manifest-path=*') {
        $hasTarget = $true
        $hasManifestPath = $true
        $restArgs.Add($a)
    }
    else {
        $restArgs.Add($a)
    }
}

if ($excludesCore -and $hasWorkspace -and $explicitPkgs.Count -eq 0) {
    $targetsCore = $false
}

$argsList = @('--locked')
if (-not $hasTarget) {
    $argsList += '--workspace'
    $hasWorkspace = $true
    $targetsCore = -not $excludesCore
}
if ($CargoArgs.Count -gt 0) { $argsList += $CargoArgs }

$useNextest = (-not $NoNextest) -and [bool](Get-Command cargo-nextest -ErrorAction SilentlyContinue)

Push-Location $root
try {
    $env:PEERPARTY_HOOKS = 'none'
    $env:PEERPARTY_LOOPBACK = '1'
    $env:PEERPARTY_TEST_TURNS = '10'
    $env:PEERPARTY_NO_BUILD_SHA = '1'
    if ($useNextest) {
        $coreThreadArgs = if ($hasTestThreads) { @() } else { @('--test-threads', '6') }
        if ($targetsCore -and -not $hasManifestPath -and $hasWorkspace -and $explicitPkgs.Count -eq 0) {
            # Cap nextest concurrency for peerparty_core only so other packages run at full parallelism.
            # Tolerate exit code 4 (NO_TESTS_RUN) on one half when a user filter matches only the other half.
            & cargo nextest run --profile ci @coreThreadArgs --locked -p peerparty_core @restArgs
            $coreRc = $LASTEXITCODE
            if ($coreRc -ne 0 -and $coreRc -ne 4) { exit $coreRc }
            $otherExcludeArgs = @()
            foreach ($ex in $excludedPkgs) {
                $otherExcludeArgs += @('--exclude', $ex)
            }
            & cargo nextest run --profile ci --locked --workspace --exclude peerparty_core @otherExcludeArgs @restArgs
            $otherRc = $LASTEXITCODE
            if ($otherRc -ne 0 -and $otherRc -ne 4) { exit $otherRc }
            if ($coreRc -eq 4 -and $otherRc -eq 4) { exit 4 }
            exit 0
        }
        elseif ($targetsCore -and -not $hasManifestPath -and $explicitPkgs.Count -gt 1) {
            $nonCoreArgs = @()
            foreach ($pkg in $explicitPkgs) {
                if ($pkg -ne 'peerparty_core') { $nonCoreArgs += @('-p', $pkg) }
            }
            & cargo nextest run --profile ci @coreThreadArgs --locked -p peerparty_core @restArgs
            $coreRc = $LASTEXITCODE
            if ($nonCoreArgs.Count -gt 0) {
                if ($coreRc -ne 0 -and $coreRc -ne 4) { exit $coreRc }
                & cargo nextest run --profile ci --locked @nonCoreArgs @restArgs
                $otherRc = $LASTEXITCODE
                if ($otherRc -ne 0 -and $otherRc -ne 4) { exit $otherRc }
                if ($coreRc -eq 4 -and $otherRc -eq 4) { exit 4 }
                exit 0
            }
            exit $coreRc
        }
        else {
            $nextestArgs = @('run', '--profile', 'ci')
            if ($targetsCore -and -not $hasTestThreads) { $nextestArgs += @('--test-threads', '6') }
            $nextestArgs += $argsList
            & cargo nextest @nextestArgs
        }
    }
    else {
        & cargo test @argsList
    }
    exit $LASTEXITCODE
}
finally {
    if ($null -eq $savedHooks) { Remove-Item Env:\PEERPARTY_HOOKS -ErrorAction SilentlyContinue }
    else { Set-Item Env:\PEERPARTY_HOOKS -Value $savedHooks }
    if ($null -eq $savedLoopback) { Remove-Item Env:\PEERPARTY_LOOPBACK -ErrorAction SilentlyContinue }
    else { Set-Item Env:\PEERPARTY_LOOPBACK -Value $savedLoopback }
    if ($null -eq $savedTestTurns) { Remove-Item Env:\PEERPARTY_TEST_TURNS -ErrorAction SilentlyContinue }
    else { Set-Item Env:\PEERPARTY_TEST_TURNS -Value $savedTestTurns }
    if ($null -eq $savedNoBuildSha) { Remove-Item Env:\PEERPARTY_NO_BUILD_SHA -ErrorAction SilentlyContinue }
    else { Set-Item Env:\PEERPARTY_NO_BUILD_SHA -Value $savedNoBuildSha }
    Pop-Location
}
