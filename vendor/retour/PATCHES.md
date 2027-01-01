# Local Patches to `retour` 0.3.1

This directory vendors `retour` 0.3.1 (BSD-2-Clause, see [LICENSE](LICENSE)) via
`[patch.crates-io]` in the workspace `Cargo.toml`.

PeerParty carries ten local fixes over upstream `retour` 0.3.1:

1. **Locate the real RIP-relative displacement offset**
   - Files: `src/arch/x86/trampoline/disasm.rs`, `src/arch/x86/trampoline/mod.rs`
   - Upstream assumed the relocated 4-byte RIP-relative displacement is always the
     last four bytes of the instruction, which corrupts instructions with a trailing
     immediate (for example, `cmp dword [rip+disp32], imm8`, `83 3D d32 ib`).
   - Added `Instruction::rip_displacement_offset(&self, displacement: isize) -> Option<usize>`,
     which scans `len.saturating_sub(8)..=len.checked_sub(4)?` for the unique match of
     `(displacement as i32).to_le_bytes()` and returns `None` if ambiguous.
   - `Builder::handle_rip_relative_instruction` now writes the adjusted displacement at
     that offset (returning `Error::UnsupportedInstruction` if `None`).

2. **Recover from poisoned mutex locks**
   - Files: `src/arch/detour.rs`, `src/alloc/mod.rs`
   - Switched `memory::POOL.lock()` (in `Detour::new` and `Detour::toggle`),
     `self.0.lock()` (in `ThreadAllocator::allocate`), and `self.allocator.lock()`
     (in `ExecutableMemory::drop`) to `.unwrap_or_else(|e| e.into_inner())`.
   - If a disassembler panic occurs while a lock is held, subsequent detours in the
     process can still be installed and torn down instead of permanently failing on a
     poisoned mutex.

3. **Disable detours on drop in release builds**
   - File: `src/arch/detour.rs`
   - Upstream only called `self.disable()` inside `debug_assert!`, which was compiled
     out of release builds and left patched targets jumping to a freed trampoline.
   - `impl Drop for Detour` now runs `let disabled = unsafe { self.disable() };`
     unconditionally and checks the result with `debug_assert!(disabled.is_ok());`.

4. **Allocation-free Windows `VirtualProtect` guard**
   - File: `src/arch/detour.rs`
   - On `#[cfg(windows)]`, `protect_patch_area` uses a local `protect::Guard` with
     stack-only storage (`pages: [(usize, usize, u32); 4]`, `count: usize`) that calls
     `VirtualProtect` directly per 4 KiB page and restores protections on drop, plus
     `protect::flush_icache` calling `FlushInstructionCache`.
   - This avoids `region::protect_with_handle`, which allocates a `Vec` on the process
     heap and can deadlock when invoked while other threads are suspended.

5. **Drop `region` dependency on Windows**
   - Files: `Cargo.toml`, `src/error.rs`, `src/arch/detour.rs`, `src/util.rs`,
     `src/alloc/search.rs`
   - Moved `region = "3.0.0"` under `[target."cfg(not(windows))".dependencies]` so
     Windows builds do not pull `region` (or its transitive `bitflags 1.x` and
     `windows-sys 0.52` edges).
   - Replaced the remaining Windows uses with direct `kernel32` FFI
     (`VirtualQuery` and `GetSystemInfo` in `util::win_mem`) and `std::io::Error`
     for `Error::RegionFailure` on `#[cfg(windows)]`. Non-Windows targets keep
     `region` unchanged.

6. **Skip legacy prefixes when decoding conditional jump (`Jcc`) opcodes**
   - Files: `src/arch/x86/trampoline/disasm.rs`, `src/arch/x86/trampoline/mod.rs`
   - Upstream picked the first byte `!= 0x0F` from the instruction bytes, which
     misread legacy prefixes such as `0x66`, `0x2E`, or `0x3E` as the primary `Jcc`
     opcode.
   - Added `Instruction::jcc_condition(&self) -> Option<u8>` to skip legacy prefixes
     (and REX prefixes on x86-64) plus the `0x0F` escape byte for near `Jcc`, and
     return `Error::UnsupportedInstruction` in `Builder::handle_relative_branch` if
     the encoding is unrecognized.

