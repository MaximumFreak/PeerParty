//! Detects third-party patches on Winsock's `connect` export.

/// Another module in the game that has patched Winsock's `connect` (some builds block
/// or redirect the game's network that way): PeerParty's own LAN connections go
/// through it too and may fail, so it's named once as a gap.
pub(super) fn connect_patched_by() -> Option<String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW, GetModuleHandleW, GetProcAddress,
    };
    let ws2 = crate::sys::win::wide("ws2_32.dll");
    // SAFETY: `ws2` is a NUL-terminated UTF-16 module name.
    let module = unsafe { GetModuleHandleW(ws2.as_ptr()) };
    if module.is_null() {
        return None;
    }
    // SAFETY: `module` is a non-null loaded module handle and `"connect"` is NUL-terminated ASCII.
    let f = unsafe { GetProcAddress(module, c"connect".as_ptr().cast()) }? as usize;
    if !crate::sys::read::readable(f, 14) {
        return None;
    }
    // A hotpatch prologue is often skipped (mov edi,edi): the jump is at the start.
    // SAFETY: `crate::sys::read::readable(f, 14)` confirmed 14 readable bytes at `f`.
    let code = unsafe { std::slice::from_raw_parts(f as *const u8, 14) };
    if crate::net::ipfwd::connect_prologue().is_some_and(|ours| ours == code) {
        return None;
    }
    let target = match code {
        &[0xE9, d0, d1, d2, d3, ..] => Some(
            f.wrapping_add(5)
                .wrapping_add(i32::from_le_bytes([d0, d1, d2, d3]) as isize as usize),
        ),
        #[cfg(target_arch = "x86_64")]
        &[0xFF, 0x25, d0, d1, d2, d3, ..] => {
            let rel = i32::from_le_bytes([d0, d1, d2, d3]) as isize as usize;
            let slot = f.wrapping_add(6).wrapping_add(rel);
            crate::sys::read::readable(slot, 8).then(|| {
                // SAFETY: `readable(slot, 8)` confirmed 8 readable bytes at `slot`.
                unsafe { std::ptr::read_unaligned(slot as *const usize) }
            })
        }
        _ => None,
    };
    let Some(target) = target else {
        if crate::net::ipfwd::connect_prologue().is_some() {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let mut hex = String::with_capacity(code.len().saturating_mul(3));
            for (i, b) in code.iter().copied().enumerate() {
                if i > 0 {
                    hex.push(' ');
                }
                if let (Some(hi), Some(lo)) = (
                    HEX.get((b >> 4) as usize).copied(),
                    HEX.get((b & 0x0f) as usize).copied(),
                ) {
                    hex.push(hi as char);
                    hex.push(lo as char);
                }
            }
            crate::log::gap(
                "network",
                &format!("Winsock's connect prologue changed after PeerParty hooked it ({hex})"),
            );
            return Some("unknown patch".to_string());
        }
        return None;
    };
    let owner = |addr: usize| {
        let mut m = std::ptr::null_mut();
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        // SAFETY: `&mut m` is a valid out-pointer and `FROM_ADDRESS | UNCHANGED_REFCOUNT` treats `addr` as a code address without changing refcounts.
        (unsafe { GetModuleHandleExW(flags, addr as *const u16, &mut m) } != 0)
            .then_some(m as usize)
    };
    let by = owner(target);
    let ours = by.is_some() && by == owner(connect_patched_by as *const () as usize);
    // When ipfwd hooks connect without a saved prologue, its trampoline sits in our DLL or
    // in unowned heap memory; if we saved our prologue and it changed, any non-PeerParty
    // target (even in heap memory) is a later overwrite on top of ours.
    if ours
        || by == Some(module as usize)
        || (crate::net::ipfwd::hooks_connect()
            && crate::net::ipfwd::connect_prologue().is_none()
            && by.is_none())
    {
        return None;
    }
    // The patch's code is often in memory of its own, outside any module.
    let name = match by {
        Some(by) => {
            let mut buf = [0u16; 260];
            // SAFETY: `by` is a valid module handle from `GetModuleHandleExW` and `buf` holds 260 `u16` elements.
            let len =
                unsafe { GetModuleFileNameW(by as _, buf.as_mut_ptr(), buf.len() as u32) } as usize;
            let path = String::from_utf16_lossy(buf.get(..len).unwrap_or(&buf));
            path.rsplit('\\').next().unwrap_or(&path).to_string()
        }
        None => "code outside any module".to_string(),
    };
    crate::log::gap(
        "network",
        &format!(
            "Winsock's connect is patched by {name}: PeerParty's LAN connections may fail while it blocks or redirects them"
        ),
    );
    Some(name)
}
