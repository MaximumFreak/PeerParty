#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_hook_rt::sys::pe;

const MAX_FUZZ_PE_LEN: usize = 64 * 1024;
const MIN_FUZZ_PE_LEN: usize = 0x1100;

fuzz_target!(|data: &[u8]| {
    let copy_len = data.len().min(MAX_FUZZ_PE_LEN);
    let buf_len = copy_len.max(MIN_FUZZ_PE_LEN);
    let mut buf = vec![0u8; buf_len];
    if let (Some(dst), Some(src)) = (buf.get_mut(..copy_len), data.get(..copy_len)) {
        dst.copy_from_slice(src);
    }

    // Clamp SizeOfImage in our local copy so every `inside()` check inside `sys::pe`
    // stays strictly within `buf` (the safety precondition of `sys::pe::*`).
    let lfanew = buf
        .get(0x3c..0x40)
        .and_then(|s| <[u8; 4]>::try_from(s).ok())
        .map_or(0, |b| u32::from_le_bytes(b) as usize);
    if lfanew <= 0x1000 && lfanew + 84 <= buf.len() {
        let opt = lfanew + 24;
        let size_off = opt + 56;
        let buf_total = buf.len();
        if let Some(size_field) = buf.get_mut(size_off..size_off + 4)
            && let Ok(raw_bytes) = <[u8; 4]>::try_from(&*size_field)
        {
            let raw_size = u32::from_le_bytes(raw_bytes) as usize;
            let clamped = raw_size.min(buf_total) as u32;
            size_field.copy_from_slice(&clamped.to_le_bytes());
        }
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
