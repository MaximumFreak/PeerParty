use super::memory;
use crate::error::{Error, Result};
use crate::{alloc, arch, util};
use std::cell::UnsafeCell;
use std::fmt;
use std::mem::ManuallyDrop;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static WX_RESTORE_FAILURES: AtomicU64 = AtomicU64::new(0);
static DETOUR_DISABLE_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Returns the number of failed W^X page-protection restores recorded by
/// `protect::Guard::drop` (lock-free, safe to inspect after patching).
#[allow(dead_code)]
pub fn wx_restore_failures() -> u64 {
  WX_RESTORE_FAILURES.load(Ordering::Relaxed)
}

/// Returns the number of failed `Detour::disable()` calls recorded during
/// `Detour::drop` (lock-free; affected allocations are intentionally leaked).
#[allow(dead_code)]
pub fn disable_failures() -> u64 {
  DETOUR_DISABLE_FAILURES.load(Ordering::Relaxed)
}

/// An architecture-independent implementation of a base detour.
///
/// This class is never instantiated by itself, it merely exposes an API
/// available through it's descendants.
pub struct Detour {
  #[allow(dead_code)]
  relay: ManuallyDrop<Option<alloc::ExecutableMemory>>,
  trampoline: ManuallyDrop<alloc::ExecutableMemory>,
  trampoline_ptr: NonNull<()>,
  patcher: UnsafeCell<arch::Patcher>,
  enabled: AtomicBool,
}

impl Detour {
  pub unsafe fn new(target: *const (), detour: *const ()) -> Result<Self> {
    if target == detour {
      Err(Error::SameAddress)?;
    }

    // Lock this so OS operations are not performed in parallell
    let mut pool = memory::POOL.lock().unwrap_or_else(|e| e.into_inner());

    if !util::is_executable_address(target)? || !util::is_executable_address(detour)? {
      Err(Error::NotExecutable)?;
    }

    // Create a trampoline generator for the target function
    let margin = arch::meta::prolog_margin(target);
    let trampoline = arch::Trampoline::new(target, margin)?;

    // A relay is used in case a normal branch cannot reach the destination
    let relay = if let Some(emitter) = arch::meta::relay_builder(target, detour)? {
      Some(memory::allocate_pic(&mut pool, &emitter, target)?)
    } else {
      None
    };

    // If a relay is supplied, use it instead of the detour address
    let detour = relay
      .as_ref()
      .map(|code| code.as_ptr() as *const ())
      .unwrap_or(detour);

    let trampoline_mem = memory::allocate_pic(&mut pool, trampoline.emitter(), target)?;
    let trampoline_ptr = NonNull::new(trampoline_mem.as_ptr() as *mut ()).ok_or(Error::OutOfMemory)?;

    Ok(Detour {
      patcher: UnsafeCell::new(arch::Patcher::new(
        target,
        detour,
        trampoline.prolog_size(),
      )?),
      trampoline: ManuallyDrop::new(trampoline_mem),
      trampoline_ptr,
      enabled: AtomicBool::default(),
      relay: ManuallyDrop::new(relay),
    })
  }

  /// Enables the detour.
  pub unsafe fn enable(&self) -> Result<()> {
    self.toggle(true)
  }

  /// Disables the detour.
  pub unsafe fn disable(&self) -> Result<()> {
    self.toggle(false)
  }

  /// Returns whether the detour is enabled or not.
  pub fn is_enabled(&self) -> bool {
    self.enabled.load(Ordering::SeqCst)
  }

  /// Returns a reference to the generated trampoline.
  pub fn trampoline(&self) -> &() {
    unsafe { self.trampoline_ptr.as_ref() }
  }

  /// Enables or disables the detour.
  unsafe fn toggle(&self, enabled: bool) -> Result<()> {
    let _guard = memory::POOL.lock().unwrap_or_else(|e| e.into_inner());

    if self.enabled.load(Ordering::SeqCst) == enabled {
      return Ok(());
    }

    // Runtime code is by default only read-execute.
    // On Windows this runs with the process's other threads paused, so it must
    // not allocate on the process heap (a paused thread may hold the heap lock):
    // `region::protect_with_handle` collects queried regions into a `Vec`.
    let _handle = {
      let area = (*self.patcher.get()).area();
      protect_patch_area(area)
    }?;

    // Copy either the detour or the original bytes of the function
    (*self.patcher.get()).toggle(enabled);
    flush_instruction_cache((*self.patcher.get()).area());
    self.enabled.store(enabled, Ordering::SeqCst);
    Ok(())
  }
}

#[cfg(windows)]
mod protect {
  use crate::error::{Error, Result};
  use std::ffi::c_void;
  use std::io;

  const PAGE_EXECUTE_READWRITE: u32 = 0x40;
  const PAGE_SIZE: usize = 0x1000;
  const CURRENT_PROCESS: isize = -1;

  #[link(name = "kernel32")]
  extern "system" {
    fn VirtualProtect(
      lpAddress: *const c_void,
      dwSize: usize,
      flNewProtect: u32,
      lpflOldProtect: *mut u32,
    ) -> i32;
    fn FlushInstructionCache(
      hProcess: isize,
      lpBaseAddress: *const c_void,
      dwSize: usize,
    ) -> i32;
  }

