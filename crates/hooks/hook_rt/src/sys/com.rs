//! The little of COM the layers need: GUIDs, typed non-owning COM object handles,
//! and calls through an object's vtable.

use std::num::NonZeroUsize;

/// Non-owning, non-null typed wrapper around a raw COM object pointer.
///
/// Prevents accidentally transposing a COM object pointer and a vtable slot index in
/// vtable helpers without imposing owning `AddRef`/`Release` semantics (for owning
/// RAII smart pointers, use `peerparty_base::com::ComPtr<T>`).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ComObject(NonZeroUsize);

impl ComObject {
    /// Wraps a raw COM object address, returning `None` if `addr == 0`.
    #[inline]
    pub const fn new(addr: usize) -> Option<Self> {
        match NonZeroUsize::new(addr) {
            Some(nz) => Some(Self(nz)),
            None => None,
        }
    }

    /// Returns the raw non-zero COM object address.
    #[inline]
    pub const fn get(self) -> usize {
        self.0.get()
    }

    /// Calls `IUnknown::Release` (vtable slot 2) on this COM object.
    ///
    /// # Safety
    /// `self` must refer to a live `IUnknown`-derived COM object valid to release.
    #[inline]
    pub unsafe fn release(self) {
        vcall!(self.get(), 2, fn() -> u32);
    }

    /// Resolves the `(effective_obj, target_fn)` pair to **hook** at `slot_idx` of this
    /// COM object's vtable, unwrapping thin slot-forwarding thunks (up to 8 layers) on
    /// Windows. Returns `None` if the vtable slot cannot be read.
    #[inline]
    pub fn resolve_hook_target(self, slot_idx: usize) -> Option<(Self, usize)> {
        let (eff, target) = resolve_hook_target_raw(self.get(), slot_idx);
        let eff_obj = Self::new(eff)?;
        (target != 0).then_some((eff_obj, target))
    }

    /// Resolves the target function address to **hook** at `slot_idx` of this COM
    /// object's vtable, unwrapping thin slot-forwarding thunks on Windows.
    #[inline]
    pub fn resolve_hook_slot(self, slot_idx: usize) -> usize {
        self.resolve_hook_target(slot_idx)
            .map_or(0, |(_, target)| target)
    }
}

pub use peerparty_core::com::{Guid, IID_UNKNOWN, vcall};

/// IUnknown::Release, for a pointer that may be null.
///
/// # Safety
/// If non-zero, `obj` must refer to a live `IUnknown`-derived COM object valid to release.
pub unsafe fn release(obj: usize) {
    if let Some(com) = ComObject::new(obj) {
        // SAFETY: Caller guarantees non-zero `obj` is a live COM object valid to release.
        unsafe { com.release() };
    }
}

/// Parsed metadata for a thin COM slot-forwarding thunk (typically emitted by
/// third-party overlay wrappers that forward un-overridden vtable slots to an
/// underlying COM object).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForwardingThunk {
    /// Byte offset inside the outer wrapper object holding the inner COM pointer.
    pub inner_offset: usize,
    /// Vtable slot index (not byte offset) targeted on the inner COM object.
    pub target_slot: usize,
}

