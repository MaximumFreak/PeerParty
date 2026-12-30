# Photon's own Realtime v5 .NET client (PhotonClient.dll + Photon.Realtime.dll, in
# $env:PPTEST_PHOTON_V5_DIR) against PeerParty's Photon servers, inside one
# `peerparty.exe` process: the client looks up ns.photonengine.io, the hook redirects it
# and hosts the name, master and game servers. Clients over UDP (Auth, AuthOnce,
# AuthOnceWss), TCP, WebSocket and WebSocketSecure create, list, join-random and join a
# room, swap reliable, fragmented (5000-byte), unreliable and cached events, update room
# and player properties, match an SQL lobby filter, and drop/rejoin with PlayerTtl.
# Exit code 0 = PHOTON_V5_TEST_OK.

param([string]$PeerParty = $(if ($env:CARGO_TARGET_DIR) { Join-Path $env:CARGO_TARGET_DIR 'testexe\peerparty.exe' } else { "$env:TEMP\cargo-target\peerparty\testexe\peerparty.exe" }))
$ErrorActionPreference = 'Stop'
if (-not $env:PPTEST_PHOTON_V5_DIR) { throw 'Set PPTEST_PHOTON_V5_DIR to a folder with copies of PhotonClient.dll and Photon.Realtime.dll.' }
if (-not (Test-Path -LiteralPath $PeerParty)) { throw "peerparty.exe not found: $PeerParty" }
$dlls = Get-ChildItem -LiteralPath $env:PPTEST_PHOTON_V5_DIR -File | Where-Object { $_.Name -in 'PhotonClient.dll', 'Photon.Realtime.dll' } | Sort-Object Name
if ($dlls.Count -lt 2) { throw "PPTEST_PHOTON_V5_DIR must contain PhotonClient.dll and Photon.Realtime.dll: $env:PPTEST_PHOTON_V5_DIR" }
$stampSrc = ($dlls | ForEach-Object { '{0}|{1}|{2}' -f $_.Name, $_.Length, $_.LastWriteTimeUtc.Ticks }) -join "`n"
$sha = [Security.Cryptography.SHA256]::Create().ComputeHash([Text.Encoding]::UTF8.GetBytes($stampSrc))
$stamp = ([BitConverter]::ToString($sha)).Replace('-', '').Substring(0, 16)
$out = Join-Path $env:TEMP "pp-photon-v5-test\$stamp"
$built = Join-Path $out 'PhotonV5Test.exe'
$src = Get-ChildItem $PSScriptRoot -Recurse -File | Where-Object { $_.Extension -in '.cs', '.csproj', '.props' -and $_.FullName -notmatch '\\(bin|obj)\\' }
$newest = ($src | Measure-Object LastWriteTimeUtc -Maximum).Maximum
$lock = New-Object System.Threading.Mutex($false, "Local\PeerPartyPhotonV5Build-$stamp")
try { [void]$lock.WaitOne() } catch [System.Threading.AbandonedMutexException] {}
try {
    if (-not (Test-Path -LiteralPath $built) -or (Get-Item -LiteralPath $built).LastWriteTimeUtc -lt $newest) {
        dotnet build (Join-Path $PSScriptRoot 'PhotonV5Test\PhotonV5Test.csproj') -c Release -o $out -p:PPTEST_PHOTON_V5_DIR=$env:PPTEST_PHOTON_V5_DIR -p:PPTEST_STAMP=$stamp | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'build failed' }
    }
}
finally { $lock.ReleaseMutex(); $lock.Dispose() }
$work = if ($env:PPTEST_DIR) { $env:PPTEST_DIR } else { Join-Path $env:TEMP ('pp-photon-v5-run-' + [guid]::NewGuid().ToString('n')) }
$logs = Join-Path $work 'logs'
New-Item -ItemType Directory -Force -Path $logs | Out-Null
$env:PEERPARTY_LOOPBACK = '1'
$ErrorActionPreference = 'Continue'
& $PeerParty --log-dir $logs (Join-Path $out 'PhotonV5Test.exe') 2>&1 | ForEach-Object { "$_" }
$code = $LASTEXITCODE
$log = Get-ChildItem $logs -Recurse -Filter 'PhotonV5Test-*' | Sort-Object LastWriteTime | Select-Object -Last 1
if ($log) { Get-Content $log.FullName | Select-String 'photon' | ForEach-Object Line }
if (-not $env:PPTEST_DIR) { Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue }
if ($code -eq 0) { 'PHOTON_V5_TEST_OK'; exit 0 } else { "PHOTON_V5_TEST_FAIL (exit $code)"; exit 1 }
