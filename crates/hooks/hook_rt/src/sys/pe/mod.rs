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

struct PeImage {
    base: *const u8,
    opt: usize,
    opt_size: usize,
    image_size: usize,
    sections_n: usize,
    dirs_off: usize,
    num_dirs_off: usize,
    wide: bool,
}

impl PeImage {
    /// Parses DOS/COFF/Optional headers of a mapped PE image.
    ///
    /// # Safety
    /// `base` must point to a mapped PE image (or be null) for the duration of the call.
    unsafe fn parse(base: *const u8) -> Result<Self, &'static str> {
        const HEADER_PAGE: usize = 0x1000;
        // SAFETY: Caller guarantees `base` points to a mapped PE image (if non-null).
        unsafe {
            if base.is_null() || u16_at(base, 0) != 0x5a4d {
                return Err("not a PE");
            }
            let lfanew = u32_at(base, 0x3c) as usize;
            let coff = lfanew.checked_add(4).ok_or("not a PE")?;
            let opt = coff.checked_add(20).ok_or("not a PE")?;
            if lfanew < 0x40 || opt > HEADER_PAGE || u32_at(base, lfanew) != 0x4550 {
                return Err("not a PE");
            }
            let sections_n = u16_at(base, coff + 2) as usize;
            let opt_size = u16_at(base, coff + 16) as usize;
            let opt_end = opt.checked_add(opt_size).ok_or("unknown optional header")?;
            if opt_size < 60 || opt_end > HEADER_PAGE {
                return Err("unknown optional header");
            }
            // The data directories start at 96 in PE32 (x86) and 112 in PE32+ (x64).
            let (dirs_off, num_dirs_off, wide) = match u16_at(base, opt) {
                0x20b => (
                    112,
                    opt.checked_add(108).ok_or("unknown optional header")?,
                    true,
                ),
                0x10b => (
                    96,
                    opt.checked_add(92).ok_or("unknown optional header")?,
                    false,
                ),
                _ => return Err("unknown optional header"),
            };
            if opt_size >= dirs_off && num_dirs_off.checked_add(4).is_none_or(|e| e > HEADER_PAGE) {
                return Err("unknown optional header");
            }
            let image_size = u32_at(base, opt + 56) as usize;
            Ok(Self {
                base,
                opt,
                opt_size,
                image_size,
                sections_n,
                dirs_off,
                num_dirs_off,
                wide,
            })
        }
    }

    #[inline]
    fn inside(&self, rva: usize, len: usize) -> bool {
        rva.checked_add(len)
            .is_some_and(|end| end <= self.image_size)
    }

    #[inline]
    fn inside_nz(&self, rva: usize, len: usize) -> bool {
        rva != 0 && self.inside(rva, len)
    }

    fn dirs_offset(&self) -> usize {
        self.opt + self.dirs_off
    }

    fn section_table(&self) -> Result<usize, &'static str> {
        if self.sections_n > 96 {
            return Err("too many sections");
        }
        let sec_off = self.opt + self.opt_size;
        if !self.inside(sec_off, self.sections_n * 40) {
            return Err("section table outside the image");
        }
        Ok(sec_off)
    }

    /// Returns `(start_va, len)` for sections whose characteristics match `pred`.
    ///
    /// # Safety
    /// `self.base` must remain mapped for the duration of the call.
    unsafe fn section_ranges(
        &self,
        pred: impl Fn(u32) -> bool,
    ) -> Result<Vec<(usize, usize)>, &'static str> {
        let sec_off = self.section_table()?;
        let mut out = Vec::new();
        for i in 0..self.sections_n {
            let o = sec_off + i * 40;
            // SAFETY: `section_table()` verified `sec_off + self.sections_n * 40 <= image_size`.
            let (chars, va, vsize, raw) = unsafe {
                (
                    u32_at(self.base, o + 36),
                    u32_at(self.base, o + 12) as usize,
                    u32_at(self.base, o + 8) as usize,
                    u32_at(self.base, o + 16) as usize,
                )
            };
            if !pred(chars) {
                continue;
            }
            let size = vsize.max(raw);
            let end = va.saturating_add(size).min(self.image_size);
            if end > va
                && let Some(start) = (self.base as usize).checked_add(va)
                && start.checked_add(end - va).is_some()
            {
                out.push((start, end - va));
            }
        }
        Ok(out)
    }

    /// Validates native-bitness, non-.NET import directory and returns `(desc_rva, entry_size)`.
    ///
    /// # Safety
    /// `self.base` must remain mapped for the duration of the call.
    unsafe fn import_dir(&self) -> Option<(usize, usize)> {
        // The process's own kind of image only (an AnyCPU assembly's PE32 headers in a
        // 64-bit process, or the reverse, aren't native code here).
        if self.wide != cfg!(target_pointer_width = "64") {
            return None;
        }
        let dirs = self.dirs_offset();
        if self.opt_size < self.dirs_off || !self.inside_nz(self.num_dirs_off, 4) {
            return None;
        }
        // SAFETY: `inside_nz` verified `num_dirs_off + 4 <= image_size`.
        let num_dirs = unsafe { u32_at(self.base, self.num_dirs_off) };
        let dirs_len = (num_dirs as usize).min(16) * 8;
        if num_dirs <= 1
            || self.opt_size < self.dirs_off + dirs_len
            || !self.inside_nz(dirs, dirs_len)
        {
            return None;
        }
        // IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR (14): a .NET image.
        // SAFETY: `inside_nz` verified `dirs + dirs_len <= image_size` and `num_dirs > 14` implies `dirs_len >= 120`.
        if num_dirs > 14 && unsafe { u32_at(self.base, dirs + 14 * 8) } != 0 {
            return None;
        }
        // SAFETY: `num_dirs > 1` and `inside_nz` verified `dirs + 16 <= image_size`.
        let rva = unsafe { u32_at(self.base, dirs + 8) } as usize;
        if !self.inside_nz(rva, 20) {
            return None;
        }
        Some((rva, if self.wide { 8 } else { 4 }))
    }
}

