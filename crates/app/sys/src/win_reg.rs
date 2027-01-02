//! Minimal safe Windows Registry helpers.

use std::ptr;

use peerparty_rt::os::windows::wide;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_ALL_ACCESS, KEY_READ, KEY_WOW64_32KEY,
    REG_DWORD as WIN_REG_DWORD, REG_OPTION_NON_VOLATILE, RRF_RT_REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegEnumKeyExW, RegEnumValueW, RegGetValueW,
    RegOpenKeyExW, RegSetValueExW,
};

/// Registry value type for a 32-bit little-endian integer (`REG_DWORD`).
pub const REG_DWORD: u32 = WIN_REG_DWORD;

/// Predefined Windows Registry hive.
pub enum Hive {
    /// `HKEY_CURRENT_USER`.
    User,
    /// `HKEY_LOCAL_MACHINE` (read from the 32-bit view where launchers write).
    Machine,
}

fn root(h: &Hive) -> HKEY {
    match h {
        Hive::User => HKEY_CURRENT_USER,
        Hive::Machine => HKEY_LOCAL_MACHINE,
    }
}

/// Owned handle to an open Windows Registry key. Closed automatically on drop.
pub struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned registry handle opened by `RegOpenKeyExW` or `RegCreateKeyExW`.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

const ERROR_MORE_DATA: u32 = 234;

fn decode_reg_string(buf: &[u16], len_bytes: u32) -> String {
    let units = buf
        .get(..(len_bytes as usize / 2).min(buf.len()))
        .unwrap_or(&[]);
    String::from_utf16_lossy(units.strip_suffix(&[0]).unwrap_or(units))
}

