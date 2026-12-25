//! Export table of a module that is already mapped. RVAs are applied to the
//! loaded base; this is not a parser for files on disk.

/// A single executable export entry resolved from a mapped PE image.
#[derive(Clone)]
pub struct Export {
    /// Exported symbol name.
    pub name: String,
    /// Virtual address of the exported function in the current process.
    pub addr: *const (),
}

/// Summary of exports parsed from a mapped PE image.
pub struct ExportTable {
    /// Executable code exports found in the image.
    pub code: Vec<Export>,
    /// Number of forwarder exports skipped.
    pub forwarders: usize,
    /// Number of non-executable or malformed exports skipped.
    pub skipped: usize,
}

const SCN_MEM_EXECUTE: u32 = 0x2000_0000;

struct Section {
    va: u32,
    size: u32,
    exec: bool,
}

/// `base` is a loaded image (the `DllBase` the loader reported).
///
/// # Safety
/// `base` must point to a mapped PE image in the current process for the duration of the call.
pub unsafe fn exports(base: *const u8) -> Result<ExportTable, &'static str> {
    // SAFETY: Caller guarantees `base` points to a mapped PE image; all header, section,
    // and export-table reads are bounds-checked against `image_size` via `inside`.
    unsafe {
        if base.is_null() || u16_at(base, 0)? != 0x5a4d {
            return Err("not a PE");
        }
        let lfanew = u32_at(base, 0x3c)? as usize;
        if lfanew > 0x1000 || u32_at(base, lfanew)? != 0x4550 {
            return Err("not a PE");
        }
        let coff = lfanew + 4;
        let sections_n = u16_at(base, coff + 2)? as usize;
        let opt_size = u16_at(base, coff + 16)? as usize;
        let opt = coff + 20;
        if opt_size < 60 {
            return Err("unknown optional header");
        }
        // The data directories start at 96 in PE32 (x86) and 112 in PE32+ (x64).
        let (dirs_off, num_dirs_off) = match u16_at(base, opt)? {
            0x20b => (112, opt + 108),
            0x10b => (96, opt + 92),
            _ => return Err("unknown optional header"),
        };
        let dirs = opt + dirs_off;
        let image_size = u32_at(base, opt + 56)? as usize;
        let inside =
            |rva: usize, len: usize| rva.checked_add(len).is_some_and(|end| end <= image_size);
        let num_dirs = if opt_size >= dirs_off && inside(num_dirs_off, 4) {
            u32_at(base, num_dirs_off)?
        } else {
            0
        };
        let (export_rva, export_size) =
            if num_dirs == 0 || opt_size < dirs_off + 8 || !inside(dirs, 8) {
                (0, 0)
            } else {
                (u32_at(base, dirs)?, u32_at(base, dirs + 4)?)
            };
        if sections_n > 96 {
            return Err("too many sections");
        }
        let sec_off = opt + opt_size;
        if !inside(sec_off, sections_n * 40) {
            return Err("section table outside the image");
        }
        let mut sections = Vec::with_capacity(sections_n);
        for i in 0..sections_n {
            let o = sec_off + i * 40;
            let va = u32_at(base, o + 12)?;
            let vsize = u32_at(base, o + 8)?;
            let raw = u32_at(base, o + 16)?;
            let exec = u32_at(base, o + 36)? & SCN_MEM_EXECUTE != 0;
            sections.push(Section {
                va,
                size: vsize.max(raw).max(1),
                exec,
            });
        }
        if export_rva == 0 {
            return Ok(ExportTable {
                code: Vec::new(),
                forwarders: 0,
                skipped: 0,
            });
        }
        // Every table inside the image (one still being laid out by the loader, or a
        // .NET assembly's, can say otherwise).
        if !inside(export_rva as usize, 40) {
            return Err("export directory outside the image");
        }
        let dir = base.add(export_rva as usize);
        let n_funcs = u32_at(dir, 20)?;
        let n_names = u32_at(dir, 24)?;
        if n_names > 100_000 || n_funcs > 100_000 {
            return Err("export table too large");
        }
        let (funcs_rva, names_rva, ords_rva) = (
            u32_at(dir, 28)? as usize,
            u32_at(dir, 32)? as usize,
            u32_at(dir, 36)? as usize,
        );
        if !inside(funcs_rva, n_funcs as usize * 4)
            || !inside(names_rva, n_names as usize * 4)
            || !inside(ords_rva, n_names as usize * 2)
        {
            return Err("export tables outside the image");
        }
        let funcs = base.add(funcs_rva);
        let names = base.add(names_rva);
        let ords = base.add(ords_rva);
        let export_end = export_rva.saturating_add(export_size);
        let mut code = Vec::new();
        let mut forwarders = 0usize;
        let mut skipped = 0usize;
        for i in 0..n_names as usize {
            let name_rva = u32_at(names, i * 4)?;
            if name_rva as usize >= image_size {
                skipped += 1;
                continue;
            }
            let name = read_name(base, name_rva as usize, image_size);
            let ord = u16_at(ords, i * 2)? as u32;
            if ord >= n_funcs {
                skipped += 1;
                continue;
            }
            let func_rva = u32_at(funcs, ord as usize * 4)?;
            if func_rva == 0 {
                skipped += 1;
                continue;
            }
            if func_rva >= export_rva && func_rva < export_end {
                forwarders += 1;
                continue;
            }
            let exec = (func_rva as usize) < image_size
                && sections
                    .iter()
                    .any(|s| func_rva >= s.va && func_rva < s.va.saturating_add(s.size) && s.exec);
            if !exec {
                skipped += 1;
                continue;
            }
            code.push(Export {
                name,
                addr: base.add(func_rva as usize).cast(),
            });
        }
        Ok(ExportTable {
            code,
            forwarders,
            skipped,
        })
    }
}

