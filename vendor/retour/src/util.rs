use crate::error::Result;

/// Returns true if an address is executable.
#[cfg(not(windows))]
pub fn is_executable_address(address: *const ()) -> Result<bool> {
  Ok(
    region::query(address as *const _)?
      .protection()
      .contains(region::Protection::EXECUTE),
  )
}

/// Returns true if an address is executable.
#[cfg(windows)]
pub fn is_executable_address(address: *const ()) -> Result<bool> {
  Ok(win_mem::is_executable(address)?)
}

#[cfg(windows)]
pub(crate) mod win_mem {
  use std::ffi::c_void;
  use std::io;
  use std::mem;
  use std::ops::Range;

  const MEM_COMMIT: u32 = 0x1000;
  const MEM_FREE: u32 = 0x10000;
  const PAGE_EXECUTE: u32 = 0x10;
  const PAGE_EXECUTE_READ: u32 = 0x20;
  const PAGE_EXECUTE_READWRITE: u32 = 0x40;
  const PAGE_EXECUTE_WRITECOPY: u32 = 0x80;
  const PAGE_EXECUTE_MASK: u32 =
    PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY;

  #[repr(C)]
  struct MemoryBasicInformation {
    base_address: *mut c_void,
    allocation_base: *mut c_void,
    allocation_protect: u32,
    #[cfg(target_arch = "x86_64")]
    partition_id: u16,
    region_size: usize,
    state: u32,
    protect: u32,
    ty: u32,
  }

  #[repr(C)]
  struct SystemInfo {
    dw_oem_id: u32,
    dw_page_size: u32,
    lp_minimum_application_address: *mut c_void,
    lp_maximum_application_address: *mut c_void,
    dw_active_processor_mask: usize,
    dw_number_of_processors: u32,
    dw_processor_type: u32,
    dw_allocation_granularity: u32,
    w_processor_level: u16,
    w_processor_revision: u16,
  }

  #[link(name = "kernel32")]
  extern "system" {
    fn VirtualQuery(
      lpAddress: *const c_void,
      lpBuffer: *mut MemoryBasicInformation,
      dwLength: usize,
    ) -> usize;
    fn GetSystemInfo(lpSystemInfo: *mut SystemInfo);
  }

  fn virtual_query(address: *const ()) -> io::Result<MemoryBasicInformation> {
    let mut mbi = mem::MaybeUninit::<MemoryBasicInformation>::uninit();
    let queried = unsafe {
      VirtualQuery(
        address as *const c_void,
        mbi.as_mut_ptr(),
        mem::size_of::<MemoryBasicInformation>(),
      )
    };
    if queried == 0 {
      return Err(io::Error::last_os_error());
    }
    Ok(unsafe { mbi.assume_init() })
  }

  pub(crate) fn is_executable(address: *const ()) -> io::Result<bool> {
    let mbi = virtual_query(address)?;
    if mbi.state != MEM_COMMIT {
      return Ok(false);
    }
    Ok((mbi.protect & PAGE_EXECUTE_MASK) != 0)
  }

  /// Queries the mapped range containing `address`. Returns `Ok(None)` if free/unmapped.
  pub(crate) fn query(address: *const ()) -> io::Result<Option<Range<usize>>> {
    let mbi = virtual_query(address)?;
    if mbi.state == MEM_FREE {
      return Ok(None);
    }
    let start = mbi.base_address as usize;
    let end = start.saturating_add(mbi.region_size);
    Ok(Some(start..end))
  }

  pub(crate) fn page_size() -> usize {
    let mut info = mem::MaybeUninit::<SystemInfo>::uninit();
    unsafe { GetSystemInfo(info.as_mut_ptr()) };
    unsafe { info.assume_init() }.dw_page_size as usize
  }
}