fn read_reg_string(
    hkey: HKEY,
    subkey: *const u16,
    value: *const u16,
    flags: u32,
) -> Option<String> {
    let mut stack = [0u16; 256];
    let mut len = (stack.len() * 2) as u32;
    // SAFETY: `hkey` is a valid key handle/root, `subkey`/`value` are null or NUL-terminated
    // UTF-16 strings, and `stack` holds `len` bytes matching `stack.len() * 2`.
    let rc = unsafe {
        RegGetValueW(
            hkey,
            subkey,
            value,
            flags,
            ptr::null_mut(),
            stack.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if rc == 0 {
        return Some(decode_reg_string(&stack, len));
    }
    if rc != ERROR_MORE_DATA {
        return None;
    }
    let mut heap = vec![0u16; (len as usize).div_ceil(2).max(256)];
    len = (heap.len() * 2) as u32;
    // SAFETY: Same preconditions as above; `heap` holds `len` bytes matching `heap.len() * 2`.
    let rc = unsafe {
        RegGetValueW(
            hkey,
            subkey,
            value,
            flags,
            ptr::null_mut(),
            heap.as_mut_ptr().cast(),
            &mut len,
        )
    };
    (rc == 0).then(|| decode_reg_string(&heap, len))
}

impl RegKey {
    /// Opens an existing subkey under `hive` for reading (32-bit view for `Hive::Machine`).
    pub fn open_read(hive: Hive, path: &str) -> Option<Self> {
        let mut h: HKEY = ptr::null_mut();
        let k = wide(path);
        let access = KEY_READ
            | if matches!(hive, Hive::Machine) {
                KEY_WOW64_32KEY
            } else {
                0
            };
        // SAFETY: `k` is a NUL-terminated UTF-16 string and `h` is a valid out-parameter.
        let rc = unsafe { RegOpenKeyExW(root(&hive), k.as_ptr(), 0, access, &mut h) };
        (rc == 0).then_some(Self(h))
    }

    /// Reads a `REG_SZ` string value directly from this already-open key handle.
    pub fn get_string(&self, value: &str) -> Option<String> {
        let v = wide(value);
        read_reg_string(self.0, ptr::null(), v.as_ptr(), RRF_RT_REG_SZ)
    }

    /// Opens an existing subkey under `HKEY_CURRENT_USER` for reading.
    pub fn open_hkcu_read(path: &str) -> Option<Self> {
        let mut h: HKEY = ptr::null_mut();
        let k = wide(path);
        // SAFETY: `k` is a NUL-terminated UTF-16 string and `h` is a valid out-parameter.
        let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, k.as_ptr(), 0, KEY_READ, &mut h) };
        (rc == 0).then_some(Self(h))
    }

    /// Creates or opens a subkey under `HKEY_CURRENT_USER` with full access.
    pub fn create_hkcu(path: &str) -> Option<Self> {
        let mut h: HKEY = ptr::null_mut();
        let k = wide(path);
        // SAFETY: `k` is a NUL-terminated UTF-16 string and `h` is a valid out-parameter.
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                k.as_ptr(),
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                ptr::null(),
                &mut h,
                ptr::null_mut(),
            )
        };
        (rc == 0).then_some(Self(h))
    }

    /// Opens a direct child subkey for reading.
    pub fn open_subkey_read(&self, name: &str) -> Option<Self> {
        let mut sh: HKEY = ptr::null_mut();
        let k = wide(name);
        // SAFETY: `self.0` is open, `k` is NUL-terminated UTF-16, and `sh` is a valid out-parameter.
        let rc = unsafe { RegOpenKeyExW(self.0, k.as_ptr(), 0, KEY_READ, &mut sh) };
        (rc == 0).then_some(Self(sh))
    }

    /// Creates or opens a direct child subkey with full access.
    pub fn create_subkey(&self, name: &str) -> Option<Self> {
        let mut sh: HKEY = ptr::null_mut();
        let k = wide(name);
        // SAFETY: `self.0` is open, `k` is NUL-terminated UTF-16, and `sh` is a valid out-parameter.
        let rc = unsafe {
            RegCreateKeyExW(
                self.0,
                k.as_ptr(),
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                ptr::null(),
                &mut sh,
                ptr::null_mut(),
            )
        };
        (rc == 0).then_some(Self(sh))
    }

    /// Enumerates all `(name, type_code, raw_bytes)` values directly on this key.
    pub fn enum_values(&self) -> Vec<(String, u32, Vec<u8>)> {
        const MAX_VALUE_BYTES: u32 = 16 * 1024 * 1024;
        const MAX_NAME_UNITS: usize = 16384;
        let mut out = Vec::new();
        let mut name = vec![0u16; 256];
        let mut i = 0;
        loop {
            let mut name_len = name.len() as u32;
            let mut kind = 0u32;
            let mut len = 0u32;
            // SAFETY: `self.0` is an open registry key and `name` holds `name_len` UTF-16 units.
            let rc = unsafe {
                RegEnumValueW(
                    self.0,
                    i,
                    name.as_mut_ptr(),
                    &mut name_len,
                    ptr::null(),
                    &mut kind,
                    ptr::null_mut(),
                    &mut len,
                )
            };
            if rc == ERROR_MORE_DATA && name.len() < MAX_NAME_UNITS {
                name.resize((name.len() * 2).min(MAX_NAME_UNITS), 0);
                continue;
            }
            if rc != 0 {
                break;
            }
            if len > MAX_VALUE_BYTES {
                i += 1;
                continue;
            }
            let mut data = vec![0u8; len as usize];
            name_len = name.len() as u32;
            // SAFETY: `self.0` is an open registry key, `name` holds `name_len` UTF-16 units,
            // and `data` holds `len` bytes.
            let mut rc = unsafe {
                RegEnumValueW(
                    self.0,
                    i,
                    name.as_mut_ptr(),
                    &mut name_len,
                    ptr::null(),
                    &mut kind,
                    data.as_mut_ptr(),
                    &mut len,
                )
            };
            if rc == ERROR_MORE_DATA && len <= MAX_VALUE_BYTES {
                if name_len as usize >= name.len() && name.len() < MAX_NAME_UNITS {
                    name.resize((name.len() * 2).min(MAX_NAME_UNITS), 0);
                }
                data.resize(len as usize, 0);
                name_len = name.len() as u32;
                // SAFETY: `self.0` is an open registry key, `name` holds `name_len` UTF-16
                // units, and `data` was resized to `len` bytes.
                rc = unsafe {
                    RegEnumValueW(
                        self.0,
                        i,
                        name.as_mut_ptr(),
                        &mut name_len,
                        ptr::null(),
                        &mut kind,
                        data.as_mut_ptr(),
                        &mut len,
                    )
                };
            }
            if rc == 0 {
                data.truncate(len as usize);
                out.push((
                    String::from_utf16_lossy(name.get(..name_len as usize).unwrap_or(&[])),
                    kind,
                    data,
                ));
            }
            i += 1;
        }
        out
    }

    /// Enumerates the names of all direct subkeys of this key.
    pub fn enum_subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: `self.0` is an open registry key and `name` holds `len` UTF-16 code units.
            let rc = unsafe {
                RegEnumKeyExW(
                    self.0,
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
            out.push(String::from_utf16_lossy(
                name.get(..len as usize).unwrap_or(&[]),
            ));
        }
        out
    }

    /// Sets a named value on this key using the given Windows registry type code and raw bytes.
    pub fn set_value(&self, name: &str, kind: u32, data: &[u8]) -> bool {
        let Ok(data_len) = u32::try_from(data.len()) else {
            return false;
        };
        let n = wide(name);
        // SAFETY: `self.0` is open, `n` is NUL-terminated UTF-16, and `data` spans `data_len` bytes.
        let rc = unsafe { RegSetValueExW(self.0, n.as_ptr(), 0, kind, data.as_ptr(), data_len) };
        rc == 0
    }
}

const RRF_SUBKEY_WOW6432KEY: u32 = 0x0002_0000;

/// Reads a `REG_SZ` string value. Machine keys are read from the 32-bit view (where launchers write).
pub fn reg_string(hive: Hive, key: &str, value: &str) -> Option<String> {
    let k = wide(key);
    let v = wide(value);
    let flags = RRF_RT_REG_SZ
        | if matches!(hive, Hive::Machine) {
            RRF_SUBKEY_WOW6432KEY
        } else {
            0
        };
    read_reg_string(root(&hive), k.as_ptr(), v.as_ptr(), flags)
}

/// Lists the names of a key's direct subkeys. Machine keys are read from the 32-bit view.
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
    RegKey(h).enum_subkeys()
}

/// Deletes a key and its entire subtree under `HKEY_CURRENT_USER`, if present.
pub fn delete_hkcu_tree(path: &str) {
    let k = wide(path);
    // SAFETY: `k` is a NUL-terminated UTF-16 key name under `HKEY_CURRENT_USER`.
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, k.as_ptr());
        RegDeleteKeyW(HKEY_CURRENT_USER, k.as_ptr());
    }
}
