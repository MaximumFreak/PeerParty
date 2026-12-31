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
$dlls = Get-ChildItem -LiteralPath $env:PPTEST_PHOTON_V5_DIR -File | Where-Object { $_.Name -in 'PhotonClient.dll', 'Photon.Realtime.dll' } | Sort-Object Name
if ($dlls.Count -lt 2) { throw "PPTEST_PHOTON_V5_DIR must contain PhotonClient.dll and Photon.Realtime.dll: $env:PPTEST_PHOTON_V5_DIR" }
. (Join-Path (Split-Path -Parent $PSScriptRoot) 'photon\_run_common.ps1')
Invoke-PhotonTestRunner `
    -PeerParty $PeerParty `
    -DllDir $env:PPTEST_PHOTON_V5_DIR `
    -Dlls $dlls `
    -ScriptRoot $PSScriptRoot `
    -ProjectRelPath 'PhotonV5Test\PhotonV5Test.csproj' `
    -ExeName 'PhotonV5Test.exe' `
    -LogFilter 'PhotonV5Test-*' `
    -OutPrefix 'pp-photon-v5-test' `
    -RunPrefix 'pp-photon-v5-run' `
    -MutexPrefix 'PeerPartyPhotonV5Build' `
    -EnvPropName 'PPTEST_PHOTON_V5_DIR' `
    -ResultPrefix 'PHOTON_V5_TEST'
