//! Minimal Windows Registry helpers for reading installed game store paths.

use std::ptr;

use peerparty_launcher_rt::os::windows::wide;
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
    if unsafe { RegOpenKeyExW(root(&hive), k.as_ptr(), 0, access, &mut h) } != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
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
    unsafe { RegCloseKey(h) };
    out
}