/// The executable sections of a loaded image, as (start address, length), clipped to the
/// image: where a function found by its bytes may be (sys/scan.rs).
///
/// # Safety
/// `base` must point to a mapped PE image in the current process for the duration of the call.
pub unsafe fn code_ranges(base: *const u8) -> Result<Vec<(usize, usize)>, &'static str> {
    // SAFETY: Caller guarantees `base` points to a mapped PE image; all header and section
    // reads are bounds-checked against `image_size` via `inside`.
    unsafe {
        if base.is_null() || u16_at(base, 0)? != 0x5a4d {
            return Err("not a PE");
        }
        let lfanew = u32_at(base, 0x3c)? as usize;
        if lfanew > 0x1000 || u32_at(base, lfanew)? != 0x4550 {
            return Err("not a PE");
        }
        let coff = lfanew + 4;
        let sections_n = u16_at(base, coff + 2)? as usize;
        let opt_size = u16_at(base, coff + 16)? as usize;
        let opt = coff + 20;
        if opt_size < 60 || !matches!(u16_at(base, opt)?, 0x10b | 0x20b) {
            return Err("unknown optional header");
        }
        let image_size = u32_at(base, opt + 56)? as usize;
        let inside =
            |rva: usize, len: usize| rva.checked_add(len).is_some_and(|end| end <= image_size);
        if sections_n > 96 {
            return Err("too many sections");
        }
        let sec_off = opt + opt_size;
        if !inside(sec_off, sections_n * 40) {
            return Err("section table outside the image");
        }
        let mut out = Vec::new();
        for i in 0..sections_n {
            let o = sec_off + i * 40;
            if u32_at(base, o + 36)? & SCN_MEM_EXECUTE == 0 {
                continue;
            }
            let va = u32_at(base, o + 12)? as usize;
            let size = (u32_at(base, o + 8)? as usize).max(u32_at(base, o + 16)? as usize);
            let end = va.saturating_add(size).min(image_size);
            if end > va
                && let Some(start) = (base as usize).checked_add(va)
                && start.checked_add(end - va).is_some()
            {
                out.push((start, end - va));
            }
        }
        Ok(out)
    }
}