/// Parses an x86_64 COM slot-forwarding thunk:
/// - `48 8b 09` (`mov rcx, [rcx]`), `48 8b 49 <i8>` (`mov rcx, [rcx + disp8]`), or
///   `48 8b 89 <i32>` (`mov rcx, [rcx + disp32]`)
/// - `48 8b 01` (`mov rax, [rcx]`)
/// - optional `48` (REX.W) + `ff 20` (`jmp [rax]`), `ff 60 <i8>` (`jmp [rax + disp8]`), or
///   `ff a0 <i32>` (`jmp [rax + disp32]`).
///
/// Never matches `call` instructions (`ff 10`/`ff 50`/`ff 90`), negative displacements, or
/// unaligned slot byte offsets.
pub fn parse_com_forwarding_thunk_x64(code: &[u8]) -> Option<ForwardingThunk> {
    let (inner_offset, mut i) = match code {
        [0x48, 0x8b, 0x09, ..] => (0usize, 3usize),
        [0x48, 0x8b, 0x49, disp, ..] => (usize::try_from(*disp as i8).ok()?, 4usize),
        [0x48, 0x8b, 0x89, b0, b1, b2, b3, ..] => (
            usize::try_from(i32::from_le_bytes([*b0, *b1, *b2, *b3])).ok()?,
            7usize,
        ),
        _ => return None,
    };
    if code.get(i..i + 3) != Some(&[0x48, 0x8b, 0x01]) {
        return None;
    }
    i += 3;
    if code.get(i) == Some(&0x48) {
        i += 1;
    }
    let slot_off = match code.get(i..)? {
        [0xff, 0x20, ..] => 0usize,
        [0xff, 0x60, disp, ..] => usize::try_from(*disp as i8).ok()?,
        [0xff, 0xa0, b0, b1, b2, b3, ..] => {
            usize::try_from(i32::from_le_bytes([*b0, *b1, *b2, *b3])).ok()?
        }
        _ => return None,
    };
    if slot_off % 8 != 0 {
        return None;
    }
    Some(ForwardingThunk {
        inner_offset,
        target_slot: slot_off / 8,
    })
}

/// Parses an x86 (32-bit stdcall) COM slot-forwarding thunk:
/// - `8b 44 24 04` (`mov eax, [esp + 4]`)
/// - `8b 00` (`mov eax, [eax]`), `8b 40 <i8>` (`mov eax, [eax + disp8]`), or
///   `8b 80 <i32>` (`mov eax, [eax + disp32]`)
/// - `89 44 24 04` (`mov [esp + 4], eax`)
/// - `8b 00` (`mov eax, [eax]`)
/// - `ff 20` (`jmp [eax]`), `ff 60 <i8>` (`jmp [eax + disp8]`), or
///   `ff a0 <i32>` (`jmp [eax + disp32]`).
///
/// Never matches `call` instructions (`ff 10`/`ff 50`/`ff 90`), negative displacements, or
/// unaligned slot byte offsets.
pub fn parse_com_forwarding_thunk_x86(code: &[u8]) -> Option<ForwardingThunk> {
    if code.get(0..4) != Some(&[0x8b, 0x44, 0x24, 0x04]) {
        return None;
    }
    let (inner_offset, mut i) = match code.get(4..)? {
        [0x8b, 0x00, ..] => (0usize, 6usize),
        [0x8b, 0x40, disp, ..] => (usize::try_from(*disp as i8).ok()?, 7usize),
        [0x8b, 0x80, b0, b1, b2, b3, ..] => (
            usize::try_from(i32::from_le_bytes([*b0, *b1, *b2, *b3])).ok()?,
            10usize,
        ),
        _ => return None,
    };
    if code.get(i..i + 6) != Some(&[0x89, 0x44, 0x24, 0x04, 0x8b, 0x00]) {
        return None;
    }
    i += 6;
    let slot_off = match code.get(i..)? {
        [0xff, 0x20, ..] => 0usize,
        [0xff, 0x60, disp, ..] => usize::try_from(*disp as i8).ok()?,
        [0xff, 0xa0, b0, b1, b2, b3, ..] => {
            usize::try_from(i32::from_le_bytes([*b0, *b1, *b2, *b3])).ok()?
        }
        _ => return None,
    };
    if slot_off % 4 != 0 {
        return None;
    }
    Some(ForwardingThunk {
        inner_offset,
        target_slot: slot_off / 4,
    })
}

/// Parses a COM slot-forwarding thunk for the current target architecture.
pub fn parse_com_forwarding_thunk(code: &[u8]) -> Option<ForwardingThunk> {
    #[cfg(target_arch = "x86")]
    {
        parse_com_forwarding_thunk_x86(code)
    }
    #[cfg(not(target_arch = "x86"))]
    {
        parse_com_forwarding_thunk_x64(code)
    }
}

