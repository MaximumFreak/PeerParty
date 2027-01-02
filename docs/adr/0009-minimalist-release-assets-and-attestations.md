# ADR 0009: Minimalist Release Assets and `release-attestations` Archive

- **Status:** Accepted
- **Date:** 2027-01

## Context

PeerParty's tagged release pipeline (`.github/workflows/release.yml`) produces Windows and Linux shipping binaries, CycloneDX SBOMs, `THIRD-PARTY-NOTICES.md`, a combined `SHA256SUMS` manifest, GitHub build-provenance attestations (`actions/attest-build-provenance`), and keyless Cosign signature bundles (`.github/actions/sign-release-assets/action.yml`). Attaching every `.bundle`, `.cdx.json`, and notices file directly to each public GitHub Release would turn a 2-platform download page into a cluttered list of 12+ assets and obscure the files end users actually need. At the same time, reviewers and security tools need permanent, immutable access to signatures, SBOMs, and notices beyond GitHub Actions' 90-day artifact retention window.

## Decision

Keep every public GitHub Release minimalist with **strictly 3 downloadable assets**, and store the full verification and compliance bundle out-of-band:

1. **Public GitHub Release assets (tagged releases and rolling nightly):**
   - `peerparty.exe` — Windows x64 launcher with embedded x64/x86 hook DLLs.
   - `PeerParty-Linux-SteamOS.AppImage` — Linux / SteamOS AppImage bundling the Linux binary and Proton `peerparty.exe`.
   - `SHA256SUMS` — combined SHA-256 manifest covering both binaries, both CycloneDX SBOMs, and `THIRD-PARTY-NOTICES.md`.
2. **Permanent archive on orphan branch `release-attestations` (tagged releases):**
   - `.github/workflows/release.yml` commits the complete verification set to `releases/<tag>/` on the orphan `release-attestations` branch: `peerparty.exe.bundle`, `PeerParty-Linux-SteamOS.AppImage.bundle`, `peerparty-windows-sbom.cdx.json`, `peerparty-windows-sbom.cdx.json.bundle`, `peerparty-linux-sbom.cdx.json`, `peerparty-linux-sbom.cdx.json.bundle`, `THIRD-PARTY-NOTICES.md`, `THIRD-PARTY-NOTICES.md.bundle`, `SHA256SUMS`, and `SHA256SUMS.bundle`.
   - Existing `releases/<tag>/` directories are rejected rather than overwritten so historical release attestations remain immutable.
   - A 90-day GitHub Actions artifact (`release-compliance-and-signatures`) is also uploaded as a secondary copy for CI runs.
3. **Rolling nightly retention:**
   - `.github/workflows/nightly.yml` (via `.github/actions/publish-nightly/action.yml`) publishes the same 3 minimalist assets, generates provenance attestations and Cosign bundles, and retains `nightly-compliance-and-signatures` as a 90-day GitHub Actions artifact instead of writing to `release-attestations` (since `nightly` is a rolling, force-updated tag).
4. **Release-body Verification footer and provenance verification:**
   - Tagged GitHub Releases append a compact 1-line **Verification** footer linking to `https://github.com/MaximumFreak/PeerParty/tree/release-attestations/releases/<tag>` and citing `gh attestation verify <asset> --repo MaximumFreak/PeerParty` for SLSA build-provenance verification.

## Consequences

- End users see only the Windows executable, the Linux / SteamOS AppImage, and `SHA256SUMS` on every release page.
- Auditors and automated verifiers can permanently retrieve Cosign bundles, CycloneDX SBOMs, and third-party notices for any tagged release from `release-attestations/releases/<tag>/` and verify build provenance directly with `gh attestation verify`.
- Because `release-attestations` is an orphan branch, archiving compliance artifacts does not bloat `main`'s git history.
