use super::*;
#[cfg(windows)]
use std::ffi::OsStr;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

#[cfg(windows)]
#[test]
fn parses_a_loaded_system_dll() {
    let wide: Vec<u16> = OsStr::new("kernel32.dll")
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 name of loaded system module `kernel32.dll`;
    // `exports`/`code_ranges`/`file_version` reject null pointers safely.
    unsafe {
        let base = GetModuleHandleW(wide.as_ptr()) as *const u8;
        assert!(!base.is_null());
        let table = exports(base).unwrap();
        assert!(
            table.code.len() > 20,
            "only {} code exports",
            table.code.len()
        );
        assert!(table.code.iter().all(|e| !e.addr.is_null()));
        // Every code export lies in one of the code ranges.
        let code = code_ranges(base).unwrap();
        assert!(!code.is_empty());
        assert!(table.code.iter().all(|e| {
            code.iter()
                .any(|&(at, len)| (e.addr as usize) >= at && (e.addr as usize) < at + len)
        }));
        assert!(code_ranges(std::ptr::null()).is_err());
        // Windows' own DLLs carry their version: 10.0.<build>.<revision>.
        let v = file_version(base).expect("kernel32's version");
        assert!(v.starts_with("10.0."), "{v}");
        assert_eq!(v.split('.').count(), 4);
        assert_eq!(file_version(std::ptr::null()), None);
    }
}

#[cfg(windows)]
#[test]
fn reads_and_patches_an_import_slot() {
    // SAFETY: Inspects this test binary's own mapped PE image and rewrites one IAT slot
    // with its existing value.
    unsafe {
        let exe = GetModuleHandleW(std::ptr::null()) as *const u8;
        let imports = imports(exe);
        let imp = imports
            .iter()
            .find(|i| i.dll.eq_ignore_ascii_case("kernel32.dll") && i.name == "GetLastError")
            .or_else(|| {
                imports
                    .iter()
                    .find(|i| i.dll.eq_ignore_ascii_case("kernel32.dll"))
            })
            .expect("test exe imports kernel32");
        let was = imp.slot.read();
        assert_ne!(was, 0);
        assert!(write_slot(imp.slot, was));
        assert_eq!(imp.slot.read(), was);
    }
}