/// Readable, non-discardable section ranges `(start_va, len)` of a mapped PE image.
///
/// # Safety
/// `base` must point to a mapped PE image in the current process for the duration of the call.
pub unsafe fn data_ranges(base: *const u8) -> Result<Vec<(usize, usize)>, &'static str> {
    const SCN_MEM_READ: u32 = 0x4000_0000;
    const SCN_MEM_DISCARDABLE: u32 = 0x0200_0000;
    // SAFETY: Caller guarantees `base` points to a mapped PE image; all header and section
    // reads are bounds-checked against `image_size` via `inside`.
    unsafe {
        if base.is_null() || u16_at(base, 0)? != 0x5a4d {
            return Err("not a PE");
        }
        let lfanew = u32_at(base, 0x3c)? as usize;
        if lfanew > 0x1000 || u32_at(base, lfanew)? != 0x4550 {
            return Err("not a PE");
        }
        let coff = lfanew + 4;
        let sections_n = u16_at(base, coff + 2)? as usize;
        let opt_size = u16_at(base, coff + 16)? as usize;
        let opt = coff + 20;
        if opt_size < 60 || !matches!(u16_at(base, opt)?, 0x10b | 0x20b) {
            return Err("unknown optional header");
        }
        let image_size = u32_at(base, opt + 56)? as usize;
        let inside =
            |rva: usize, len: usize| rva.checked_add(len).is_some_and(|end| end <= image_size);
        if sections_n > 96 {
            return Err("too many sections");
        }
        let sec_off = opt + opt_size;
        if !inside(sec_off, sections_n * 40) {
            return Err("section table outside the image");
        }
        let mut out = Vec::new();
        for i in 0..sections_n {
            let o = sec_off + i * 40;
            let chars = u32_at(base, o + 36)?;
            if chars & SCN_MEM_READ == 0 || chars & SCN_MEM_DISCARDABLE != 0 {
                continue;
            }
            let va = u32_at(base, o + 12)? as usize;
            let size = (u32_at(base, o + 8)? as usize).max(u32_at(base, o + 16)? as usize);
            let end = va.saturating_add(size).min(image_size);
            if end > va
                && let Some(start) = (base as usize).checked_add(va)
                && start.checked_add(end - va).is_some()
            {
                out.push((start, end - va));
            }
        }
        Ok(out)
    }
}

/// A loaded image's file version (`VS_FIXEDFILEINFO`'s, as "a.b.c.d"), from its version
/// resource: what the hooks file matches a module's build by (config/hooks.rs).
///
/// # Safety
/// `base` must point to a mapped PE image in the current process for the duration of the call.
pub unsafe fn file_version(base: *const u8) -> Option<String> {
    const RT_VERSION: u32 = 16;
    // SAFETY: Caller guarantees `base` points to a mapped PE image; all header, directory,
    // and version-resource reads are bounds-checked against `image_size` via `inside`.
    unsafe {
        if base.is_null() || u16_at(base, 0).ok()? != 0x5a4d {
            return None;
        }
        let lfanew = u32_at(base, 0x3c).ok()? as usize;
        if lfanew > 0x1000 || u32_at(base, lfanew).ok()? != 0x4550 {
            return None;
        }
        let coff = lfanew + 4;
        let opt_size = u16_at(base, coff + 16).ok()? as usize;
        let opt = coff + 20;
        if opt_size < 60 {
            return None;
        }
        let (dirs_off, num_dirs_off) = match u16_at(base, opt).ok()? {
            0x20b => (112, opt + 108),
            0x10b => (96, opt + 92),
            _ => return None,
        };
        let dirs = opt + dirs_off;
        let image_size = u32_at(base, opt + 56).ok()? as usize;
        let inside = |rva: usize, len: usize| {
            rva != 0 && rva.checked_add(len).is_some_and(|end| end <= image_size)
        };
        if opt_size < dirs_off + 24 || !inside(num_dirs_off, 4) {
            return None;
        }
        let num_dirs = u32_at(base, num_dirs_off).ok()?;
        if num_dirs <= 2 || !inside(dirs + 16, 8) {
            return None;
        }
        // The resource directory is the third data directory.
        let root = u32_at(base, dirs + 16).ok()? as usize;
        if !inside(root, 16) {
            return None;
        }
        // One level of the resource tree: the entry with `id` (any for None), as its
        // offset from the root and whether it's another directory.
        let entry = |dir: usize, id: Option<u32>| -> Option<(usize, bool)> {
            let dir_rva = root.checked_add(dir)?;
            if !inside(dir_rva, 16) {
                return None;
            }
            let named = u16_at(base, dir_rva + 12).ok()? as usize;
            let ids = u16_at(base, dir_rva + 14).ok()? as usize;
            for i in 0..(named + ids).min(4096) {
                let e = dir_rva.checked_add(16 + i * 8)?;
                if !inside(e, 8) {
                    return None;
                }
                let name = u32_at(base, e).ok()?;
                let to = u32_at(base, e + 4).ok()?;
                if id.is_none_or(|id| name == id) {
                    return Some(((to & 0x7fff_ffff) as usize, to & 0x8000_0000 != 0));
                }
            }
            None
        };
        let (types, true) = entry(0, Some(RT_VERSION))? else {
            return None;
        };
        let (names, true) = entry(types, None)? else {
            return None;
        };
        let (data, false) = entry(names, None)? else {
            return None;
        };
        let data_rva = root.checked_add(data)?;
        if !inside(data_rva, 8) {
            return None;
        }
        let (rva, size) = (
            u32_at(base, data_rva).ok()? as usize,
            u32_at(base, data_rva + 4).ok()? as usize,
        );
        if !inside(rva, size) {
            return None;
        }
        // VS_VERSIONINFO: its header and key ("VS_VERSION_INFO"), then VS_FIXEDFILEINFO
        // on a 4-byte boundary, which starts with its signature.
        let at = (0..size.min(128).saturating_sub(16))
            .step_by(4)
            .find(|o| u32_at(base, rva + o).ok() == Some(0xFEEF_04BD))?;
        let ms = u32_at(base, rva + at + 8).ok()?;
        let ls = u32_at(base, rva + at + 12).ok()?;
        Some(format!(
            "{}.{}.{}.{}",
            ms >> 16,
            ms & 0xffff,
            ls >> 16,
            ls & 0xffff
        ))
    }
}

