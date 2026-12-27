//! Core Direct3D 11 interface markers shared with `dxgi` without creating a module cycle.

use super::super::{ComIid, ComInterface, Guid};

/// `ID3D11Device` COM interface marker.
pub struct ID3D11Device;
/// `ID3D11Texture2D` COM interface marker.
pub struct ID3D11Texture2D;

// SAFETY: `ID3D11Device` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11Device {}
// SAFETY: `ID3D11Texture2D` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for ID3D11Texture2D {}

// SAFETY: Matches the documented Windows COM IID for `ID3D11Texture2D`.
unsafe impl ComIid for ID3D11Texture2D {
    const IID: Guid = Guid(
        0x6f15aaf2,
        0xd208,
        0x4e89,
        [0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c],
    );
}
