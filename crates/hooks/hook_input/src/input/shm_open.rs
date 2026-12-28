//! Win32 file-mapping and shared-file openers for the virtual input SHM block.

use peerparty_protocol::input_shm::{INPUT_BLOCK_SIZE, InputHeader};
use peerparty_protocol::transport::ShmBacking;

/// Maps an input SHM block (read-write when allowed, so the hook can write `CursorChannel`
/// feedback, falling back to read-only) and verifies its size and `PPIN` magic.
pub(super) fn open(name: &str) -> Option<(usize, usize, bool)> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let (base, file_size, writable) = match ShmBacking::parse(name) {
        Some(ShmBacking::FileMmap { path }) => map_file(&path)?,
        Some(ShmBacking::WinMapping { name: mapping }) => open_mapping(&mapping)?,
        None => open_mapping(name)?,
    };
    if base == 0 {
        return None;
    }
    // SAFETY: `MEMORY_BASIC_INFORMATION` is a plain Win32 struct where all-zero is valid.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `base` is non-null mapped address and `info` has exact struct size.
    let got = unsafe {
        VirtualQuery(
            base as *const _,
            &mut info,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    let size = if got == 0 {
        0
    } else {
        info.RegionSize.min(file_size)
    };
    // SAFETY: mapped and readable for `size` bytes.
    let header = unsafe { InputHeader::from_raw(base as *const u8, size) };
    if !header.is_some_and(InputHeader::valid_magic) {
        // SAFETY: `base` was mapped by `MapViewOfFile` above and is not yet published.
        unsafe {
            windows_sys::Win32::System::Memory::UnmapViewOfFile(
                windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: base as *mut _,
                },
            );
        }
        return None;
    }
    Some((base, size, writable))
}

fn open_mapping(name: &str) -> Option<(usize, usize, bool)> {
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, OpenFileMappingW,
    };
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let (map, access, writable) = {
        // SAFETY: `wide` is NUL-terminated UTF-16.
        let rw = unsafe { OpenFileMappingW(FILE_MAP_READ | FILE_MAP_WRITE, 0, wide.as_ptr()) };
        if !rw.is_null() {
            (rw, FILE_MAP_READ | FILE_MAP_WRITE, true)
        } else {
            (
                // SAFETY: `wide` is NUL-terminated UTF-16.
                unsafe { OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr()) },
                FILE_MAP_READ,
                false,
            )
        }
    };
    if map.is_null() {
        return None;
    }
    // SAFETY: `map` is a valid file mapping handle returned by `OpenFileMappingW`.
    let view = unsafe { MapViewOfFile(map, access, 0, 0, 0) };
    // SAFETY: `map` is no longer needed once mapped.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(map) };
    Some((view.Value as usize, usize::MAX, writable))
}

fn map_file(path: &str) -> Option<(usize, usize, bool)> {
    let path = crate::sys::wine::windows_path(path);
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileSizeEx, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_READONLY,
        PAGE_READWRITE,
    };
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let (file, writable) = {
        // SAFETY: `wide` is NUL-terminated UTF-16 and all handle/security args are null.
        let rw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if rw != INVALID_HANDLE_VALUE {
            (rw, true)
        } else {
            // SAFETY: `wide` is NUL-terminated UTF-16 and all handle/security args are null.
            let ro = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    std::ptr::null_mut(),
                )
            };
            (ro, false)
        }
    };
    if file == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut len = 0i64;
    // SAFETY: `file` is a valid file handle and `len` is a writable stack out-pointer.
    let sized = unsafe { GetFileSizeEx(file, &mut len) } != 0 && len >= INPUT_BLOCK_SIZE as i64;
    let map = if sized {
        // SAFETY: `file` is valid and `sized` verified its length covers `INPUT_BLOCK_SIZE`.
        unsafe {
            CreateFileMappingW(
                file,
                std::ptr::null(),
                if writable {
                    PAGE_READWRITE
                } else {
                    PAGE_READONLY
                },
                0,
                0,
                std::ptr::null(),
            )
        }
    } else {
        std::ptr::null_mut()
    };
    // SAFETY: `file` is no longer needed once the mapping is created (or failed).
    unsafe { CloseHandle(file) };
    if map.is_null() {
        return None;
    }
    // SAFETY: `map` is a valid file mapping handle returned by `CreateFileMappingW`.
    let view = unsafe {
        MapViewOfFile(
            map,
            if writable {
                FILE_MAP_READ | FILE_MAP_WRITE
            } else {
                FILE_MAP_READ
            },
            0,
            0,
            0,
        )
    };
    // SAFETY: `map` is no longer needed once mapped.
    unsafe { CloseHandle(map) };
    Some((
        view.Value as usize,
        usize::try_from(len).unwrap_or(usize::MAX),
        writable,
    ))
}