/// A named import entry discovered in a mapped PE image's IAT.
pub struct Import {
    /// Imported DLL name.
    pub dll: String,
    /// Imported function name.
    pub name: String,
    /// The import address table entry the loader filled in.
    pub slot: *mut usize,
    /// What the slot holds until the loader binds it (the import name table's entry).
    pub unbound: usize,
}

/// An ordinal import entry discovered in a mapped PE image's IAT.
pub struct OrdinalImport {
    /// Imported ordinal number.
    pub ordinal: u16,
    /// Pointer to the import address table slot for this ordinal.
    pub slot: *mut usize,
}

/// Imports of `dll_name` (case-insensitive) from a loaded image, including ordinal imports.
///
/// # Safety
/// `base` must point to a mapped PE image in the current process for the duration of the call.
pub unsafe fn ordinal_imports(base: *const u8, dll_name: &str) -> Vec<OrdinalImport> {
    let mut out = Vec::new();
    if base.is_null() {
        return out;
    }
    // SAFETY: Caller guarantees `base` points to a mapped PE image; every descriptor and
    // thunk read is bounds-checked against `SizeOfImage` via `inside`.
    unsafe {
        let Ok(lfanew) = u32_at(base, 0x3c) else {
            return out;
        };
        let lfanew = lfanew as usize;
        if u16_at(base, 0).ok() != Some(0x5a4d)
            || lfanew > 0x1000
            || u32_at(base, lfanew).ok() != Some(0x4550)
        {
            return out;
        }
        let coff = lfanew + 4;
        let Ok(opt_size) = u16_at(base, coff + 16).map(|s| s as usize) else {
            return out;
        };
        let opt = coff + 20;
        if opt_size < 60 {
            return out;
        }
        let (dirs_off, num_dirs_off, wide) = match u16_at(base, opt) {
            Ok(0x20b) => (112, opt + 108, true),
            Ok(0x10b) => (96, opt + 92, false),
            _ => return out,
        };
        let dirs = opt + dirs_off;
        if wide != cfg!(target_pointer_width = "64") {
            return out;
        }
        let Ok(size) = u32_at(base, opt + 56).map(|s| s as usize) else {
            return out;
        };
        let inside = |rva: usize, len: usize| {
            rva != 0 && rva.checked_add(len).is_some_and(|end| end <= size)
        };
        if opt_size < dirs_off || !inside(num_dirs_off, 4) {
            return out;
        }
        let Ok(num_dirs) = u32_at(base, num_dirs_off) else {
            return out;
        };
        let dirs_len = (num_dirs as usize).min(16) * 8;
        if num_dirs <= 1 || opt_size < dirs_off + dirs_len || !inside(dirs, dirs_len) {
            return out;
        }
        if num_dirs > 14 && u32_at(base, dirs + 14 * 8).is_ok_and(|r| r != 0) {
            return out;
        }
        let Ok(rva) = u32_at(base, dirs + 8) else {
            return out;
        };
        if !inside(rva as usize, 20) {
            return out;
        }
        let entry = if wide { 8 } else { 4 };
        let mut desc_rva = rva as usize;
        for _ in 0..4096 {
            if !inside(desc_rva, 20) {
                break;
            }
            let desc = base.add(desc_rva);
            let (Ok(oft), Ok(name_rva), Ok(ft)) =
                (u32_at(desc, 0), u32_at(desc, 12), u32_at(desc, 16))
            else {
                break;
            };
            if name_rva == 0 {
                break;
            }
            desc_rva += 20;
            if !inside(name_rva as usize, 1) || !inside(ft as usize, entry) {
                continue;
            }
            let dll = read_name(base, name_rva as usize, size);
            if !dll.eq_ignore_ascii_case(dll_name) {
                continue;
            }
            let lookup = if oft != 0 && inside(oft as usize, entry) {
                oft
            } else {
                ft
            };
            for i in 0..65536usize {
                let Some(off) = i.checked_mul(entry) else {
                    break;
                };
                let (Some(l_rva), Some(f_rva)) = (
                    (lookup as usize).checked_add(off),
                    (ft as usize).checked_add(off),
                ) else {
                    break;
                };
                if !inside(l_rva, entry) || !inside(f_rva, entry) {
                    break;
                }
                let thunk = base.add(l_rva);
                let v = if wide {
                    thunk.cast::<u64>().read_unaligned()
                } else {
                    thunk.cast::<u32>().read_unaligned() as u64
                };
                if v == 0 {
                    break;
                }
                let by_ordinal = if wide { v >> 63 != 0 } else { v >> 31 != 0 };
                let slot = base.add(f_rva) as *mut usize;
                if by_ordinal && slot.is_aligned() {
                    out.push(OrdinalImport {
                        ordinal: (v & 0xffff) as u16,
                        slot,
                    });
                }
            }
        }
    }
    out
}

