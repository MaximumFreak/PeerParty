//! Minimal Windows Registry helpers for reading installed game store paths.

use std::ptr;

use peerparty_rt::os::windows::wide;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, RRF_RT_REG_SZ,
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};

pub enum Hive {
    User,
    Machine,
}

fn root(h: &Hive) -> HKEY {
    match h {
        Hive::User => HKEY_CURRENT_USER,
        Hive::Machine => HKEY_LOCAL_MACHINE,
    }
}

/// A string value. Machine keys are read from the 32-bit view (where launchers write).
pub fn reg_string(hive: Hive, key: &str, value: &str) -> Option<String> {
    let k = wide(key);
    let v = wide(value);
    let mut buf = vec![0u16; 2048];
    let mut len = (buf.len() * 2) as u32;
    let flags = RRF_RT_REG_SZ
        | if matches!(hive, Hive::Machine) {
            0x0002_0000
        } else {
            0
        };
    // SAFETY: `k` and `v` are NUL-terminated UTF-16 strings; `buf` holds `len` bytes matching `buf.len() * 2`.
    let rc = unsafe {
        RegGetValueW(
            root(&hive),
            k.as_ptr(),
            v.as_ptr(),
            flags,
            ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    let n = (len as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// The names of a key's subkeys.
pub fn reg_subkeys(hive: Hive, key: &str) -> Vec<String> {
    let k = wide(key);
    let mut h: HKEY = ptr::null_mut();
    let access = KEY_READ
        | if matches!(hive, Hive::Machine) {
            KEY_WOW64_32KEY
        } else {
            0
        };
    // SAFETY: `k` is a NUL-terminated UTF-16 key name and `h` is a valid out-parameter.
    let open_rc = unsafe { RegOpenKeyExW(root(&hive), k.as_ptr(), 0, access, &mut h) };
    if open_rc != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        // SAFETY: `h` is an open registry key and `name` holds `len` UTF-16 code units.
        let rc = unsafe {
            RegEnumKeyExW(
                h,
                i,
                name.as_mut_ptr(),
                &mut len,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if rc != 0 {
            break;
        }
        out.push(String::from_utf16_lossy(&name[..len as usize]));
    }
    // SAFETY: `h` is an owned registry handle opened by `RegOpenKeyExW` above.
    unsafe { RegCloseKey(h) };
    out
}
