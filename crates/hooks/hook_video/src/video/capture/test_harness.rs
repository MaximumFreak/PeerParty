//! Shared WARP D3D11/D3D12 device setup and RAII Win32 handle/mapping guards for video tests.

use peerparty_base::com::d3d11::{ID3D11Device, ID3D11DeviceContext};
use peerparty_base::com::dxgi::IDXGIFactory1;
use peerparty_base::com::{ComIid, ComPtr, Guid};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

use super::super::super::com;
use super::super::super::d3d12::d3d12_com::{DxgiFactory4Ext, IDXGIFactory4};

/// RAII wrapper for a Win32 `HANDLE` closed on drop when non-null.
pub(crate) struct OwnedHandle(pub(crate) HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is owned by this guard and non-null.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// RAII wrapper for a mapped `RingHeader` view and its backing mapping handle.
pub(crate) struct MappedRing {
    _map: OwnedHandle,
    pub(crate) view: *mut u8,
}

impl MappedRing {
    /// Maps a 4096-byte read/write view over an owned mapping handle.
    pub(crate) fn new(map: HANDLE) -> Self {
        use windows_sys::Win32::System::Memory::{FILE_MAP_ALL_ACCESS, MapViewOfFile};
        let owned = OwnedHandle(map);
        // SAFETY: `owned.0` is a valid 4096-byte mapping handle.
        let view =
            unsafe { MapViewOfFile(owned.0, FILE_MAP_ALL_ACCESS, 0, 0, 4096) }.Value as *mut u8;
        assert!(!view.is_null(), "MapViewOfFile failed");
        Self { _map: owned, view }
    }
}

impl Drop for MappedRing {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        if !self.view.is_null() {
            // SAFETY: `self.view` was returned by `MapViewOfFile` in `MappedRing::new`.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view.cast(),
                });
            }
        }
    }
}

/// Creates a DXGI 1.1 factory (`CreateDXGIFactory1`).
pub(crate) fn create_dxgi_factory1() -> ComPtr<IDXGIFactory1> {
    let dxgi = com::load("dxgi.dll");
    type CreateFactory = unsafe extern "system" fn(*const Guid, *mut usize) -> i32;
    // SAFETY: `CreateDXGIFactory1` exported by `dxgi.dll` matches `CreateFactory`.
    let cf: CreateFactory =
        unsafe { std::mem::transmute(com::proc(dxgi, c"CreateDXGIFactory1").unwrap()) };
    let mut factory_raw = 0usize;
    // SAFETY: `IDXGIFactory1::IID` is valid and `factory_raw` is a writable out-pointer.
    assert!(unsafe { cf(&IDXGIFactory1::IID, &mut factory_raw) } >= 0);
    // SAFETY: `CreateDXGIFactory1` succeeded and returned an owned `IDXGIFactory1` pointer.
    unsafe { ComPtr::<IDXGIFactory1>::from_raw(factory_raw) }.unwrap()
}

/// Creates a D3D11 WARP device and immediate context with BGRA support.
pub(crate) fn create_warp_d3d11() -> (ComPtr<ID3D11Device>, ComPtr<ID3D11DeviceContext>) {
    let m = com::load("d3d11.dll");
    type Create = unsafe extern "system" fn(
        usize,
        u32,
        usize,
        u32,
        *const u32,
        u32,
        u32,
        *mut usize,
        *mut u32,
        *mut usize,
    ) -> i32;
    // SAFETY: `D3D11CreateDevice` exported by `d3d11.dll` matches the `Create` ABI.
    let create: Create =
        unsafe { std::mem::transmute(com::proc(m, c"D3D11CreateDevice").unwrap()) };
    let (mut device, mut ctx, mut fl) = (0usize, 0usize, 0u32);
    // SAFETY: Output pointers are valid writable locals and feature level pointer is null.
    let hr = unsafe {
        create(
            0,
            5,
            0,
            0x20,
            std::ptr::null(),
            0,
            7,
            &mut device,
            &mut fl,
            &mut ctx,
        )
    };
    assert!(hr >= 0, "D3D11CreateDevice {hr:#x}");
    // SAFETY: `D3D11CreateDevice` succeeded and returned an owned `ID3D11Device` pointer.
    let device = unsafe { ComPtr::<ID3D11Device>::from_raw(device) }.expect("WARP device");
    // SAFETY: `D3D11CreateDevice` succeeded and returned an owned `ID3D11DeviceContext` pointer.
    let ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx) }.expect("WARP ctx");
    (device, ctx)
}

/// Creates a D3D12 WARP device on a fresh `IDXGIFactory1`.
pub(crate) fn create_warp_d3d12_device<T: ComIid>() -> (ComPtr<IDXGIFactory1>, ComPtr<T>) {
    let factory = create_dxgi_factory1();
    let f4 = factory.query::<IDXGIFactory4>().unwrap();
    let adapter = f4.enum_warp_adapter().expect("EnumWarpAdapter");
    let d3d12 = com::load("d3d12.dll");
    type Create12 = unsafe extern "system" fn(usize, u32, *const Guid, *mut usize) -> i32;
    // SAFETY: `D3D12CreateDevice` exported by `d3d12.dll` matches the `Create12` ABI.
    let c12: Create12 =
        unsafe { std::mem::transmute(com::proc(d3d12, c"D3D12CreateDevice").unwrap()) };
    let mut dev = 0usize;
    assert!(
        // SAFETY: `adapter` is live, `T::IID` is valid, and `dev` is writable.
        unsafe { c12(adapter.as_raw(), 0xb000, &T::IID, &mut dev) } >= 0
    );
    // SAFETY: `D3D12CreateDevice` succeeded and returned an owned `T` pointer.
    let dev = unsafe { ComPtr::<T>::from_raw(dev) }.unwrap();
    (factory, dev)
}