/// Resolves the `(effective_obj, target_fn)` pair to **hook** at `slot_idx` of `obj`'s
/// COM vtable, unwrapping thin generic slot-forwarding thunks (up to 8 layers) emitted by
/// overlay wrappers so detours land on the underlying implementation and callers that invoke
/// the trampoline directly pass the matching `this` pointer.
///
/// Use this strictly for hook installation / trampoline calls; keep direct vtable slot
/// reads for `com_call!` invocations so calls still traverse the live object's vtable.
#[cfg(windows)]
fn resolve_hook_target_raw(obj: usize, slot_idx: usize) -> (usize, usize) {
    const MAX_DEPTH: usize = 8;
    const MAX_THUNK_LEN: usize = 24;

    fn read_ptr(addr: usize) -> Option<usize> {
        if !crate::sys::win::readable(addr, std::mem::size_of::<usize>()) {
            return None;
        }
        // SAFETY: `readable` verified all pointer bytes are committed, non-guard, and readable.
        // Callers reading module-backed memory (such as vtable slots) pin the owning module via
        // `pin_module_at` beforehand; for heap/COM object memory, the caller guarantees `obj`
        // remains live for the duration of `resolve_hook_target`.
        Some(unsafe { std::ptr::with_exposed_provenance::<usize>(addr).read_unaligned() })
    }

    fn read_vtable_slot(obj: usize, slot_idx: usize) -> Option<usize> {
        let vtbl = read_ptr(obj)?;
        let off = slot_idx.checked_mul(std::mem::size_of::<usize>())?;
        let entry = vtbl.checked_add(off)?;
        // Pin the module backing the vtable (when module-owned and outside the loader lock)
        // so a concurrent `FreeLibrary` cannot unmap it between `VirtualQuery` and the read.
        let _vtbl_pin = crate::sys::win::pin_module_at(entry);
        read_ptr(entry)
    }

    if obj == 0 {
        return (0, 0);
    }
    let Some(mut cur_fn) = read_vtable_slot(obj, slot_idx) else {
        return (0, 0);
    };
    let mut cur_obj = obj;
    for _ in 0..MAX_DEPTH {
        if cur_fn == 0 {
            break;
        }
        // Pin the module holding `cur_fn` (when module-owned and outside the loader lock)
        // before probing and slicing its entry bytes, narrowing the `VirtualQuery`-then-read
        // TOCTOU window against concurrent unloads.
        let _code_pin = crate::sys::win::pin_module_at(cur_fn);
        if !crate::sys::win::executable(cur_fn) {
            break;
        }
        let Some(end) = crate::sys::win::readable_end(cur_fn) else {
            break;
        };
        let len = end.saturating_sub(cur_fn).min(MAX_THUNK_LEN);
        if len < 6 {
            break;
        }
        // SAFETY: `readable_end` verified `len` bytes from `cur_fn` lie in a committed readable
        // region, and `_code_pin` keeps the owning module mapped (when module-backed and
        // outside the loader lock). Callers outside a thread-freeze still rely on non-module
        // thunk pages not being concurrently freed via `VirtualFree`.
        let code = unsafe {
            std::slice::from_raw_parts(std::ptr::with_exposed_provenance::<u8>(cur_fn), len)
        };
        let Some(thunk) = parse_com_forwarding_thunk(code) else {
            break;
        };
        let Some(inner_field) = cur_obj.checked_add(thunk.inner_offset) else {
            break;
        };
        let Some(inner) = read_ptr(inner_field) else {
            break;
        };
        if inner == 0 || inner == cur_obj {
            break;
        }
        let Some(next_fn) = read_vtable_slot(inner, thunk.target_slot) else {
            break;
        };
        if next_fn == 0 {
            break;
        }
        cur_obj = inner;
        cur_fn = next_fn;
    }
    (cur_obj, cur_fn)
}

