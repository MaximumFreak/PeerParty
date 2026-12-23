use crate::sys::read::{cstr, readable};

const P: usize = size_of::<usize>();

/// Reads a `usize` from `p` if `readable` confirms the range is mapped.
///
/// # Safety
/// `p` must remain mapped for the duration of the read when `readable(p, P)` succeeds.
unsafe fn word(p: usize) -> Option<usize> {
    // SAFETY: `readable` verified `P` bytes starting at `p`.
    readable(p, P).then(|| unsafe { (p as *const usize).read_unaligned() })
}

/// Reads a `u32` from `p` if `readable` confirms the range is mapped.
///
/// # Safety
/// `p` must remain mapped for the duration of the read when `readable(p, 4)` succeeds.
unsafe fn u32_at(p: usize) -> Option<u32> {
    // SAFETY: `readable` verified 4 bytes starting at `p`.
    readable(p, 4).then(|| unsafe { (p as *const u32).read_unaligned() })
}

/// x64 locators hold image-relative offsets (signature 1, with the locator's own
/// offset to find the image); x86 ones hold pointers (signature 0).
///
/// # Safety
/// `p + field` must remain mapped if `readable` succeeds.
unsafe fn at(p: usize, field: usize, image: usize) -> Option<usize> {
    // SAFETY: caller guarantees mapped RTTI memory checked via `readable` inside `u32_at`.
    let v = unsafe { u32_at(p.checked_add(field)?) }? as usize;
    if cfg!(target_pointer_width = "64") {
        image.checked_add(v)
    } else {
        Some(v)
    }
}

/// The image a locator at `col` belongs to, when `col` is one.
///
/// # Safety
/// `col` and any derived image header address must remain mapped for the read.
unsafe fn locator(col: usize) -> Option<usize> {
    // SAFETY: `u32_at` checks `readable` before reading.
    let sig = unsafe { u32_at(col) }?;
    if cfg!(target_pointer_width = "64") {
        // SAFETY: `u32_at` checks `readable` before reading.
        let own = unsafe { u32_at(col.checked_add(20)?) }? as usize;
        let image = col.checked_sub(own)?;
        (sig == 1
            && readable(image, 2)
            // SAFETY: `readable` verified 2 bytes at `image`.
            && unsafe { (image as *const u16).read_unaligned() } == 0x5A4D)
            .then_some(image)
    } else {
        (sig == 0 && readable(col, 20)).then_some(0)
    }
}

/// Reads a decorated MSVC RTTI type name from `td` when readable.
///
/// # Safety
/// `td + 2 * P` must point to a valid mapped address or unreadable memory rejected by `cstr`.
unsafe fn type_name(td: usize) -> Option<String> {
    let name = cstr(td.checked_add(2 * P)?)?;
    name.starts_with(".?A").then_some(name)
}

/// The decorated names of the object's class and its bases (".?AVSteamUser16@@").
///
/// # Safety
/// `obj` must point to a valid C++ object (or unreadable address rejected by `readable`).
pub unsafe fn class_names(obj: usize) -> Option<Vec<String>> {
    // SAFETY: every memory read is guarded by `readable` inside `word`, `u32_at`, `locator`, and `cstr`.
    unsafe {
        let vt = word(obj)?;
        let col = word(vt.checked_sub(P)?)?;
        let image = locator(col)?;
        let mut out = vec![type_name(at(col, 12, image)?)?];
        let hierarchy = at(col, 16, image)?;
        let n = u32_at(hierarchy.checked_add(8)?)?.min(64) as usize;
        let bases = at(hierarchy, 12, image)?;
        for i in 0..n {
            let entry = at(bases, 4usize.checked_mul(i)?, image)?;
            if let Some(name) = at(entry, 0, image).and_then(|td| type_name(td))
                && !out.contains(&name)
            {
                out.push(name);
            }
        }
        Some(out)
    }
}

/// How many methods the object's vtable has: up to the next vtable's locator. None
/// when that can't be seen (no locator within reach), and on x86, whose locators
/// (signature 0, no offset to themselves) can't be told from other data.
///
/// # Safety
/// `obj` must point to a valid C++ object (or unreadable address rejected by `readable`).
pub unsafe fn vtable_len(obj: usize) -> Option<usize> {
    if cfg!(target_pointer_width = "32") {
        return None;
    }
    // SAFETY: every memory read is guarded by `readable` inside `word` and `locator`.
    unsafe {
        let vt = word(obj)?;
        for i in 0..256usize {
            let e = word(vt.checked_add(i.checked_mul(P)?)?)?;
            if readable(e, 24) && locator(e).is_some() {
                return Some(i);
            }
        }
        None
    }
}