  /// Restores each touched page's protection on drop using only stack storage
  /// (no heap allocation while other threads may be suspended).
  pub(super) struct Guard {
    /// `(address, len, old_protect)` per touched 4 KiB page. A detour patch is
    /// a few bytes so it touches at most two pages; four leaves room to spare.
    pages: [(usize, usize, u32); 4],
    count: usize,
  }

  impl Guard {
    pub(super) unsafe fn new(area: &[u8]) -> Result<Self> {
      if area.is_empty() {
        return Err(Error::RegionFailure(io::Error::new(
          io::ErrorKind::InvalidInput,
          "size",
        )));
      }
      let mut guard = Guard {
        pages: [(0, 0, 0); 4],
        count: 0,
      };
      let mut addr = area.as_ptr() as usize;
      let mut rem = area.len();
      while rem > 0 {
        if guard.count >= guard.pages.len() {
          return Err(Error::RegionFailure(io::Error::new(
            io::ErrorKind::InvalidInput,
            "size",
          )));
        }
        let page_off = addr & (PAGE_SIZE - 1);
        let chunk = rem.min(PAGE_SIZE - page_off);
        let mut old = 0u32;
        if VirtualProtect(
          addr as *const c_void,
          chunk,
          PAGE_EXECUTE_READWRITE,
          &mut old,
        ) == 0
        {
          return Err(Error::RegionFailure(io::Error::last_os_error()));
        }
        guard.pages[guard.count] = (addr, chunk, old);
        guard.count += 1;
        addr += chunk;
        rem -= chunk;
      }
      Ok(guard)
    }
  }

  impl Drop for Guard {
    fn drop(&mut self) {
      for i in (0..self.count).rev() {
        let (addr, len, old) = self.pages[i];
        let mut dummy = 0u32;
        unsafe {
          let ok = VirtualProtect(addr as *const c_void, len, old, &mut dummy);
          if ok == 0 {
            super::WX_RESTORE_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
          }
          debug_assert!(ok != 0);
        }
      }
    }
  }

  pub(super) unsafe fn flush_icache(area: &[u8]) {
    FlushInstructionCache(CURRENT_PROCESS, area.as_ptr() as *const c_void, area.len());
  }
}

#[cfg(windows)]
unsafe fn protect_patch_area(area: &[u8]) -> Result<protect::Guard> {
  protect::Guard::new(area)
}

#[cfg(not(windows))]
unsafe fn protect_patch_area(area: &[u8]) -> Result<region::ProtectGuard> {
  Ok(region::protect_with_handle(
    area.as_ptr(),
    area.len(),
    region::Protection::READ_WRITE_EXECUTE,
  )?)
}

#[cfg(windows)]
unsafe fn flush_instruction_cache(area: &[u8]) {
  protect::flush_icache(area);
}

#[cfg(not(windows))]
unsafe fn flush_instruction_cache(_area: &[u8]) {}

impl Drop for Detour {
  /// Disables the detour, if enabled.
  fn drop(&mut self) {
    // The disable runs in every build: inside `debug_assert!` it was compiled out of
    // release builds, leaving the patch pointing at a freed trampoline.
    let disabled = unsafe { self.disable() };
    if disabled.is_err() {
      DETOUR_DISABLE_FAILURES.fetch_add(1, Ordering::Relaxed);
    }
    debug_assert!(disabled.is_ok());
    if disabled.is_ok() {
      // SAFETY: `disable()` succeeded, so live callers can no longer jump into the
      // trampoline or relay; each `ManuallyDrop` field is dropped once here. If
      // `disable()` failed, we intentionally leak both allocations instead of freeing
      // executable memory that a live caller may still execute.
      unsafe {
        ManuallyDrop::drop(&mut self.trampoline);
        ManuallyDrop::drop(&mut self.relay);
      }
    }
  }
}

impl fmt::Debug for Detour {
  /// Output whether the detour is enabled or not.
  fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
    write!(
      f,
      "Detour {{ enabled: {}, trampoline: {:?} }}",
      self.is_enabled(),
      self.trampoline()
    )
  }
}

unsafe impl Send for Detour {}
unsafe impl Sync for Detour {}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn failure_counters_and_non_null_trampoline_work() -> Result<()> {
    #[inline(never)]
    extern "C" fn target_fn(x: i32) -> i32 {
      unsafe { std::ptr::read_volatile(&x) + 1 }
    }

    #[inline(never)]
    extern "C" fn detour_fn(x: i32) -> i32 {
      unsafe { std::ptr::read_volatile(&x) + 2 }
    }

    let wx_before = wx_restore_failures();
    let disable_before = disable_failures();

    let detour = unsafe { Detour::new(target_fn as *const (), detour_fn as *const ())? };
    let tramp = detour.trampoline() as *const ();
    assert!(!tramp.is_null());
    assert_eq!(tramp, detour.trampoline_ptr.as_ptr() as *const ());

    unsafe { detour.enable()? };
    assert!(detour.is_enabled());
    unsafe { detour.disable()? };
    assert!(!detour.is_enabled());
    drop(detour);

    assert_eq!(wx_restore_failures(), wx_before);
    assert_eq!(disable_failures(), disable_before);
    Ok(())
  }
}
