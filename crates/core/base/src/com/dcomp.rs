//! Typed DirectComposition COM interface wrappers built on [`crate::com::ComPtr`].

use windows_sys::Win32::Foundation::HWND;

use super::dxgi::IDXGISwapChain1;
use super::{ComIid, ComInterface, ComPtr, Guid};

const E_POINTER: i32 = 0x8000_4003_u32 as i32;

/// `IDCompositionDevice` COM interface marker.
pub struct IDCompositionDevice;
/// `IDCompositionTarget` COM interface marker.
pub struct IDCompositionTarget;
/// `IDCompositionVisual` COM interface marker.
pub struct IDCompositionVisual;

// SAFETY: `IDCompositionDevice` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDCompositionDevice {}
// SAFETY: `IDCompositionTarget` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDCompositionTarget {}
// SAFETY: `IDCompositionVisual` is a Windows COM interface whose vtable inherits from `IUnknown`.
unsafe impl ComInterface for IDCompositionVisual {}

// SAFETY: Matches the documented Windows COM IID for `IDCompositionDevice`.
unsafe impl ComIid for IDCompositionDevice {
    const IID: Guid = Guid(
        0xc37ea93a,
        0xe7aa,
        0x450d,
        [0xb1, 0x6f, 0x97, 0x46, 0xcb, 0x04, 0x07, 0xf3],
    );
}

impl ComPtr<IDCompositionDevice> {
    /// `IDCompositionDevice::Commit` (slot 3).
    #[inline]
    pub fn commit(&self) -> i32 {
        // SAFETY: `self.ptr` is a valid `IDCompositionDevice` whose vtable slot 3 is `Commit`.
        unsafe {
            let f: unsafe extern "system" fn(usize) -> i32 =
                std::mem::transmute(self.vtable_slot(3));
            f(self.as_raw())
        }
    }

    /// `IDCompositionDevice::WaitForCommitCompletion` (slot 4).
    #[inline]
    pub fn wait_for_commit_completion(&self) -> i32 {
        // SAFETY: `self.ptr` is a valid `IDCompositionDevice` whose vtable slot 4 is
        // `WaitForCommitCompletion`.
        unsafe {
            let f: unsafe extern "system" fn(usize) -> i32 =
                std::mem::transmute(self.vtable_slot(4));
            f(self.as_raw())
        }
    }

    /// `IDCompositionDevice::CreateTargetForHwnd` (slot 6).
    #[inline]
    #[expect(
        clippy::not_unsafe_ptr_arg_deref,
        reason = "HWND is an opaque Win32 handle, not a dereferenced pointer"
    )]
    pub fn create_target_for_hwnd(
        &self,
        hwnd: HWND,
        topmost: bool,
    ) -> Result<ComPtr<IDCompositionTarget>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `IDCompositionDevice` whose vtable slot 6 is
        // `CreateTargetForHwnd`, and `out` is a valid out-pointer.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, HWND, i32, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(6));
            f(self.as_raw(), hwnd, i32::from(topmost), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success (`hr >= 0`), `CreateTargetForHwnd` writes an owned target pointer.
        unsafe { ComPtr::from_raw(out) }.ok_or(E_POINTER)
    }

    /// `IDCompositionDevice::CreateVisual` (slot 7).
    #[inline]
    pub fn create_visual(&self) -> Result<ComPtr<IDCompositionVisual>, i32> {
        let mut out = 0usize;
        // SAFETY: `self.ptr` is a valid `IDCompositionDevice` whose vtable slot 7 is
        // `CreateVisual`, and `out` is a valid out-pointer.
        let hr = unsafe {
            let f: unsafe extern "system" fn(usize, *mut usize) -> i32 =
                std::mem::transmute(self.vtable_slot(7));
            f(self.as_raw(), &mut out)
        };
        if hr < 0 {
            return Err(hr);
        }
        // SAFETY: On success (`hr >= 0`), `CreateVisual` writes an owned visual pointer.
        unsafe { ComPtr::from_raw(out) }.ok_or(E_POINTER)
    }
}

impl ComPtr<IDCompositionTarget> {
    /// `IDCompositionTarget::SetRoot` (slot 3).
    #[inline]
    pub fn set_root(&self, visual: Option<&ComPtr<IDCompositionVisual>>) -> i32 {
        let raw = visual.map_or(0, ComPtr::as_raw);
        // SAFETY: `self.ptr` is a valid `IDCompositionTarget` whose vtable slot 3 is `SetRoot`;
        // `raw` is either null or a live `IDCompositionVisual` pointer.
        unsafe {
            let f: unsafe extern "system" fn(usize, usize) -> i32 =
                std::mem::transmute(self.vtable_slot(3));
            f(self.as_raw(), raw)
        }
    }
}

impl ComPtr<IDCompositionVisual> {
    /// `IDCompositionVisual::SetContent` (slot 15).
    #[inline]
    pub fn set_content(&self, content: Option<&ComPtr<IDXGISwapChain1>>) -> i32 {
        let raw = content.map_or(0, ComPtr::as_raw);
        // SAFETY: `self.ptr` is a valid `IDCompositionVisual` whose vtable slot 15 is `SetContent`;
        // `raw` is either null or a live `IDXGISwapChain1` pointer.
        unsafe {
            let f: unsafe extern "system" fn(usize, usize) -> i32 =
                std::mem::transmute(self.vtable_slot(15));
            f(self.as_raw(), raw)
        }
    }
}