/// Named imports of a loaded image. Ordinal imports and images without an import name
/// table are skipped, and so are .NET images (a COM descriptor directory): their native
/// imports are only mscoree's entry point, and while .NET loads one (from the loader's
/// load notification) it can still have the 32-bit headers of an AnyCPU assembly or be
/// half laid out, and reading it faulted inside .NET's own exception handling (a .NET
/// apphost program crashed at start under the swap). Every table read stays inside the
/// image's SizeOfImage.
///
/// # Safety
/// `base` must point to a mapped PE image in the current process for the duration of the call.
pub unsafe fn imports(base: *const u8) -> Vec<Import> {
    let mut out = Vec::new();
    if base.is_null() {
        return out;
    }
    // SAFETY: Caller guarantees `base` points to a mapped PE image; every descriptor and
    // thunk read is bounds-checked against `SizeOfImage` via `inside`.
    unsafe {
        let Ok(lfanew) = u32_at(base, 0x3c) else {
            return out;
        };
        let lfanew = lfanew as usize;
        if u16_at(base, 0).ok() != Some(0x5a4d)
            || lfanew > 0x1000
            || u32_at(base, lfanew).ok() != Some(0x4550)
        {
            return out;
        }
        let coff = lfanew + 4;
        let Ok(opt_size) = u16_at(base, coff + 16).map(|s| s as usize) else {
            return out;
        };
        let opt = coff + 20;
        if opt_size < 60 {
            return out;
        }
        let (dirs_off, num_dirs_off, wide) = match u16_at(base, opt) {
            Ok(0x20b) => (112, opt + 108, true),
            Ok(0x10b) => (96, opt + 92, false),
            _ => return out,
        };
        let dirs = opt + dirs_off;
        // The process's own kind of image only (an AnyCPU assembly's PE32 headers in a
        // 64-bit process, or the reverse, aren't native code here).
        if wide != cfg!(target_pointer_width = "64") {
            return out;
        }
        let Ok(size) = u32_at(base, opt + 56).map(|s| s as usize) else {
            return out;
        };
        let inside = |rva: usize, len: usize| {
            rva != 0 && rva.checked_add(len).is_some_and(|end| end <= size)
        };
        if opt_size < dirs_off || !inside(num_dirs_off, 4) {
            return out;
        }
        let Ok(num_dirs) = u32_at(base, num_dirs_off) else {
            return out;
        };
        let dirs_len = (num_dirs as usize).min(16) * 8;
        if num_dirs <= 1 || opt_size < dirs_off + dirs_len || !inside(dirs, dirs_len) {
            return out;
        }
        // IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR (14): a .NET image.
        if num_dirs > 14 && u32_at(base, dirs + 14 * 8).is_ok_and(|r| r != 0) {
            return out;
        }
        let Ok(rva) = u32_at(base, dirs + 8) else {
            return out;
        };
        if !inside(rva as usize, 20) {
            return out;
        }
        let entry = if wide { 8 } else { 4 };
        let mut desc_rva = rva as usize;
        for _ in 0..4096 {
            if !inside(desc_rva, 20) {
                break;
            }
            let desc = base.add(desc_rva);
            let (Ok(oft), Ok(name_rva), Ok(ft)) =
                (u32_at(desc, 0), u32_at(desc, 12), u32_at(desc, 16))
            else {
                break;
            };
            if name_rva == 0 {
                break;
            }
            desc_rva += 20;
            if oft == 0
                || !inside(name_rva as usize, 1)
                || !inside(oft as usize, entry)
                || !inside(ft as usize, entry)
            {
                continue;
            }
            let dll = read_name(base, name_rva as usize, size);
            for i in 0..65536usize {
                let Some(off) = i.checked_mul(entry) else {
                    break;
                };
                let (Some(o_rva), Some(f_rva)) = (
                    (oft as usize).checked_add(off),
                    (ft as usize).checked_add(off),
                ) else {
                    break;
                };
                if !inside(o_rva, entry) || !inside(f_rva, entry) {
                    break;
                }
                let thunk = base.add(o_rva);
                let v = if wide {
                    thunk.cast::<u64>().read_unaligned()
                } else {
                    thunk.cast::<u32>().read_unaligned() as u64
                };
                if v == 0 {
                    break;
                }
                let by_ordinal = if wide { v >> 63 != 0 } else { v >> 31 != 0 };
                if by_ordinal {
                    continue;
                }
                let Some(hint_name_rva) = usize::try_from(v).ok().and_then(|r| r.checked_add(2))
                else {
                    continue;
                };
                if !inside(hint_name_rva, 1) {
                    continue;
                }
                let slot = base.add(f_rva) as *mut usize;
                if !slot.is_aligned() {
                    continue;
                }
                out.push(Import {
                    dll: dll.clone(),
                    name: read_name(base, hint_name_rva, size),
                    slot,
                    unbound: v as usize,
                });
            }
        }
    }
    out
}