#[cfg(not(windows))]
fn resolve_hook_target_raw(obj: usize, slot_idx: usize) -> (usize, usize) {
    if obj == 0 {
        return (0, 0);
    }
    let obj_ptr = std::ptr::with_exposed_provenance::<*const usize>(obj);
    // SAFETY: Caller supplies a valid COM object pointer `obj`.
    let vtbl = unsafe { *obj_ptr };
    if vtbl.is_null() {
        return (0, 0);
    }
    // SAFETY: Non-null `vtbl` has length > `slot_idx` per caller contract.
    (obj, unsafe { *vtbl.add(slot_idx) })
}

/// Resolves the `(effective_obj, target_fn)` pair to **hook** at `slot_idx` of `obj`'s
/// COM vtable, unwrapping thin generic slot-forwarding thunks (up to 8 layers) on Windows.
/// Prefer [`ComObject::resolve_hook_target`] in new code to avoid transposing arguments.
///
/// # Safety
/// If non-zero, `obj` must point to a valid COM object whose vtable contains at least
/// `slot_idx + 1` initialized entries (on Windows, memory probing guards reads, while on
/// non-Windows targets the pointer is dereferenced directly).
pub unsafe fn resolve_hook_target(obj: usize, slot_idx: usize) -> (usize, usize) {
    ComObject::new(obj)
        .and_then(|c| c.resolve_hook_target(slot_idx))
        .map_or((0, 0), |(eff, target)| (eff.get(), target))
}