7. **Propagate RIP-relative relocation range failures instead of panicking**
   - Files: `src/pic/mod.rs`, `src/pic/thunk.rs`, `src/pic/emitter.rs`,
     `src/arch/memory.rs`, `src/arch/x86/trampoline/mod.rs`
   - Upstream called `assert!(crate::arch::is_within_range(adjusted_displacement))`
     inside the thunk emission closure, which panicked if the trampoline ended up
     out of +/-2 GiB range.
   - Added `Thunkable::try_generate`, `UnsafeThunk::try_new`, and
     `CodeEmitter::try_emit` (used by `allocate_pic`) so out-of-range RIP-relative
     relocations return `Err(Error::UnsupportedInstruction)` cleanly.

8. **Store owned inline instruction bytes instead of fabricating `'static`**
   - File: `src/arch/x86/trampoline/disasm.rs`
   - Upstream stored `bytes: &'static [u8]` via `slice::from_raw_parts`.
   - Replaced with an owned inline `[u8; 15]` stack buffer and `len: u8` (guarding
     `1..=15` bytes) with a safe `Instruction::as_slice(&self) -> &[u8]`.

9. **Eliminate second live-memory read in `Instruction::new`**
   - File: `src/arch/x86/trampoline/disasm.rs`
   - Upstream called `udis::ud_disassemble` (reading bytes via `udis_read_address`)
     and then re-read live executable memory with `slice::from_raw_parts`.
   - `ReadCursor` now records every byte read by `udis_read_address` into its
     bounded `[u8; MAX_READ_BYTES]` buffer and tracks `target` + `read`, so
     `Instruction::new` copies directly from the bytes `udis` actually decoded
     without issuing a second read of live executable memory (and handles any
     `udis` lookahead/peek caching across consecutive instructions).

10. **Surface W^X/disable drop failures lock-free and eliminate `.expect()` in `Detour::trampoline()`**
    - File: `src/arch/detour.rs`
    - Added lock-free `AtomicU64` counters (`WX_RESTORE_FAILURES` exposed via
      `wx_restore_failures()` and `DETOUR_DISABLE_FAILURES` exposed via
      `disable_failures()`) incremented when `protect::Guard::drop()` sees
      `VirtualProtect` return `0` or when `Detour::drop()` sees `self.disable()`
      fail, so release builds never silently swallow either failure without
      allocating while peer threads are suspended. The intentional trampoline/relay
      leak on disable failure is preserved to prevent UAF.
    - Stored `trampoline_ptr: NonNull<()>` validated once in `Detour::new` (returning
      `Err(Error::OutOfMemory)` if null) so `Detour::trampoline()` returns
      `self.trampoline_ptr.as_ref()` without `.expect(...)`.

## Toolchain Compatibility Note

- File: `src/macros.rs`
- In `impl_hookable!`, `extern "cdecl"`, `extern "stdcall"`, and `extern "fastcall"`
  are gated behind `#[cfg(target_arch = "x86")]`, and `extern "win64"` is gated
  behind `#[cfg(target_arch = "x86_64")]`, so the crate compiles cleanly on current
  `rustc` for both architectures.

## Wine/Proton Non-Atomic Toggle Invariant

- Under Wine/Proton, `peerparty_hook_rt`'s `should_freeze()` skips `NtSuspendThread`
  to avoid AB-BA deadlocks when another thread is inside an active Unix call.
- Consequently, `RawDetour::enable()` / `Detour::toggle()` patch target prologues
  without suspending peer threads under Wine/Proton; callers must tolerate non-atomic
  prologue toggling there (and keep `protect::Guard` stack-only so no heap lock is
  acquired during patching).