#[cfg(windows)]
static WRITE_SLOT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Overwrites one import slot, which normally sits in a read-only page.
///
/// Serializes `VirtualProtect` page-permission transitions across threads so two
/// concurrent IAT writes on the same page cannot restore `PAGE_READONLY` while
/// another thread is mid-write (or leave the page permanently writable), and stores
/// the replacement pointer atomically.
///
/// # Safety
/// `slot` must point to a valid, aligned IAT slot in the current process.
pub unsafe fn write_slot(slot: *mut usize, value: usize) -> bool {
    #[cfg(windows)]
    {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
        if slot.is_null() || !slot.is_aligned() {
            return false;
        }
        let _guard = WRITE_SLOT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: Caller guarantees `slot` is a valid aligned IAT slot (null/alignment checked
        // above); `WRITE_SLOT_LOCK` serializes `VirtualProtect` transitions while storing atomically.
        unsafe {
            let mut old = 0u32;
            if VirtualProtect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old) == 0 {
                return false;
            }
            AtomicUsize::from_ptr(slot).store(value, Ordering::Release);
            VirtualProtect(slot.cast(), size_of::<usize>(), old, &mut old);
            true
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (slot, value);
        false
    }
}

/// The name at `rva`, read no further than the image's `size` (a name left without
/// its NUL in a table still being mapped must not walk into the page after it).
unsafe fn read_name(base: *const u8, rva: usize, size: usize) -> String {
    // SAFETY: Caller guarantees `base` spans `size` mapped bytes; loop stops at `size` or 512 bytes.
    unsafe {
        let mut out = Vec::new();
        for i in 0..512.min(size.saturating_sub(rva)) {
            let b = base.add(rva + i).read();
            if b == 0 {
                break;
            }
            out.push(b);
        }
        String::from_utf8_lossy(&out).into_owned()
    }
}

unsafe fn u16_at(p: *const u8, off: usize) -> Result<u16, &'static str> {
    // SAFETY: Caller verified `off + 2` stays within the mapped PE image.
    unsafe { Ok(p.add(off).cast::<u16>().read_unaligned()) }
}

unsafe fn u32_at(p: *const u8, off: usize) -> Result<u32, &'static str> {
    // SAFETY: Caller verified `off + 4` stays within the mapped PE image.
    unsafe { Ok(p.add(off).cast::<u32>().read_unaligned()) }
}

#[cfg(test)]
mod tests;
