//! C++ stand-in objects, as Steam's and Galaxy's front ends hand them to a game: a vtable
//! of PeerParty's methods for the slots it answers and, for every other slot, a stub
//! that swaps in the real object and jumps to the real method, whatever its signature.
//!
//! A stand-in starts `#[repr(C)] { vtable: *const usize, real: usize, .. }`: the stubs
//! read the real object at `this + pointer size`.
//!
//! On x86 C++ methods are `thiscall` (`this` in ecx, callee pops); on x64 they're the
//! ordinary convention (`vmethod!` picks).

use std::sync::OnceLock;

/// Defines a C++ virtual method for a stand-in vtable.
#[macro_export]
macro_rules! vmethod {
    (@arm cfg($cfg:meta), $(#[$m:meta])* $vis:vis extern $abi:tt fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $out:ty)?, inner_ret: [$($ir:ty)?], fallback: $fallback:expr, cast: [$($cast:tt)*], $body:block) => {
        $(#[$m])*
        #[cfg($cfg)]
        #[allow(
            clippy::allow_attributes,
            clippy::too_many_arguments,
            reason = "stand-in vtable method signature must match the C++ ABI"
        )]
        $vis unsafe extern $abi fn $name($($a: $t),*) $(-> $out)? {
            #[inline(always)]
            unsafe fn inner($($a: $t),*) $(-> $ir)? $body
            $crate::sys::ffi::catch_ffi($fallback, || {
                // SAFETY: Outer `unsafe extern` entry point transfers ABI invariants to `inner`.
                unsafe { inner($($a),*) $($cast)* }
            })
        }
    };
    // A `bool` return only defines al, in Rust as in MSVC, and the rest of eax/rax is
    // whatever the method left there. A game may still test the whole register (its
    // compiler widened the result, or it declared the method `BOOL`), and then reads
    // false as true; so a `bool` method returns 0 or 1 in the full register.
    ($(#[$m:meta])* $vis:vis fn $name:ident($($a:ident: $t:ty),* $(,)?) -> bool $body:block) => {
        $crate::vmethod!(@arm cfg(target_arch = "x86"), $(#[$m])* $vis extern "thiscall" fn $name($($a: $t),*) -> usize, inner_ret: [bool], fallback: 0usize, cast: [as usize], $body);
        $crate::vmethod!(@arm cfg(not(target_arch = "x86")), $(#[$m])* $vis extern "C" fn $name($($a: $t),*) -> usize, inner_ret: [bool], fallback: 0usize, cast: [as usize], $body);
    };
    ($(#[$m:meta])* $vis:vis fn $name:ident($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)? $body:block) => {
        $crate::vmethod!(@arm cfg(target_arch = "x86"), $(#[$m])* $vis extern "thiscall" fn $name($($a: $t),*) $(-> $r)?, inner_ret: [$($r)?], fallback: $crate::sys::ffi::FfiDefault::ffi_default(), cast: [], $body);
        $crate::vmethod!(@arm cfg(not(target_arch = "x86")), $(#[$m])* $vis extern "C" fn $name($($a: $t),*) $(-> $r)?, inner_ret: [$($r)?], fallback: $crate::sys::ffi::FfiDefault::ffi_default(), cast: [], $body);
    };
}
pub use crate::vmethod;

/// A layout's method names in vtable order. The generated tables (steam/vt.rs,
/// galaxy/vt.rs) keep each name once in a pool and a layout as indices into it: a table
/// of `&str`s costs 16 bytes a slot on x64 and a relocation each on x86.
#[derive(Clone, Copy)]
pub struct Names {
    pool: &'static [&'static str],
    ix: &'static [u16],
}

impl Names {
    /// Creates a vtable name view backed by a shared string `pool` and slot index slice `ix`.
    pub const fn new(pool: &'static [&'static str], ix: &'static [u16]) -> Self {
        Names { pool, ix }
    }

    /// Returns the number of slots in this layout.
    pub fn len(self) -> usize {
        self.ix.len()
    }

    /// Returns whether this layout has no slots.
    pub fn is_empty(self) -> bool {
        self.ix.is_empty()
    }

    /// Returns the method name at slot `i`, if in bounds.
    pub fn get(self, i: usize) -> Option<&'static &'static str> {
        self.pool.get(*self.ix.get(i)? as usize)
    }

    /// Iterates over method names in vtable slot order.
    pub fn iter(self) -> NamesIter {
        self.into_iter()
    }

    /// Returns whether this layout contains a slot named `name`.
    pub fn contains(self, name: &str) -> bool {
        self.iter().any(|n| *n == name)
    }
}

/// Iterator over method names in a [`Names`] vtable layout.
pub type NamesIter = std::iter::Map<
    std::iter::Zip<std::slice::Iter<'static, u16>, std::iter::Repeat<&'static [&'static str]>>,
    fn((&'static u16, &'static [&'static str])) -> &'static &'static str,
>;

impl IntoIterator for Names {
    type Item = &'static &'static str;
    type IntoIter = NamesIter;

    fn into_iter(self) -> NamesIter {
        self.ix
            .iter()
            .zip(std::iter::repeat(self.pool))
            .map(|(&i, pool)| pool.get(i as usize).unwrap_or(&""))
    }
}

impl PartialEq for Names {
    fn eq(&self, other: &Names) -> bool {
        self.iter().eq(other.iter())
    }
}

impl std::fmt::Debug for Names {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// The most slots a stand-in's vtable forwards.
pub const MAX_SLOTS: usize = 128;
const STUB: usize = 16;

/// A block of `n` executable stubs of `each` bytes, `code(i)` in the ith (the rest of
/// each is int3). 0 when the memory can't be had.
///
/// # Safety
/// Each `code(i)` is no longer than `each`, and is code that's safe to run.
pub unsafe fn exec_block(n: usize, each: usize, code: impl Fn(usize) -> Vec<u8>) -> usize {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc,
            VirtualFree, VirtualProtect,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let Some(size) = n.checked_mul(each).filter(|&s| s > 0) else {
            return 0;
        };
        // SAFETY: Allocates `size` bytes of RW pages; checked non-null below and freed on failure.
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                size,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        } as *mut u8;
        if p.is_null() {
            return 0;
        }
        for i in 0..n {
            let c = code(i);
            if c.len() > each {
                // SAFETY: `p` is a live allocation returned by `VirtualAlloc` above.
                unsafe { VirtualFree(p.cast(), 0, MEM_RELEASE) };
                return 0;
            }
            // SAFETY: `i * each + each <= size` and `c.len() <= each` (checked above).
            unsafe {
                std::ptr::write_bytes(p.add(i * each), 0xCC, each);
                std::ptr::copy_nonoverlapping(c.as_ptr(), p.add(i * each), c.len());
            }
        }
        let mut old = 0;
        // SAFETY: `p` covers `size` committed bytes allocated above.
        let protected = unsafe { VirtualProtect(p.cast(), size, PAGE_EXECUTE_READ, &mut old) };
        if protected == 0 {
            // SAFETY: `p` is a live allocation returned by `VirtualAlloc` above.
            unsafe { VirtualFree(p.cast(), 0, MEM_RELEASE) };
            return 0;
        }
        // SAFETY: `p` covers `size` committed executable bytes in the current process;
        // flush the instruction cache so CPUs observe the freshly written stub bytes.
        unsafe {
            let _ = FlushInstructionCache(GetCurrentProcess(), p.cast(), size);
        }
        p as usize
    }
    #[cfg(not(windows))]
    {
        let _ = (n, each, code);
        0
    }
}

/// Diagnostic threshold for distinct `Note` callbacks retaining process-lifetime
/// executable stub pages (`MAX_SLOTS * NOTE_STUB` = 16 KiB each). Real games register
/// a small fixed set of static callbacks (typically 1–2); exceeding this likely indicates
/// a caller passing dynamically generated or uncached callbacks.
const NOTE_BLOCKS_WARN_THRESHOLD: usize = 64;

/// Consolidated executable stub allocations for vtable forwarding and noting stubs.
///
/// Retention bound:
/// - Executable pages in `forward_base` and `note_blocks` are intentionally retained for
///   the lifetime of the process because live vtable slots may hold pointers into them
///   across threads with no teardown point. Distinct `Note` callbacks are deduplicated by
///   function pointer, so real processes normally allocate 1–2 `note_blocks` entries
///   (`MAX_SLOTS * NOTE_STUB` bytes each); exceeding [`NOTE_BLOCKS_WARN_THRESHOLD`] emits a
///   one-time diagnostic warning.
///
/// Lock discipline:
/// - `forward_base` is a write-once `OnceLock` populated on first stub request.
/// - `note_blocks` is a leaf mutex guarding per-callback executable stub pages; never
///   acquire other subsystem locks while holding it.
struct VtableState {
    forward_base: OnceLock<usize>,
    note_blocks: peerparty_core::sync::Mutex<Vec<(usize, usize)>>,
}

impl VtableState {
    const fn new() -> Self {
        Self {
            forward_base: OnceLock::new(),
            note_blocks: peerparty_core::sync::Mutex::new(Vec::new()),
        }
    }
}

static STATE: VtableState = VtableState::new();

/// Every slot's forwarding stub, in one executable block.
fn stubs() -> Option<usize> {
    let base = *STATE.forward_base.get_or_init(|| {
        // SAFETY: Each emitted forwarding stub is 11-13 bytes (`<= STUB`) and jumps to the
        // real object's matching vtable slot.
        unsafe {
            exec_block(MAX_SLOTS, STUB, |i| {
                let disp = ((i * size_of::<usize>()) as u32).to_le_bytes();
                #[cfg(target_arch = "x86_64")]
                // mov rcx,[rcx+8]; mov rax,[rcx]; jmp [rax+disp32]
                let code: Vec<u8> = [
                    &[0x48, 0x8B, 0x49, 0x08, 0x48, 0x8B, 0x01, 0xFF, 0xA0][..],
                    &disp,
                ]
                .concat();
                #[cfg(target_arch = "x86")]
                // mov ecx,[ecx+4]; mov eax,[ecx]; jmp [eax+disp32]
                let code: Vec<u8> =
                    [&[0x8B, 0x49, 0x04, 0x8B, 0x01, 0xFF, 0xA0][..], &disp].concat();
                code
            })
        }
    });
    (base != 0).then_some(base)
}

/// The stub that forwards vtable slot `i` to the object at `this + pointer size`.
#[cfg(any(test, feature = "test-util"))]
pub fn forward_stub(i: usize) -> Option<usize> {
    (i < MAX_SLOTS)
        .then(|| stubs().map(|b| b + i * STUB))
        .flatten()
}

/// A stand-in's vtable of `slots` entries, kept for the process's life: slot `i` is
/// `ours(i)` where that's Some, else the stub forwarding it to the real object. Also how
/// many slots are PeerParty's. None when it can't forward them all.
pub fn build(
    slots: usize,
    ours: impl FnMut(usize) -> Option<usize>,
) -> Option<(*const usize, usize)> {
    let (vt, count) = build_noted(slots, ours, None)?;
    Some((vt.cast::<usize>(), count))
}

/// What a noting stub calls the first time the game calls a slot PeerParty forwards:
/// the stand-in and the slot. It runs through a trampoline guarded by
/// [`LastErrorGuard`](crate::sys::win::LastErrorGuard) before the real method, with the
/// method's own arguments kept aside and Win32 `GetLastError()` preserved across the call,
/// and must not unwind.
pub type Note = unsafe extern "C" fn(this: usize, slot: usize);

/// Leaks an owned vtable returned by [`build_noted_owned`] as `*const AtomicUsize` so
/// slot updates via [`forwarded_atomic`] encode interior-mutable provenance in the type
/// system without `cast_mut()`.
pub fn leak_atomic(table: Box<[usize]>) -> *const std::sync::atomic::AtomicUsize {
    let raw: *mut usize = Box::leak(table).as_mut_ptr();
    raw.cast::<std::sync::atomic::AtomicUsize>().cast_const()
}

/// `build`, with `note` (when given) told of the first call to each forwarded slot: those
/// slots start on a noting stub, which calls `note`, then goes on to the forwarding stub.
/// `note` puts the forwarding stub in the slot (`forwarded_atomic`), so every later call
/// costs nothing more than an unnoted one.
pub fn build_noted(
    slots: usize,
    ours: impl FnMut(usize) -> Option<usize>,
    note: Option<Note>,
) -> Option<(*const std::sync::atomic::AtomicUsize, usize)> {
    let (table, count) = build_noted_owned(slots, ours, note)?;
    Some((leak_atomic(table), count))
}

/// Like [`build_noted`], but returns the vtable as an owned `Box<[usize]>` so callers
/// that race to insert a proxy into a cache can drop the losing table instead of leaking it.
///
/// The returned slice must be leaked via [`Box::leak`] before any proxy referencing it is
/// exposed to other threads.
pub fn build_noted_owned(
    slots: usize,
    mut ours: impl FnMut(usize) -> Option<usize>,
    note: Option<Note>,
) -> Option<(Box<[usize]>, usize)> {
    if slots > MAX_SLOTS {
        return None;
    }
    let base = stubs()?;
    let noting = note.and_then(note_stubs);
    let mut count = 0;
    let table: Vec<usize> = (0..slots)
        .map(|i| match ours(i) {
            Some(f) => {
                count += 1;
                f
            }
            None => match noting {
                Some(n) => n + i * NOTE_STUB,
                None => base + i * STUB,
            },
        })
        .collect();
    Some((table.into_boxed_slice(), count))
}

/// Puts the plain forwarding stub in slot `i` of a stand-in vtable backed by leaked
/// [`AtomicUsize`](std::sync::atomic::AtomicUsize) storage (see [`leak_atomic`]).
///
/// # Safety
/// `vtable` must point to a leaked table with more than `i` initialized atomic slots.
pub unsafe fn forwarded_atomic(vtable: *const std::sync::atomic::AtomicUsize, i: usize) {
    let Some(base) = stubs() else { return };
    if i >= MAX_SLOTS || vtable.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `vtable` is a leaked `AtomicUsize` table with `> i` slots;
    // interior mutability is encoded directly in `*const AtomicUsize` (no `cast_mut()`).
    let slot = unsafe { &*vtable.add(i) };
    slot.store(base + i * STUB, std::sync::atomic::Ordering::Release);
}

const NOTE_STUB: usize = 128;

/// Every slot's noting stub for `note`, in one executable block per note (a game asks
/// for one; a test process may ask for more).
fn note_stubs(note: Note) -> Option<usize> {
    let base = stubs()?;
    let f = note as usize;
    let mut blocks = STATE.note_blocks.lock();
    if let Some(&(_, block)) = blocks.iter().find(|&&(n, _)| n == f) {
        return Some(block);
    }
    // SAFETY: `note_code` emits a valid register-preserving thunk shorter than `NOTE_STUB`.
    let block = unsafe { exec_block(MAX_SLOTS, NOTE_STUB, |i| note_code(i, f, base + i * STUB)) };
    if block == 0 {
        return None;
    }
    blocks.push((f, block));
    static NOTE_BLOCKS_WARNED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if blocks.len() > NOTE_BLOCKS_WARN_THRESHOLD
        && !NOTE_BLOCKS_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        eprintln!(
            "peerparty hook_rt: note_blocks retained {} executable stub blocks (threshold {NOTE_BLOCKS_WARN_THRESHOLD})",
            blocks.len()
        );
    }
    Some(block)
}

crate::sys::ffi::ffi_fn! {
    /// Invokes a vtable `Note` callback while preserving Win32 `GetLastError()` and
    /// preventing any unwind from escaping back through the noting stub.
    unsafe extern "C" fn note_trampoline(note: Note, this: usize, slot: usize) {
        let _err = crate::sys::win::LastErrorGuard::new();
        // SAFETY: `note_code` only emits calls with a valid `Note` pointer, stand-in
        // `this`, and slot index.
        unsafe { note(this, slot) };
    }
}

/// A noting stub: keeps the argument registers, calls `note(this, i)` through
/// [`note_trampoline`] (preserving Win32 `GetLastError()`), puts them back and jumps to
/// `forward` (slot `i`'s forwarding stub), so the real method sees the call as the game
/// made it.
fn note_code(i: usize, note: usize, forward: usize) -> Vec<u8> {
    let slot = (i as u32).to_le_bytes();
    let trampoline = note_trampoline as *const () as usize;
    #[cfg(target_arch = "x86_64")]
    {
        // On entry rsp is 8 past a 16-byte boundary; four pushes and 0x68 bring it to one
        // for the call: 32 bytes of shadow space, then xmm0-3 (floating-point arguments).
        let mut c: Vec<u8> = vec![
            0x51, // push rcx
            0x52, // push rdx
            0x41, 0x50, // push r8
            0x41, 0x51, // push r9
            0x48, 0x83, 0xEC, 0x68, // sub rsp,0x68
            0xF3, 0x0F, 0x7F, 0x44, 0x24, 0x20, // movdqu [rsp+0x20],xmm0
            0xF3, 0x0F, 0x7F, 0x4C, 0x24, 0x30, // movdqu [rsp+0x30],xmm1
            0xF3, 0x0F, 0x7F, 0x54, 0x24, 0x40, // movdqu [rsp+0x40],xmm2
            0xF3, 0x0F, 0x7F, 0x5C, 0x24, 0x50, // movdqu [rsp+0x50],xmm3
            0x48, 0x89, 0xCA, // mov rdx,rcx (`this` as 2nd arg)
            0x41, 0xB8, // mov r8d,slot (3rd arg)
        ];
        c.extend_from_slice(&slot);
        c.extend_from_slice(&[0x48, 0xB9]); // mov rcx,note (1st arg)
        c.extend_from_slice(&(note as u64).to_le_bytes());
        c.extend_from_slice(&[0x48, 0xB8]); // mov rax,note_trampoline
        c.extend_from_slice(&(trampoline as u64).to_le_bytes());
        c.extend_from_slice(&[
            0xFF, 0xD0, // call rax
            0xF3, 0x0F, 0x6F, 0x44, 0x24, 0x20, // movdqu xmm0,[rsp+0x20]
            0xF3, 0x0F, 0x6F, 0x4C, 0x24, 0x30, // movdqu xmm1,[rsp+0x30]
            0xF3, 0x0F, 0x6F, 0x54, 0x24, 0x40, // movdqu xmm2,[rsp+0x40]
            0xF3, 0x0F, 0x6F, 0x5C, 0x24, 0x50, // movdqu xmm3,[rsp+0x50]
            0x48, 0x83, 0xC4, 0x68, // add rsp,0x68
            0x41, 0x59, // pop r9
            0x41, 0x58, // pop r8
            0x5A, // pop rdx
            0x59, // pop rcx
            0x48, 0xB8, // mov rax,forward
        ]);
        c.extend_from_slice(&(forward as u64).to_le_bytes());
        c.extend_from_slice(&[0xFF, 0xE0]); // jmp rax
        c
    }
    #[cfg(target_arch = "x86")]
    {
        // thiscall: `this` in ecx, the rest on the stack, which this leaves as it was.
        let mut c: Vec<u8> = vec![
            0x51, // push ecx
            0x52, // push edx
            0x68, // push slot (3rd arg)
        ];
        c.extend_from_slice(&slot);
        c.push(0x51); // push ecx (`this` as 2nd arg)
        c.push(0x68); // push note (1st arg)
        c.extend_from_slice(&(note as u32).to_le_bytes());
        c.push(0xB8); // mov eax,note_trampoline
        c.extend_from_slice(&(trampoline as u32).to_le_bytes());
        c.extend_from_slice(&[
            0xFF, 0xD0, // call eax
            0x83, 0xC4, 0x0C, // add esp,12
            0x5A, // pop edx
            0x59, // pop ecx
            0xB8, // mov eax,forward
        ]);
        c.extend_from_slice(&(forward as u32).to_le_bytes());
        c.extend_from_slice(&[0xFF, 0xE0]); // jmp eax
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    vmethod! { fn twenty(this: usize, a: u32) -> usize { this.wrapping_add(20 + a as usize) } }
    #[cfg(windows)]
    vmethod! { fn ours(_this: usize, a: u32) -> usize { 1000 + a as usize } }
    vmethod! {
        fn is_nonzero(_this: usize, a: u32) -> bool {
            a != 0
        }
    }

    #[cfg(windows)]
    #[repr(C)]
    struct Proxy {
        vtable: *const usize,
        real: usize,
    }

    #[cfg(windows)]
    #[test]
    fn stand_ins_forward_what_they_dont_answer() {
        // A "real" object whose slot 1 is `twenty`.
        let real_vt = [0usize, twenty as *const () as usize];
        let real = Box::leak(Box::new(real_vt.as_ptr())) as *const *const usize as usize;
        let (vt, count) = build(2, |i| (i == 0).then_some(ours as *const () as usize)).unwrap();
        assert_eq!(count, 1);
        let proxy = Proxy { vtable: vt, real };
        let this = &proxy as *const Proxy as usize;
        #[cfg(not(target_arch = "x86"))]
        type M = unsafe extern "C" fn(usize, u32) -> usize;
        #[cfg(target_arch = "x86")]
        type M = unsafe extern "thiscall" fn(usize, u32) -> usize;
        // SAFETY: `vt` was built by `build` with 2 valid slots matching signature `M`.
        let slot = |i: usize| -> M { unsafe { std::mem::transmute(*vt.add(i)) } };
        // SAFETY: `proxy` holds a valid stand-in vtable and leaked real object pointer.
        unsafe {
            assert_eq!(slot(0)(this, 5), 1005, "ours");
            assert_eq!(
                slot(1)(this, 5),
                real + 25,
                "the real method, on the real object"
            );
        }
        assert!(build(MAX_SLOTS + 1, |_| None).is_none());
        assert!(forward_stub(MAX_SLOTS).is_none() && forward_stub(0).is_some());
    }

    #[cfg(windows)]
    static NOTED: peerparty_core::sync::Mutex<Vec<(usize, usize)>> =
        peerparty_core::sync::Mutex::new(Vec::new());
    #[cfg(windows)]
    unsafe extern "C" fn note(this: usize, slot: usize) {
        NOTED.lock().push((this, slot));
        // SAFETY: `note` is only invoked from `build_noted` stubs on a valid `Proxy`
        // whose vtable was leaked via `leak_atomic`.
        let vt = unsafe { *(this as *const *const std::sync::atomic::AtomicUsize) };
        // SAFETY: `vt` came from `build_noted` and `slot` is in bounds.
        unsafe { forwarded_atomic(vt, slot) };
    }
    #[cfg(windows)]
    vmethod! {
        fn many(this: usize, a: u32, b: f64, c: u32, d: f32, e: u32, f: f64) -> usize {
            this.wrapping_add(a as usize + b as usize * 10 + c as usize * 100 + d as usize * 1000 + e as usize * 10000 + f as usize * 100000)
        }
    }

    #[cfg(windows)]
    #[test]
    fn noted_slots_are_told_once_and_still_reach_the_real_method() {
        let real_vt = [
            0usize,
            twenty as *const () as usize,
            many as *const () as usize,
        ];
        let real = Box::leak(Box::new(real_vt.as_ptr())) as *const *const usize as usize;
        let (vt, count) = build_noted(
            3,
            |i| (i == 0).then_some(ours as *const () as usize),
            Some(note),
        )
        .unwrap();
        assert_eq!(count, 1);
        let proxy = Proxy {
            vtable: vt.cast::<usize>(),
            real,
        };
        let this = &proxy as *const Proxy as usize;
        #[cfg(not(target_arch = "x86"))]
        type M = unsafe extern "C" fn(usize, u32) -> usize;
        #[cfg(target_arch = "x86")]
        type M = unsafe extern "thiscall" fn(usize, u32) -> usize;
        #[cfg(not(target_arch = "x86"))]
        type Many = unsafe extern "C" fn(usize, u32, f64, u32, f32, u32, f64) -> usize;
        #[cfg(target_arch = "x86")]
        type Many = unsafe extern "thiscall" fn(usize, u32, f64, u32, f32, u32, f64) -> usize;
        // SAFETY: `vt` was built by `build_noted` with 3 slots matching `M` and `Many`.
        unsafe {
            let load = |i: usize| (*vt.add(i)).load(std::sync::atomic::Ordering::Acquire);
            let slot = |i: usize| -> M { std::mem::transmute(load(i)) };
            let noting = load(1);
            assert_ne!(
                noting,
                forward_stub(1).unwrap(),
                "starts on the noting stub"
            );
            assert_eq!(
                slot(1)(this, 5),
                real + 25,
                "the real method, arguments kept"
            );
            assert_eq!(load(1), forward_stub(1).unwrap(), "then the plain stub");
            assert_eq!(slot(1)(this, 6), real + 26);
            let m: Many = std::mem::transmute(load(2));
            assert_eq!(
                m(this, 1, 2.0, 3, 4.0, 5, 6.0),
                real + 654321,
                "register and stack arguments, floats too"
            );
        }
        let noted: Vec<(usize, usize)> = NOTED
            .lock()
            .iter()
            .copied()
            .filter(|(t, _)| *t == this)
            .collect();
        assert_eq!(
            noted,
            vec![(this, 1), (this, 2)],
            "each forwarded slot once, ours never"
        );
    }

    #[test]
    fn bool_vmethods_widen_to_full_register() {
        // SAFETY: `is_nonzero` is a pure local test vmethod with no pointer preconditions.
        unsafe {
            assert_eq!(is_nonzero(0, 0), 0usize);
            assert_eq!(is_nonzero(0, 7), 1usize);
        }
    }

    #[cfg(windows)]
    #[test]
    fn build_noted_owned_returns_droppable_slice() {
        let ours_fn = ours as *const () as usize;
        let (table, count) =
            build_noted_owned(2, |i| (i == 0).then_some(ours_fn), None).expect("owned vtable");
        assert_eq!(count, 1);
        assert_eq!(table.len(), 2);
        assert_eq!(table.first().copied(), Some(ours_fn));
        assert_eq!(table.get(1).copied(), forward_stub(1));
        assert!(build_noted_owned(MAX_SLOTS + 1, |_| None, None).is_none());
        drop(table);
    }

    #[test]
    fn exec_block_rejects_oversized_stub_and_zero_size() {
        // SAFETY: All three calls are rejected before allocating or executing any bytes.
        unsafe {
            assert_eq!(exec_block(0, 16, |_| vec![0x90]), 0);
            assert_eq!(exec_block(1, 0, |_| vec![]), 0);
            assert_eq!(exec_block(1, 4, |_| vec![0x90; 5]), 0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn note_stub_preserves_last_error() {
        use windows_sys::Win32::Foundation::{GetLastError, SetLastError};

        const ORIG: u32 = 0x1234_5678;
        const CLOBBERED: u32 = 0xDEAD_BEEF;

        unsafe extern "C" fn clobbering_note(this: usize, slot: usize) {
            // SAFETY: Test-local mutation of this thread's last-error slot.
            unsafe { SetLastError(CLOBBERED) };
            // SAFETY: `this` is a valid `Proxy` whose vtable was built via `build_noted`.
            let vt = unsafe { *(this as *const *const std::sync::atomic::AtomicUsize) };
            // SAFETY: `vt` came from `build_noted` and `slot` is in bounds.
            unsafe { forwarded_atomic(vt, slot) };
        }

        vmethod! {
            fn read_last_error(_this: usize) -> u32 {
                // SAFETY: `GetLastError` has no preconditions.
                unsafe { GetLastError() }
            }
        }

        let real_vt = [read_last_error as *const () as usize];
        let real = Box::leak(Box::new(real_vt.as_ptr())) as *const *const usize as usize;
        let (vt, count) = build_noted(1, |_| None, Some(clobbering_note)).unwrap();
        assert_eq!(count, 0);
        let proxy = Proxy {
            vtable: vt.cast::<usize>(),
            real,
        };
        let this = &proxy as *const Proxy as usize;
        #[cfg(not(target_arch = "x86"))]
        type Getter = unsafe extern "C" fn(usize) -> u32;
        #[cfg(target_arch = "x86")]
        type Getter = unsafe extern "thiscall" fn(usize) -> u32;

        // SAFETY: `vt` was built by `build_noted` with 1 slot matching `Getter`.
        unsafe {
            let fn_ptr: Getter =
                std::mem::transmute((*vt).load(std::sync::atomic::Ordering::Acquire));
            SetLastError(ORIG);
            let seen_by_real = fn_ptr(this);
            let after_call = GetLastError();
            assert_eq!(
                seen_by_real, ORIG,
                "real method must observe original GetLastError"
            );
            assert_eq!(
                after_call, ORIG,
                "caller must observe original GetLastError"
            );
        }
    }
}