#[test]
fn imports_and_exports_handle_null_and_short_data_directories() {
    #[repr(align(8))]
    struct AlignedPe([u8; 0x300]);
    let mut aligned = AlignedPe([0u8; 0x300]);
    let img = &mut aligned.0;
    let lfanew = 0x80usize;
    img[0..2].copy_from_slice(&0x5a4du16.to_le_bytes());
    img[0x3c..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
    img[lfanew..lfanew + 4].copy_from_slice(&0x4550u32.to_le_bytes());
    let opt = lfanew + 24;
    let (magic, num_dirs_off) = if cfg!(target_pointer_width = "64") {
        (0x20bu16, opt + 108)
    } else {
        (0x10bu16, opt + 92)
    };
    let dirs = num_dirs_off + 4;
    let opt_size = ((dirs + 16) - opt) as u16;
    img[lfanew + 20..lfanew + 22].copy_from_slice(&opt_size.to_le_bytes());
    let img_len = img.len() as u32;
    img[opt..opt + 2].copy_from_slice(&magic.to_le_bytes());
    img[opt + 56..opt + 60].copy_from_slice(&img_len.to_le_bytes());
    // NumberOfRvaAndSizes = 2 (Export + Import only). Put non-zero data at directory 14
    // (where a section header sits in minimal PEs) so COM descriptor probing would misfire.
    img[num_dirs_off..num_dirs_off + 4].copy_from_slice(&2u32.to_le_bytes());
    img[dirs + 14 * 8..dirs + 14 * 8 + 4].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
    // Import directory at RVA 0x200.
    img[dirs + 8..dirs + 12].copy_from_slice(&0x200u32.to_le_bytes());
    img[dirs + 12..dirs + 16].copy_from_slice(&20u32.to_le_bytes());
    img[0x200..0x204].copy_from_slice(&0x240u32.to_le_bytes()); // OriginalFirstThunk
    img[0x20c..0x210].copy_from_slice(&0x260u32.to_le_bytes()); // Name
    img[0x210..0x214].copy_from_slice(&0x250u32.to_le_bytes()); // FirstThunk
    img[0x240..0x244].copy_from_slice(&0x270u32.to_le_bytes());
    img[0x260..0x269].copy_from_slice(b"test.dll\0");
    img[0x272..0x276].copy_from_slice(b"Foo\0");

    // SAFETY: `img` is a local synthetic PE image matching `SizeOfImage = img.len()`.
    unsafe {
        assert!(imports(std::ptr::null()).is_empty());
        assert!(!has_import_dll_prefix(std::ptr::null(), "test"));
        assert!(has_import_dll_prefix(img.as_ptr(), "TEST"));
        assert!(has_import_dll_prefix(img.as_ptr(), "test.dll"));
        assert!(!has_import_dll_prefix(img.as_ptr(), "test.dllx"));
        assert!(!has_import_dll_prefix(img.as_ptr(), "other"));
        let got = imports(img.as_ptr());
        assert_eq!(got.len(), 1);
        assert_eq!(&*got[0].dll, "test.dll");
        assert_eq!(got[0].name, "Foo");

        // With NumberOfRvaAndSizes = 0, non-zero bytes at dirs must not be read as an export directory.
        img[num_dirs_off..num_dirs_off + 4].copy_from_slice(&0u32.to_le_bytes());
        img[dirs..dirs + 4].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        let exp = exports(img.as_ptr()).expect("zero data directories");
        assert!(exp.code.is_empty());
        assert_eq!(file_version(img.as_ptr()), None);
        assert!(!has_import_dll_prefix(img.as_ptr(), "test"));
    }
}

#[test]
fn rejects_out_of_bounds_section_tables_and_truncated_optional_headers() {
    let mut img = vec![0u8; 0x200];
    let lfanew = 0x80usize;
    let coff = lfanew + 4;
    let opt = coff + 20;
    let magic = if cfg!(target_pointer_width = "64") {
        0x20bu16
    } else {
        0x10bu16
    };
    img[0..2].copy_from_slice(&0x5a4du16.to_le_bytes());
    img[0x3c..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
    img[lfanew..lfanew + 4].copy_from_slice(&0x4550u32.to_le_bytes());
    img[coff + 2..coff + 4].copy_from_slice(&4u16.to_le_bytes()); // NumberOfSections = 4
    img[coff + 16..coff + 18].copy_from_slice(&0x180u16.to_le_bytes()); // SizeOfOptionalHeader pushes sections past image_size
    let img_len = img.len() as u32;
    img[opt..opt + 2].copy_from_slice(&magic.to_le_bytes());
    img[opt + 56..opt + 60].copy_from_slice(&img_len.to_le_bytes());

    // SAFETY: `img` is a local synthetic PE image whose `SizeOfImage` equals `img.len()`.
    unsafe {
        assert!(exports(img.as_ptr()).is_err());
        assert!(code_ranges(img.as_ptr()).is_err());

        // Truncated optional header (opt_size < 60) is rejected by all PE parsers.
        img[coff + 16..coff + 18].copy_from_slice(&32u16.to_le_bytes());
        assert!(exports(img.as_ptr()).is_err());
        assert!(code_ranges(img.as_ptr()).is_err());
        assert_eq!(file_version(img.as_ptr()), None);
        assert!(ordinal_imports(img.as_ptr(), "test.dll").is_empty());
        assert!(imports(img.as_ptr()).is_empty());

        // Optional header long enough for SizeOfImage (60) but shorter than data directories
        // must not read bytes past opt + opt_size as NumberOfRvaAndSizes or directory entries.
        let num_dirs_off = if cfg!(target_pointer_width = "64") {
            opt + 108
        } else {
            opt + 92
        };
        let dirs = num_dirs_off + 4;
        img[coff + 2..coff + 4].copy_from_slice(&0u16.to_le_bytes());
        img[coff + 16..coff + 18].copy_from_slice(&60u16.to_le_bytes());
        img[num_dirs_off..num_dirs_off + 4].copy_from_slice(&2u32.to_le_bytes());
        img[dirs..dirs + 4].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        let exp = exports(img.as_ptr()).expect("short opt_size without data dirs");
        assert!(exp.code.is_empty());
        assert_eq!(file_version(img.as_ptr()), None);
        assert!(ordinal_imports(img.as_ptr(), "test.dll").is_empty());
        assert!(imports(img.as_ptr()).is_empty());
    }
}

#[test]
fn rejects_boundary_lfanew_and_oversized_optional_header() {
    let mut img = vec![0u8; 0x1000];
    img[0..2].copy_from_slice(&0x5a4du16.to_le_bytes());

    // SAFETY: `img` is a 4 KiB buffer; all rejected headers fail before reading past 0x1000.
    unsafe {
        // lfanew < 0x40 overlaps the DOS header.
        img[0x3c..0x40].copy_from_slice(&0x3cu32.to_le_bytes());
        assert!(PeImage::parse(img.as_ptr()).is_err());

        // lfanew near end of header page leaves no room for COFF header (lfanew + 24 > 0x1000).
        img[0x3c..0x40].copy_from_slice(&0x0ff0u32.to_le_bytes());
        assert!(PeImage::parse(img.as_ptr()).is_err());

        // lfanew == 0x1000 previously passed `lfanew > 0x1000` check.
        img[0x3c..0x40].copy_from_slice(&0x1000u32.to_le_bytes());
        assert!(PeImage::parse(img.as_ptr()).is_err());

        // u32::MAX must not wrap in checked_add.
        img[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(PeImage::parse(img.as_ptr()).is_err());

        // Valid lfanew whose optional header extends past 0x1000 is rejected.
        let lfanew = 0x0fc0usize;
        let coff = lfanew + 4;
        let opt = coff + 20;
        img[0x3c..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
        img[lfanew..lfanew + 4].copy_from_slice(&0x4550u32.to_le_bytes());
        img[coff + 16..coff + 18].copy_from_slice(&60u16.to_le_bytes()); // opt + 60 = 0x1014 > 0x1000
        img[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        assert!(PeImage::parse(img.as_ptr()).is_err());
    }
}

#[cfg(windows)]
#[test]
fn write_slot_serializes_concurrent_writes_on_readonly_page() {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READONLY,
        VirtualAlloc, VirtualFree, VirtualQuery,
    };

    // SAFETY: Allocates one private 4096-byte read-only page for the duration of this test.
    let page = unsafe {
        VirtualAlloc(
            std::ptr::null(),
            4096,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READONLY,
        )
    };
    assert!(!page.is_null());
    let base = page as usize;

    std::thread::scope(|s| {
        for tid in 0..8usize {
            s.spawn(move || {
                let slot = (base + tid * size_of::<usize>()) as *mut usize;
                for iter in 1..=200usize {
                    let val = (tid << 16) | iter;
                    // SAFETY: Each thread writes its own aligned word inside the 4096-byte page.
                    let ok = unsafe { write_slot(slot, val) };
                    assert!(ok);
                }
            });
        }
    });

    // SAFETY: All writer threads joined above; verifies each slot and releases the page once.
    unsafe {
        for tid in 0..8usize {
            let slot = (base + tid * size_of::<usize>()) as *const usize;
            assert_eq!(slot.read(), (tid << 16) | 200);
        }
        let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        let queried = VirtualQuery(page, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>());
        assert_ne!(queried, 0);
        assert_eq!(mbi.Protect & 0xff, PAGE_READONLY);
        VirtualFree(page, 0, MEM_RELEASE);
    }
}

#[test]
fn write_slot_rejects_null_and_unaligned_pointers() {
    let mut buf = [0usize; 2];
    let unaligned = (buf.as_mut_ptr() as *mut u8).wrapping_add(1) as *mut usize;
    // SAFETY: `write_slot` validates null and alignment before modifying memory.
    unsafe {
        assert!(!write_slot(std::ptr::null_mut(), 0x1234));
        assert!(!write_slot(unaligned, 0x1234));
        assert_eq!(
            write_slot_status(std::ptr::null_mut(), 0x1234),
            WriteSlotStatus::Failed
        );
        assert_eq!(
            write_slot_status(unaligned, 0x1234),
            WriteSlotStatus::Failed
        );
    }
    assert!(WriteSlotStatus::Ok.written());
    assert!(WriteSlotStatus::WrittenRestoreFailed.written());
    assert!(!WriteSlotStatus::Failed.written());
    assert_eq!(buf, [0, 0]);
}

#[test]
fn rejects_bad_dos_nt_and_optional_magics_and_tiny_size_of_image() {
    let mut img = vec![0u8; 0x200];
    let img_len = img.len() as u32;
    let lfanew = 0x80usize;
    let coff = lfanew + 4;
    let opt = coff + 20;
    let magic = if cfg!(target_pointer_width = "64") {
        0x20bu16
    } else {
        0x10bu16
    };

    // SAFETY: `img` is a local 512-byte buffer; every rejected image exits before OOB reads.
    unsafe {
        // Bad DOS magic.
        assert!(PeImage::parse(img.as_ptr()).is_err());

        // Valid DOS magic, bad NT signature.
        img[0..2].copy_from_slice(&0x5a4du16.to_le_bytes());
        img[0x3c..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
        img[lfanew..lfanew + 4].copy_from_slice(&0x1234u32.to_le_bytes());
        assert!(PeImage::parse(img.as_ptr()).is_err());

        // Valid NT signature, wrong optional-header magic.
        img[lfanew..lfanew + 4].copy_from_slice(&0x4550u32.to_le_bytes());
        img[coff + 16..coff + 18].copy_from_slice(&0x70u16.to_le_bytes());
        img[opt..opt + 2].copy_from_slice(&0x0107u16.to_le_bytes());
        img[opt + 56..opt + 60].copy_from_slice(&img_len.to_le_bytes());
        assert!(PeImage::parse(img.as_ptr()).is_err());

        // Correct magic, SizeOfImage smaller than optional header end: parse succeeds but
        // `inside()` bounds keep directory and section reads from accessing past SizeOfImage.
        img[opt..opt + 2].copy_from_slice(&magic.to_le_bytes());
        img[opt + 56..opt + 60].copy_from_slice(&(lfanew as u32).to_le_bytes());
        let parsed = PeImage::parse(img.as_ptr()).expect("parse checks header page only");
        assert!(!parsed.inside(opt, 1));
        assert!(imports(img.as_ptr()).is_empty());

        // Export and import directories pointing beyond SizeOfImage do not read OOB.
        img[opt + 56..opt + 60].copy_from_slice(&img_len.to_le_bytes());
        let num_dirs_off = if cfg!(target_pointer_width = "64") {
            opt + 108
        } else {
            opt + 92
        };
        let dirs = num_dirs_off + 4;
        img[coff + 16..coff + 18].copy_from_slice(&((dirs + 16 - opt) as u16).to_le_bytes());
        img[num_dirs_off..num_dirs_off + 4].copy_from_slice(&2u32.to_le_bytes());
        // Export dir RVA past image end
        img[dirs..dirs + 4].copy_from_slice(&0x900u32.to_le_bytes());
        img[dirs + 4..dirs + 8].copy_from_slice(&40u32.to_le_bytes());
        // Import dir RVA past image end
        img[dirs + 8..dirs + 12].copy_from_slice(&0x900u32.to_le_bytes());
        img[dirs + 12..dirs + 16].copy_from_slice(&20u32.to_le_bytes());
        assert!(exports(img.as_ptr()).is_err());
        assert!(imports(img.as_ptr()).is_empty());
    }
}