/// Resolves the target function address to **hook** at `slot_idx` of `obj`'s COM vtable,
/// unwrapping thin generic slot-forwarding thunks (up to 8 layers) emitted by overlay
/// wrappers so detours land on the underlying implementation instead of a shared thunk.
///
/// Use this strictly for hook installation; keep direct vtable slot reads for `com_call!`
/// invocations so calls still traverse the live object's vtable.
/// Prefer [`ComObject::resolve_hook_slot`] in new code to avoid transposing arguments.
///
/// # Safety
/// If non-zero, `obj` must point to a valid COM object whose vtable contains at least
/// `slot_idx + 1` initialized entries (on Windows, memory probing guards reads, while on
/// non-Windows targets the pointer is dereferenced directly).
pub unsafe fn resolve_hook_slot(obj: usize, slot_idx: usize) -> usize {
    ComObject::new(obj).map_or(0, |c| c.resolve_hook_slot(slot_idx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_x64_forwarding_thunks() {
        // disp=0 (`mov rcx, [rcx]`), jmp [rax]
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[0x48, 0x8b, 0x09, 0x48, 0x8b, 0x01, 0xff, 0x20]),
            Some(ForwardingThunk {
                inner_offset: 0,
                target_slot: 0,
            })
        );
        // disp=0, REX.W jmp [rax]
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[0x48, 0x8b, 0x09, 0x48, 0x8b, 0x01, 0x48, 0xff, 0x20]),
            Some(ForwardingThunk {
                inner_offset: 0,
                target_slot: 0,
            })
        );
        // disp8=0x08, jmp [rax + 0x28] (slot 5)
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[
                0x48, 0x8b, 0x49, 0x08, 0x48, 0x8b, 0x01, 0xff, 0x60, 0x28
            ]),
            Some(ForwardingThunk {
                inner_offset: 8,
                target_slot: 5,
            })
        );
        // disp8=0x10, REX.W jmp [rax + 0x28] (slot 5)
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[
                0x48, 0x8b, 0x49, 0x10, 0x48, 0x8b, 0x01, 0x48, 0xff, 0x60, 0x28
            ]),
            Some(ForwardingThunk {
                inner_offset: 16,
                target_slot: 5,
            })
        );
        // disp32=0x120, jmp [rax + 0x88] (slot 17)
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[
                0x48, 0x8b, 0x89, 0x20, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x01, 0xff, 0xa0, 0x88, 0x00,
                0x00, 0x00
            ]),
            Some(ForwardingThunk {
                inner_offset: 0x120,
                target_slot: 17,
            })
        );
        // disp32=0x120, REX.W jmp [rax + 0x3c8] (slot 121)
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[
                0x48, 0x8b, 0x89, 0x20, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x01, 0x48, 0xff, 0xa0, 0xc8,
                0x03, 0x00, 0x00
            ]),
            Some(ForwardingThunk {
                inner_offset: 0x120,
                target_slot: 121,
            })
        );
    }

    #[test]
    fn rejects_invalid_x64_thunks() {
        // `call [rax]` / `call [rax+disp8]` / `call [rax+disp32]` must never match.
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[0x48, 0x8b, 0x09, 0x48, 0x8b, 0x01, 0xff, 0x10]),
            None
        );
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[
                0x48, 0x8b, 0x49, 0x08, 0x48, 0x8b, 0x01, 0xff, 0x50, 0x20
            ]),
            None
        );
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[
                0x48, 0x8b, 0x49, 0x08, 0x48, 0x8b, 0x01, 0xff, 0x90, 0x28, 0x00, 0x00, 0x00
            ]),
            None
        );
        // Unaligned slot offset (0x24 % 8 != 0).
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[
                0x48, 0x8b, 0x49, 0x08, 0x48, 0x8b, 0x01, 0xff, 0x60, 0x24
            ]),
            None
        );
        // Negative inner offset (-8).
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[
                0x48, 0x8b, 0x49, 0xf8, 0x48, 0x8b, 0x01, 0xff, 0x60, 0x28
            ]),
            None
        );
        // Negative slot offset (-8).
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[
                0x48, 0x8b, 0x49, 0x08, 0x48, 0x8b, 0x01, 0xff, 0x60, 0xf8
            ]),
            None
        );
        // Negative disp32 inner offset (-16).
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[
                0x48, 0x8b, 0x89, 0xf0, 0xff, 0xff, 0xff, 0x48, 0x8b, 0x01, 0xff, 0x20
            ]),
            None
        );
        // Regular function prologue (`mov [rsp+8], rbx; push rdi; sub rsp, 0x20`).
        assert_eq!(
            parse_com_forwarding_thunk_x64(&[
                0x48, 0x89, 0x5c, 0x24, 0x08, 0x57, 0x48, 0x83, 0xec, 0x20
            ]),
            None
        );
    }

    #[test]
    fn parses_x86_forwarding_thunks() {
        // disp=0, jmp [eax]
        assert_eq!(
            parse_com_forwarding_thunk_x86(&[
                0x8b, 0x44, 0x24, 0x04, 0x8b, 0x00, 0x89, 0x44, 0x24, 0x04, 0x8b, 0x00, 0xff, 0x20
            ]),
            Some(ForwardingThunk {
                inner_offset: 0,
                target_slot: 0,
            })
        );
        // disp8=4, jmp [eax + 0x14] (slot 5)
        assert_eq!(
            parse_com_forwarding_thunk_x86(&[
                0x8b, 0x44, 0x24, 0x04, 0x8b, 0x40, 0x04, 0x89, 0x44, 0x24, 0x04, 0x8b, 0x00, 0xff,
                0x60, 0x14
            ]),
            Some(ForwardingThunk {
                inner_offset: 4,
                target_slot: 5,
            })
        );
        // disp32=0x90, jmp [eax + 0x1e4] (slot 121)
        assert_eq!(
            parse_com_forwarding_thunk_x86(&[
                0x8b, 0x44, 0x24, 0x04, 0x8b, 0x80, 0x90, 0x00, 0x00, 0x00, 0x89, 0x44, 0x24, 0x04,
                0x8b, 0x00, 0xff, 0xa0, 0xe4, 0x01, 0x00, 0x00
            ]),
            Some(ForwardingThunk {
                inner_offset: 0x90,
                target_slot: 121,
            })
        );
        // Reject call [eax+0x14] and unaligned slot offset.
        assert_eq!(
            parse_com_forwarding_thunk_x86(&[
                0x8b, 0x44, 0x24, 0x04, 0x8b, 0x40, 0x04, 0x89, 0x44, 0x24, 0x04, 0x8b, 0x00, 0xff,
                0x50, 0x14
            ]),
            None
        );
        assert_eq!(
            parse_com_forwarding_thunk_x86(&[
                0x8b, 0x44, 0x24, 0x04, 0x8b, 0x40, 0x04, 0x89, 0x44, 0x24, 0x04, 0x8b, 0x00, 0xff,
                0x60, 0x12
            ]),
            None
        );
    }

    #[test]
    fn com_object_layout_and_null_handling() {
        assert_eq!(
            std::mem::size_of::<ComObject>(),
            std::mem::size_of::<usize>()
        );
        assert_eq!(
            std::mem::size_of::<Option<ComObject>>(),
            std::mem::size_of::<usize>()
        );
        assert_eq!(ComObject::new(0), None);
        let obj = ComObject::new(0x1000).expect("non-zero address");
        assert_eq!(obj.get(), 0x1000);
        // SAFETY: `obj == 0` returns immediately without dereferencing.
        assert_eq!(unsafe { resolve_hook_target(0, 2) }, (0, 0));
        // SAFETY: `obj == 0` returns immediately without dereferencing.
        assert_eq!(unsafe { resolve_hook_slot(0, 2) }, 0);
    }

    #[cfg(all(windows, target_arch = "x86_64"))]
    #[test]
    fn resolve_hook_slot_unwraps_single_and_multi_layer_x64_thunks() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        #[repr(C)]
        struct Wrapper {
            vtbl: *const usize,
            inner: usize,
        }

        extern "system" fn real_target() {}

        // SAFETY: Allocates one executable page for synthetic forwarding thunks; freed before return.
        let code_mem = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as *mut u8;
        assert!(!code_mem.is_null());

        let thunk_slot5: [u8; 10] = [0x48, 0x8b, 0x49, 0x08, 0x48, 0x8b, 0x01, 0xff, 0x60, 0x28];
        // SAFETY: `code_mem` points to a 4096-byte writable executable allocation.
        unsafe {
            std::ptr::copy_nonoverlapping(thunk_slot5.as_ptr(), code_mem, thunk_slot5.len());
        }

        let mut inner_vtbl = [0usize; 8];
        inner_vtbl[5] = real_target as *const () as usize;
        let inner = Wrapper {
            vtbl: inner_vtbl.as_ptr(),
            inner: 0,
        };

        let mut middle_vtbl = [0usize; 8];
        middle_vtbl[5] = code_mem as usize;
        let middle = Wrapper {
            vtbl: middle_vtbl.as_ptr(),
            inner: (&raw const inner) as usize,
        };

        let mut outer_vtbl = [0usize; 8];
        outer_vtbl[5] = code_mem as usize;
        let outer = Wrapper {
            vtbl: outer_vtbl.as_ptr(),
            inner: (&raw const middle) as usize,
        };

        let inner_addr = (&raw const inner) as usize;
        let expected = real_target as *const () as usize;
        // SAFETY: `inner`, `middle`, and `outer` are live stack wrappers with 8-slot vtables
        // and the thunk page allocated above remains mapped for the duration of these assertions.
        unsafe {
            assert_eq!(resolve_hook_target(inner_addr, 5), (inner_addr, expected));
            assert_eq!(
                resolve_hook_target((&raw const middle) as usize, 5),
                (inner_addr, expected)
            );
            assert_eq!(
                resolve_hook_target((&raw const outer) as usize, 5),
                (inner_addr, expected)
            );
            assert_eq!(resolve_hook_target(0, 5), (0, 0));
            assert_eq!(resolve_hook_slot(inner_addr, 5), expected);
            assert_eq!(resolve_hook_slot((&raw const middle) as usize, 5), expected);
            assert_eq!(resolve_hook_slot((&raw const outer) as usize, 5), expected);
            assert_eq!(resolve_hook_slot(0, 5), 0);
        }

        // SAFETY: Releases the page allocated by `VirtualAlloc` above.
        unsafe {
            VirtualFree(code_mem.cast(), 0, MEM_RELEASE);
        }
    }
}
