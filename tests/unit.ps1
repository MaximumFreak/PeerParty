# Fast workspace unit and loopback tests without building/embedding hook DLLs into the
# launcher. App unit tests never inject, so `PEERPARTY_HOOKS=none` avoids spawning
# nested x64 + x86 `peerparty_hook` builds from `app/build.rs`.
#
# Usage:
#   tests\unit.ps1
#   tests\unit.ps1 -p peerparty_hook log::
#   tests\unit.ps1 -NoNextest -- --nocapture

param(
    [switch]$NoNextest,
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$CargoArgs = @()
)

$ErrorActionPreference = 'Continue'
$root = Split-Path $PSScriptRoot
$savedHooks = [Environment]::GetEnvironmentVariable('PEERPARTY_HOOKS', 'Process')
$savedLoopback = [Environment]::GetEnvironmentVariable('PEERPARTY_LOOPBACK', 'Process')
$savedTestTurns = [Environment]::GetEnvironmentVariable('PEERPARTY_TEST_TURNS', 'Process')

$hasTarget = $false
$targetsCore = $false
for ($i = 0; $i -lt $CargoArgs.Count; $i++) {
    $a = $CargoArgs[$i]
    if ($a -eq '-p' -or $a -eq '--package' -or $a -eq '--workspace' -or $a -eq '--manifest-path') {
        $hasTarget = $true
        if ($a -eq '--workspace') {
            $targetsCore = $true
        }
        elseif (($a -eq '-p' -or $a -eq '--package') -and ($i + 1 -lt $CargoArgs.Count) -and $CargoArgs[$i + 1] -eq 'peerparty_core') {
            $targetsCore = $true
        }
    }
    elseif ($a -eq '-p=peerparty_core' -or $a -eq '--package=peerparty_core') {
        $hasTarget = $true
        $targetsCore = $true
    }
}

$argsList = @('--locked')
if (-not $hasTarget) {
    $argsList += '--workspace'
    $targetsCore = $true
}
if ($CargoArgs.Count -gt 0) { $argsList += $CargoArgs }

$useNextest = (-not $NoNextest) -and [bool](Get-Command cargo-nextest -ErrorAction SilentlyContinue)

Push-Location $root
try {
    $env:PEERPARTY_HOOKS = 'none'
    $env:PEERPARTY_LOOPBACK = '1'
    $env:PEERPARTY_TEST_TURNS = '10'
    if ($useNextest) {
        $nextestArgs = @('run', '--profile', 'ci')
        if ($targetsCore) { $nextestArgs += @('--test-threads', '6') }
        $nextestArgs += $argsList
        & cargo nextest @nextestArgs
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
    Pop-Location
}
