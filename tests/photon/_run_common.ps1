# Shared build/run helper for tests/photon/run.ps1 and tests/photon_v5/run.ps1.
function Invoke-PhotonTestRunner {
    param(
        [Parameter(Mandatory = $true)][string]$PeerParty,
        [Parameter(Mandatory = $true)][string]$DllDir,
        [Parameter(Mandatory = $true)][System.IO.FileInfo[]]$Dlls,
        [Parameter(Mandatory = $true)][string]$ScriptRoot,
        [Parameter(Mandatory = $true)][string]$ProjectRelPath,
        [Parameter(Mandatory = $true)][string]$ExeName,
        [Parameter(Mandatory = $true)][string]$LogFilter,
        [Parameter(Mandatory = $true)][string]$OutPrefix,
        [Parameter(Mandatory = $true)][string]$RunPrefix,
        [Parameter(Mandatory = $true)][string]$MutexPrefix,
        [Parameter(Mandatory = $true)][string]$EnvPropName,
        [Parameter(Mandatory = $true)][string]$ResultPrefix
    )
    if (-not (Test-Path -LiteralPath $PeerParty)) { throw "peerparty.exe not found: $PeerParty" }
    $stampSrc = ($Dlls | ForEach-Object { '{0}|{1}|{2}' -f $_.Name, $_.Length, $_.LastWriteTimeUtc.Ticks }) -join "`n"
    $shaAlg = [Security.Cryptography.SHA256]::Create()
    try {
        $sha = $shaAlg.ComputeHash([Text.Encoding]::UTF8.GetBytes($stampSrc))
    }
    finally {
        $shaAlg.Dispose()
    }
    $stamp = ([BitConverter]::ToString($sha)).Replace('-', '').Substring(0, 16)
    $out = Join-Path $env:TEMP "$OutPrefix\$stamp"
    $built = Join-Path $out $ExeName
    $src = Get-ChildItem $ScriptRoot -Recurse -File | Where-Object { $_.Extension -in '.cs', '.csproj', '.props' -and $_.FullName -notmatch '\\(bin|obj)\\' }
    $newest = ($src | Measure-Object LastWriteTimeUtc -Maximum).Maximum
    # One build of a set at a time, across runs: another run may be building the same one.
    $lock = New-Object System.Threading.Mutex($false, "Local\$MutexPrefix-$stamp")
    try { [void]$lock.WaitOne() } catch [System.Threading.AbandonedMutexException] {}
    try {
        if (-not (Test-Path -LiteralPath $built) -or (Get-Item -LiteralPath $built).LastWriteTimeUtc -lt $newest) {
            dotnet build (Join-Path $ScriptRoot $ProjectRelPath) -c Release -o $out "-p:$EnvPropName=$DllDir" -p:PPTEST_STAMP=$stamp | Out-Null
            if ($LASTEXITCODE -ne 0) { throw 'build failed' }
        }
    }
    finally {
        $lock.ReleaseMutex()
        $lock.Dispose()
    }
    # This run's own log folder (in PPTEST_DIR when tests\run_all.ps1 gives one), so a run
    # beside it can't hand us its log.
    $work = if ($env:PPTEST_DIR) { $env:PPTEST_DIR } else { Join-Path $env:TEMP ("$RunPrefix-" + [guid]::NewGuid().ToString('n')) }
    $logs = Join-Path $work 'logs'
    New-Item -ItemType Directory -Force -Path $logs | Out-Null
    # Loopback only: no Windows Firewall prompt for the test executable.
    $prevLoopback = Get-Item 'env:PEERPARTY_LOOPBACK' -ErrorAction SilentlyContinue
    $prevErrorAction = $ErrorActionPreference
    try {
        $env:PEERPARTY_LOOPBACK = '1'
        # peerparty reports on stderr; that isn't an error here.
        $ErrorActionPreference = 'Continue'
        & $PeerParty --log-dir $logs $built 2>&1 | ForEach-Object { "$_" }
        $code = $LASTEXITCODE
    }
    finally {
        $ErrorActionPreference = $prevErrorAction
        if ($null -eq $prevLoopback) {
            Remove-Item 'env:PEERPARTY_LOOPBACK' -ErrorAction SilentlyContinue
        }
        else {
            $env:PEERPARTY_LOOPBACK = $prevLoopback.Value
        }
    }
    $log = Get-ChildItem $logs -Recurse -Filter $LogFilter | Sort-Object LastWriteTime | Select-Object -Last 1
    if ($log) { Get-Content $log.FullName | Select-String 'photon' | ForEach-Object Line }
    if (-not $env:PPTEST_DIR) { Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue }
    if ($code -eq 0) { "${ResultPrefix}_OK"; exit 0 } else { "${ResultPrefix}_FAIL (exit $code)"; exit 1 }
}