/// `base` is a loaded image (the `DllBase` the loader reported).
///
/// # Safety
/// `base` must point to a mapped PE image in the current process for the duration of the call.
pub unsafe fn exports(base: *const u8) -> Result<ExportTable, &'static str> {
    // SAFETY: Caller guarantees `base` points to a mapped PE image; all header, section,
    // and export-table reads are bounds-checked against `image_size` via `pe.inside`.
    unsafe {
        let pe = PeImage::parse(base)?;
        let dirs = pe.dirs_offset();
        let num_dirs = if pe.opt_size >= pe.dirs_off && pe.inside(pe.num_dirs_off, 4) {
            u32_at(base, pe.num_dirs_off)
        } else {
            0
        };
        let (export_rva, export_size) =
            if num_dirs == 0 || pe.opt_size < pe.dirs_off + 8 || !pe.inside(dirs, 8) {
                (0, 0)
            } else {
                (u32_at(base, dirs), u32_at(base, dirs + 4))
            };
        let sec_off = pe.section_table()?;
        let mut exec_sections: Vec<(u32, u32)> = Vec::with_capacity(pe.sections_n);
        for i in 0..pe.sections_n {
            let o = sec_off + i * 40;
            if u32_at(base, o + 36) & SCN_MEM_EXECUTE == 0 {
                continue;
            }
            let va = u32_at(base, o + 12);
            let vsize = u32_at(base, o + 8);
            let raw = u32_at(base, o + 16);
            let size = vsize.max(raw).max(1);
            exec_sections.push((va, va.saturating_add(size)));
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
        if !pe.inside(export_rva as usize, 40) {
            return Err("export directory outside the image");
        }
        let dir = base.add(export_rva as usize);
        let n_funcs = u32_at(dir, 20);
        let n_names = u32_at(dir, 24);
        if n_names > 100_000 || n_funcs > 100_000 {
            return Err("export table too large");
        }
        let (funcs_rva, names_rva, ords_rva) = (
            u32_at(dir, 28) as usize,
            u32_at(dir, 32) as usize,
            u32_at(dir, 36) as usize,
        );
        if !pe.inside(funcs_rva, n_funcs as usize * 4)
            || !pe.inside(names_rva, n_names as usize * 4)
            || !pe.inside(ords_rva, n_names as usize * 2)
        {
            return Err("export tables outside the image");
        }
        let funcs = base.add(funcs_rva);
        let names = base.add(names_rva);
        let ords = base.add(ords_rva);
        let export_end = export_rva.saturating_add(export_size);
        let mut code = Vec::with_capacity((n_names as usize).min(n_funcs as usize));
        let mut forwarders = 0usize;
        let mut skipped = 0usize;
        for i in 0..n_names as usize {
            let name_rva = u32_at(names, i * 4);
            if name_rva as usize >= pe.image_size {
                skipped += 1;
                continue;
            }
            let name = read_name(base, name_rva as usize, pe.image_size);
            let ord = u16_at(ords, i * 2) as u32;
            if ord >= n_funcs {
                skipped += 1;
                continue;
            }
            let func_rva = u32_at(funcs, ord as usize * 4);
            if func_rva == 0 {
                skipped += 1;
                continue;
            }
            if func_rva >= export_rva && func_rva < export_end {
                forwarders += 1;
                continue;
            }
            let exec = (func_rva as usize) < pe.image_size
                && exec_sections
                    .iter()
                    .any(|&(va, end)| func_rva >= va && func_rva < end);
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
    // SAFETY: Caller guarantees `base` points to a mapped PE image.
    unsafe { PeImage::parse(base)?.section_ranges(|chars| chars & SCN_MEM_EXECUTE != 0) }
}

/// Readable, non-discardable section ranges `(start_va, len)` of a mapped PE image.
///
/// # Safety
/// `base` must point to a mapped PE image in the current process for the duration of the call.
pub unsafe fn data_ranges(base: *const u8) -> Result<Vec<(usize, usize)>, &'static str> {
    const SCN_MEM_READ: u32 = 0x4000_0000;
    const SCN_MEM_DISCARDABLE: u32 = 0x0200_0000;
    // SAFETY: Caller guarantees `base` points to a mapped PE image.
    unsafe {
        PeImage::parse(base)?
            .section_ranges(|chars| chars & SCN_MEM_READ != 0 && chars & SCN_MEM_DISCARDABLE == 0)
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
    // and version-resource reads are bounds-checked against `image_size` via `pe.inside_nz`.
    unsafe {
        let pe = PeImage::parse(base).ok()?;
        let dirs = pe.dirs_offset();
        if pe.opt_size < pe.dirs_off + 24 || !pe.inside_nz(pe.num_dirs_off, 4) {
            return None;
        }
        let num_dirs = u32_at(base, pe.num_dirs_off);
        if num_dirs <= 2 || !pe.inside_nz(dirs + 16, 8) {
            return None;
        }
        // The resource directory is the third data directory.
        let root = u32_at(base, dirs + 16) as usize;
        if !pe.inside_nz(root, 16) {
            return None;
        }
        // One level of the resource tree: the entry with `id` (any for None), as its
        // offset from the root and whether it's another directory.
        let entry = |dir: usize, id: Option<u32>| -> Option<(usize, bool)> {
            let dir_rva = root.checked_add(dir)?;
            if !pe.inside_nz(dir_rva, 16) {
                return None;
            }
            let named = u16_at(base, dir_rva + 12) as usize;
            let ids = u16_at(base, dir_rva + 14) as usize;
            for i in 0..(named + ids).min(4096) {
                let e = dir_rva.checked_add(16 + i * 8)?;
                if !pe.inside_nz(e, 8) {
                    return None;
                }
                let name = u32_at(base, e);
                let to = u32_at(base, e + 4);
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
        if !pe.inside_nz(data_rva, 8) {
            return None;
        }
        let (rva, size) = (
            u32_at(base, data_rva) as usize,
            u32_at(base, data_rva + 4) as usize,
        );
        if !pe.inside_nz(rva, size) {
            return None;
        }
        // VS_VERSIONINFO: its header and key ("VS_VERSION_INFO"), then VS_FIXEDFILEINFO
        // on a 4-byte boundary, which starts with its signature.
        let at = (0..size.min(128).saturating_sub(16))
            .step_by(4)
            .find(|o| u32_at(base, rva + o) == 0xFEEF_04BD)?;
        let ms = u32_at(base, rva + at + 8);
        let ls = u32_at(base, rva + at + 12);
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
    /// Imported DLL name, shared across imports from the same descriptor.
    pub dll: std::sync::Arc<str>,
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
    // SAFETY: Caller guarantees `base` points to a mapped PE image; every descriptor and
    // thunk read is bounds-checked against `image_size` via `pe.inside_nz`.
    unsafe {
        let Ok(pe) = PeImage::parse(base) else {
            return out;
        };
        let Some((mut desc_rva, entry)) = pe.import_dir() else {
            return out;
        };
        for _ in 0..4096 {
            if !pe.inside_nz(desc_rva, 20) {
                break;
            }
            let desc = base.add(desc_rva);
            let (oft, name_rva, ft) = (u32_at(desc, 0), u32_at(desc, 12), u32_at(desc, 16));
            if name_rva == 0 {
                break;
            }
            desc_rva += 20;
            if !pe.inside_nz(name_rva as usize, 1) || !pe.inside_nz(ft as usize, entry) {
                continue;
            }
            if !name_eq_ignore_ascii_case(base, name_rva as usize, pe.image_size, dll_name) {
                continue;
            }
            let lookup = if oft != 0 && pe.inside_nz(oft as usize, entry) {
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
                if !pe.inside_nz(l_rva, entry) || !pe.inside_nz(f_rva, entry) {
                    break;
                }
                let thunk = base.add(l_rva);
                let v = if pe.wide {
                    thunk.cast::<u64>().read_unaligned()
                } else {
                    thunk.cast::<u32>().read_unaligned() as u64
                };
                if v == 0 {
                    break;
                }
                let by_ordinal = if pe.wide { v >> 63 != 0 } else { v >> 31 != 0 };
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

/// Whether the mapped PE image at `base` imports a DLL whose name starts with `prefix`
/// (ASCII case-insensitive), without allocating.
///
/// Uses the same native-bitness, non-.NET, and `SizeOfImage` bounds validation as
/// [`imports`].
///
/// # Safety
/// `base` must point to a mapped PE image in the current process for the duration of the call.
pub unsafe fn has_import_dll_prefix(base: *const u8, prefix: &str) -> bool {
    // SAFETY: Caller guarantees `base` points to a mapped PE image; every descriptor and
    // name read is bounds-checked against `image_size` via `pe.inside_nz`.
    unsafe {
        let Ok(pe) = PeImage::parse(base) else {
            return false;
        };
        let Some((mut desc_rva, entry)) = pe.import_dir() else {
            return false;
        };
        for _ in 0..4096 {
            if !pe.inside_nz(desc_rva, 20) {
                break;
            }
            let desc = base.add(desc_rva);
            let (oft, name_rva, ft) = (u32_at(desc, 0), u32_at(desc, 12), u32_at(desc, 16));
            if name_rva == 0 {
                break;
            }
            desc_rva += 20;
            if oft == 0
                || !pe.inside_nz(name_rva as usize, 1)
                || !pe.inside_nz(oft as usize, entry)
                || !pe.inside_nz(ft as usize, entry)
            {
                continue;
            }
            if name_starts_with_ignore_ascii_case(base, name_rva as usize, pe.image_size, prefix) {
                return true;
            }
        }
    }
    false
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
    // SAFETY: Caller guarantees `base` points to a mapped PE image; every descriptor and
    // thunk read is bounds-checked against `image_size` via `pe.inside_nz`.
    unsafe {
        let Ok(pe) = PeImage::parse(base) else {
            return out;
        };
        let Some((mut desc_rva, entry)) = pe.import_dir() else {
            return out;
        };
        for _ in 0..4096 {
            if !pe.inside_nz(desc_rva, 20) {
                break;
            }
            let desc = base.add(desc_rva);
            let (oft, name_rva, ft) = (u32_at(desc, 0), u32_at(desc, 12), u32_at(desc, 16));
            if name_rva == 0 {
                break;
            }
            desc_rva += 20;
            if oft == 0
                || !pe.inside_nz(name_rva as usize, 1)
                || !pe.inside_nz(oft as usize, entry)
                || !pe.inside_nz(ft as usize, entry)
            {
                continue;
            }
            let dll: std::sync::Arc<str> =
                std::sync::Arc::from(read_name(base, name_rva as usize, pe.image_size));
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
                if !pe.inside_nz(o_rva, entry) || !pe.inside_nz(f_rva, entry) {
                    break;
                }
                let thunk = base.add(o_rva);
                let v = if pe.wide {
                    thunk.cast::<u64>().read_unaligned()
                } else {
                    thunk.cast::<u32>().read_unaligned() as u64
                };
                if v == 0 {
                    break;
                }
                let by_ordinal = if pe.wide { v >> 63 != 0 } else { v >> 31 != 0 };
                if by_ordinal {
                    continue;
                }
                let Some(hint_name_rva) = usize::try_from(v).ok().and_then(|r| r.checked_add(2))
                else {
                    continue;
                };
                if !pe.inside_nz(hint_name_rva, 1) {
                    continue;
                }
                let slot = base.add(f_rva) as *mut usize;
                if !slot.is_aligned() {
                    continue;
                }
                out.push(Import {
                    dll: std::sync::Arc::clone(&dll),
                    name: read_name(base, hint_name_rva, pe.image_size),
                    slot,
                    unbound: v as usize,
                });
            }
        }
    }
    out
}

#[cfg(windows)]
static WRITE_SLOT_LOCK: peerparty_core::sync::traced::Mutex<()> =
    peerparty_core::sync::traced::Mutex::new("rt.pe.write_slot", ());

/// Outcome of an IAT slot write via [`write_slot_status`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteSlotStatus {
    /// Slot was written and the page's original protection was restored.
    Ok,
    /// Slot was written, but restoring the page's original protection failed.
    WrittenRestoreFailed,
    /// Slot was not written (null/unaligned pointer, non-Windows target, or initial `VirtualProtect` failed).
    Failed,
}

impl WriteSlotStatus {
    /// Returns `true` if the replacement pointer was stored in the slot.
    pub fn written(self) -> bool {
        matches!(self, Self::Ok | Self::WrittenRestoreFailed)
    }
}

/// Overwrites one import slot, which normally sits in a read-only page, returning
/// the full [`WriteSlotStatus`] so callers can distinguish a failed restore from a
/// successful write or a failed write.
///
/// Serializes `VirtualProtect` page-permission transitions across threads so two
/// concurrent IAT writes on the same page cannot restore `PAGE_READONLY` while
/// another thread is mid-write (or leave the page permanently writable), and stores
/// the replacement pointer atomically.
///
/// # Safety
/// `slot` must point to a valid, aligned IAT slot in the current process.
pub unsafe fn write_slot_status(slot: *mut usize, value: usize) -> WriteSlotStatus {
    #[cfg(windows)]
    {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
        if slot.is_null() || !slot.is_aligned() {
            return WriteSlotStatus::Failed;
        }
        let _guard = WRITE_SLOT_LOCK.lock();
        // SAFETY: Caller guarantees `slot` is a valid aligned IAT slot (null/alignment checked
        // above); `WRITE_SLOT_LOCK` serializes `VirtualProtect` transitions while storing atomically.
        unsafe {
            let mut old = 0u32;
            if VirtualProtect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old) == 0 {
                return WriteSlotStatus::Failed;
            }
            AtomicUsize::from_ptr(slot).store(value, Ordering::Release);
            let mut restored = 0u32;
            if VirtualProtect(slot.cast(), size_of::<usize>(), old, &mut restored) == 0 {
                crate::log!(
                    "pe::write_slot: failed to restore page protection ({old:#x}) at {slot:p}"
                );
                return WriteSlotStatus::WrittenRestoreFailed;
            }
            WriteSlotStatus::Ok
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (slot, value);
        WriteSlotStatus::Failed
    }
}

/// Overwrites one import slot, which normally sits in a read-only page.
///
/// Returns `true` if the replacement pointer was written. Callers that need to
/// distinguish a page-protection restore failure should use [`write_slot_status`].
///
/// # Safety
/// `slot` must point to a valid, aligned IAT slot in the current process.
pub unsafe fn write_slot(slot: *mut usize, value: usize) -> bool {
    // SAFETY: Forwarded directly to `write_slot_status` with the same contract.
    unsafe { write_slot_status(slot, value) }.written()
}

/// Compares the prefix of the NUL-terminated ASCII name at `rva` (bounded by `size`)
/// against `prefix` without heap allocation.
unsafe fn name_starts_with_ignore_ascii_case(
    base: *const u8,
    rva: usize,
    size: usize,
    prefix: &str,
) -> bool {
    let want = prefix.as_bytes();
    let avail = size.saturating_sub(rva);
    if avail < want.len() {
        return false;
    }
    // SAFETY: Caller guarantees `base` spans `size` mapped bytes and `avail >= want.len()`.
    unsafe {
        for (i, &w) in want.iter().enumerate() {
            let b = base.add(rva + i).read();
            if b == 0 || !b.eq_ignore_ascii_case(&w) {
                return false;
            }
        }
    }
    true
}

/// Compares the NUL-terminated ASCII name at `rva` (bounded by `size` and 512 bytes)
/// against `target` without heap allocation.
unsafe fn name_eq_ignore_ascii_case(
    base: *const u8,
    rva: usize,
    size: usize,
    target: &str,
) -> bool {
    let want = target.as_bytes();
    if want.len() > 512 {
        return false;
    }
    // SAFETY: Caller guarantees `base` spans `size` mapped bytes; loop stops at `size` or 512 bytes.
    unsafe {
        let mut buf = [0u8; 512];
        let mut len = 0;
        for (i, dst) in buf.iter_mut().take(size.saturating_sub(rva)).enumerate() {
            let b = base.add(rva + i).read();
            if b == 0 {
                break;
            }
            *dst = b;
            len += 1;
        }
        buf.get(..len)
            .is_some_and(|got| got.eq_ignore_ascii_case(want))
    }
}

/// The name at `rva`, read no further than the image's `size` (a name left without
/// its NUL in a table still being mapped must not walk into the page after it).
unsafe fn read_name(base: *const u8, rva: usize, size: usize) -> String {
    // SAFETY: Caller guarantees `base` spans `size` mapped bytes; loop stops at `size` or 512 bytes.
    unsafe {
        let mut buf = [0u8; 512];
        let mut len = 0;
        for (i, dst) in buf.iter_mut().take(size.saturating_sub(rva)).enumerate() {
            let b = base.add(rva + i).read();
            if b == 0 {
                break;
            }
            *dst = b;
            len += 1;
        }
        String::from_utf8_lossy(buf.get(..len).unwrap_or(&buf)).into_owned()
    }
}

unsafe fn u16_at(p: *const u8, off: usize) -> u16 {
    // SAFETY: Caller verified `off + 2` stays within the mapped PE image.
    unsafe { p.add(off).cast::<u16>().read_unaligned() }
}

unsafe fn u32_at(p: *const u8, off: usize) -> u32 {
    // SAFETY: Caller verified `off + 4` stays within the mapped PE image.
    unsafe { p.add(off).cast::<u32>().read_unaligned() }
}

#[cfg(test)]
mod tests;
