# Photon's own .NET client (a game's Photon3Unity3D / PhotonRealtime / PhotonChat, copied
# to $env:PPTEST_PHOTON_DIR) against PeerParty's Photon servers, inside one
# `peerparty.exe` process: the client looks up ns.photonengine.io, the hook
# redirects it and hosts the name, master and game servers. Three clients (v1.6 with
# Auth, v1.8 with AuthOnce, v1.8 with Auth) create, list, join-random and join a room,
# swap events (a 5000-byte one), properties and a cached event, the master client
# leaves; clients over TCP and WebSocket join; an SQL lobby matches by filter; a player
# drops out of a room with a PlayerTTL and rejoins as the same actor; then two Photon
# Chat clients swap a channel message, a private message and a friend's status.
# Exit code 0 = PHOTON_TEST_OK.

param([string]$PeerParty = $(if ($env:CARGO_TARGET_DIR) { Join-Path $env:CARGO_TARGET_DIR 'testexe\peerparty.exe' } else { "$env:TEMP\cargo-target\peerparty\testexe\peerparty.exe" }))
$ErrorActionPreference = 'Stop'
if (-not $env:PPTEST_PHOTON_DIR) { throw 'Set PPTEST_PHOTON_DIR to a folder with copies of the Photon DLLs.' }
$dlls = Get-ChildItem -LiteralPath $env:PPTEST_PHOTON_DIR -File | Sort-Object Name
. (Join-Path $PSScriptRoot '_run_common.ps1')
Invoke-PhotonTestRunner `
    -PeerParty $PeerParty `
    -DllDir $env:PPTEST_PHOTON_DIR `
    -Dlls $dlls `
    -ScriptRoot $PSScriptRoot `
    -ProjectRelPath 'PhotonTest\PhotonTest.csproj' `
    -ExeName 'PhotonTest.exe' `
    -LogFilter 'PhotonTest-*' `
    -OutPrefix 'pp-photon-test' `
    -RunPrefix 'pp-photon-run' `
    -MutexPrefix 'PeerPartyPhotonBuild' `
    -EnvPropName 'PPTEST_PHOTON_DIR' `
    -ResultPrefix 'PHOTON_TEST'
