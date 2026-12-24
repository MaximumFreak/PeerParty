#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_rt::sys::pe;

const MAX_FUZZ_PE_LEN: usize = 64 * 1024;
const MIN_FUZZ_PE_LEN: usize = 0x1100;

fuzz_target!(|data: &[u8]| {
    let copy_len = data.len().min(MAX_FUZZ_PE_LEN);
    let buf_len = copy_len.max(MIN_FUZZ_PE_LEN);
    let mut buf = vec![0u8; buf_len];
    buf[..copy_len].copy_from_slice(&data[..copy_len]);

    // Clamp SizeOfImage in our local copy so every `inside()` check inside `sys::pe`
    // stays strictly within `buf` (the safety precondition of `sys::pe::*`).
    let lfanew = u32::from_le_bytes([buf[0x3c], buf[0x3d], buf[0x3e], buf[0x3f]]) as usize;
    if lfanew <= 0x1000 && lfanew + 84 <= buf.len() {
        let opt = lfanew + 24;
        let size_off = opt + 56;
        let raw_size = u32::from_le_bytes([
            buf[size_off],
            buf[size_off + 1],
            buf[size_off + 2],
            buf[size_off + 3],
        ]) as usize;
        let clamped = raw_size.min(buf.len()) as u32;
        buf[size_off..size_off + 4].copy_from_slice(&clamped.to_le_bytes());
    }

    let base = buf.as_ptr();
    // SAFETY: `buf` is at least `MIN_FUZZ_PE_LEN` (0x1100) bytes long, which covers the DOS
    // header, any `lfanew <= 0x1000`, COFF header, and optional header fields read prior to
    // checking `SizeOfImage`; and `SizeOfImage` is clamped to `<= buf.len()`.
    unsafe {
        let _ = pe::exports(base);
        let _ = pe::code_ranges(base);
        let _ = pe::data_ranges(base);
        let _ = pe::file_version(base);
        let _ = pe::imports(base);
        let _ = pe::ordinal_imports(base, "ws2_32.dll");
    }
});
