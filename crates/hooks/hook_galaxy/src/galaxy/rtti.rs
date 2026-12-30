//! Galaxy DLL PE header parsing, SDK version detection, MSVC RTTI slot counting, and layout lookup.

use std::sync::atomic::Ordering;

use super::{Iface, LAYOUTS, Layout, MODULE, ROW, vt};
use crate::log;
use crate::sys::vtable::Names;

/// Reads and validates a mapped PE header, returning `(opt_off, count, opt_size, image_size)`.
fn pe_header(base: usize) -> Option<(usize, usize, usize, usize)> {
    // SAFETY: `base` is the mapped Galaxy DLL base address recorded by `attach`; header offsets are bounds-checked before reading.
    unsafe {
        if base == 0 || (base as *const u16).read_unaligned() != 0x5a4d {
            return None;
        }
        let lfanew = (base.checked_add(0x3c)? as *const u32).read_unaligned() as usize;
        if lfanew > 0x1000 {
            return None;
        }
        let nt = base.checked_add(lfanew)?;
        if (nt as *const u32).read_unaligned() != 0x4550 {
            return None;
        }
        let count = (nt.checked_add(6)? as *const u16).read_unaligned() as usize;
        let opt_size = (nt.checked_add(20)? as *const u16).read_unaligned() as usize;
        if count > 96 || opt_size < 60 {
            return None;
        }
        let opt_off = lfanew.checked_add(24)?;
        let opt = base.checked_add(opt_off)?;
        if !matches!((opt as *const u16).read_unaligned(), 0x10b | 0x20b) {
            return None;
        }
        let image_size = (opt.checked_add(56)? as *const u32).read_unaligned() as usize;
        if image_size == 0
            || image_size > isize::MAX as usize
            || base.checked_add(image_size).is_none()
            || opt_off.checked_add(opt_size).is_none_or(|e| e > image_size)
        {
            return None;
        }
        Some((opt_off, count, opt_size, image_size))
    }
}

fn image(base: usize) -> &'static [u8] {
    let Some((_, _, _, image_size)) = pe_header(base) else {
        return &[];
    };
    // SAFETY: `pe_header` verified the mapped PE image spans `[base, base + image_size)`.
    unsafe { std::slice::from_raw_parts(base as *const u8, image_size) }
}

/// (rva, size, characteristics) of each section.
fn sections(base: usize) -> Vec<(usize, usize, u32)> {
    let Some((opt_off, count, opt_size, image_size)) = pe_header(base) else {
        return Vec::new();
    };
    let Some(sec_off) = opt_off.checked_add(opt_size) else {
        return Vec::new();
    };
    let Some(table_len) = count.checked_mul(40) else {
        return Vec::new();
    };
    if sec_off
        .checked_add(table_len)
        .is_none_or(|e| e > image_size)
    {
        return Vec::new();
    }
    let Some(first) = base.checked_add(sec_off) else {
        return Vec::new();
    };
    // SAFETY: `sec_off + count * 40 <= image_size` ensures all section header reads stay inside the mapped PE image.
    unsafe {
        (0..count)
            .map(|i| {
                let s = first + i * 40;
                let size = ((s + 8) as *const u32).read_unaligned() as usize;
                let rva = ((s + 12) as *const u32).read_unaligned() as usize;
                let ch = ((s + 36) as *const u32).read_unaligned();
                (rva, size, ch)
            })
            .collect()
    }
}

/// Where `needle` first is in `hay` (the scan stops there).
pub(super) fn find_first(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The DLL's file version (1.152.6 for Galaxy 1.152.6.0), from its VS_FIXEDFILEINFO.
fn file_version(base: usize) -> Option<(u32, u32, u32)> {
    let img = image(base);
    let at = find_first(img, &0xFEEF_04BDu32.to_le_bytes())?;
    let ms = u32::from_le_bytes(img.get(at + 8..at + 12)?.try_into().ok()?);
    let ls = u32::from_le_bytes(img.get(at + 12..at + 16)?.try_into().ok()?);
    Some((ms >> 16, ms & 0xffff, ls >> 16))
}

/// The newest SDK in vt::VERSIONS that isn't newer than the DLL.
pub(super) fn row_for(version: (u32, u32, u32)) -> Option<usize> {
    vt::VERSIONS.iter().rposition(|(v, ..)| *v <= version)
}

pub(super) fn row() -> Option<usize> {
    // No Galaxy DLL found yet: nothing to read, and nothing to remember.
    let base = MODULE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    *ROW.get_or_init(|| {
        let version = file_version(base)?;
        let row = row_for(version);
        let (a, b, c) = version;
        match row {
            Some(r) => {
                if let Some(&((x, y, z), ..)) = vt::VERSIONS.get(r) {
                    log!("galaxy SDK {a}.{b}.{c}: layouts of SDK {x}.{y}.{z}");
                }
            }
            None => {
                log!("galaxy SDK {a}.{b}.{c} is older than any layout peerparty has: left alone");
            }
        }
        row
    })
}

/// The SDK version PeerParty is using layouts for.
pub(super) fn sdk() -> (u32, u32, u32) {
    row()
        .and_then(|r| vt::VERSIONS.get(r))
        .map_or((0, 0, 0), |v| v.0)
}

/// A ListenerType's value in this SDK.
pub(super) fn listener_type(name: &str) -> Option<u32> {
    let idx = vt::VERSIONS.get(row()?)?.2 as usize;
    let enums = vt::LISTENER_TYPES.get(idx)?;
    enums.iter().position(|n| *n == name).map(|i| i as u32)
}

/// The slot count of `galaxy::api::<class>`'s own vtable in the DLL at `base`, through
/// MSVC RTTI: type descriptor ".?AV<class>@api@galaxy@@", its complete object locator,
/// the vtable that points at it.
pub(super) fn rtti_slots(base: usize, class: &str) -> Option<usize> {
    let img = image(base);
    let ptr = size_of::<usize>();
    let name = format!(".?AV{class}@api@galaxy@@\0");
    let at = find_first(img, name.as_bytes())?;
    let td = at.checked_sub(2 * ptr)?;
    let secs = sections(base);
    let data: Vec<(usize, usize)> = secs
        .iter()
        .filter(|s| s.2 & 0x4000_0000 != 0 && s.2 & 0x2000_0000 == 0)
        .map(|s| (s.0, s.1))
        .collect();
    let code: Vec<(usize, usize)> = secs
        .iter()
        .filter(|s| s.2 & 0x2000_0000 != 0)
        .map(|s| (s.0, s.1))
        .collect();
    let rd32 = |o: usize| {
        img.get(o..o + 4)
            .and_then(|s| s.try_into().ok())
            .map_or(0, |b| u32::from_le_bytes(b) as usize)
    };
    let rdp = |o: usize| {
        if ptr == 8 {
            img.get(o..o + 8)
                .and_then(|s| s.try_into().ok())
                .map_or(0, |b| u64::from_le_bytes(b) as usize)
        } else {
            rd32(o)
        }
    };
    let is_code = |va: usize| {
        va >= base
            && code.iter().any(|(r, s)| {
                base.checked_add(*r)
                    .and_then(|lo| lo.checked_add(*s).map(|hi| (lo..hi).contains(&va)))
                    .unwrap_or(false)
            })
    };
    // The locator: x64 has signature 1 and image-relative fields, x86 signature 0 and
    // addresses.
    let mut col = None;
    'find: for (r, s) in &data {
        let end = r.saturating_add(*s).min(img.len());
        let mut o = *r;
        while o.saturating_add(24) <= end {
            let sig = rd32(o);
            let offset = rd32(o + 4);
            let td_field = rd32(o + 12);
            let hit = if ptr == 8 {
                sig == 1 && offset == 0 && td_field == td && rd32(o + 20) == o
            } else {
                sig == 0 && offset == 0 && td_field == base.wrapping_add(td)
            };
            if hit {
                col = Some(o);
                break 'find;
            }
            o += 4;
        }
    }
    let col_va = base.checked_add(col?)?;
    for (r, s) in &data {
        let end = r.saturating_add(*s).min(img.len());
        let mut o = *r;
        while o.saturating_add(ptr) <= end && o.saturating_add(2 * ptr) <= img.len() {
            if rdp(o) == col_va {
                let mut n = 0usize;
                while let Some(next_end) = n
                    .checked_add(2)
                    .and_then(|k| k.checked_mul(ptr))
                    .and_then(|d| o.checked_add(d))
                {
                    if next_end > img.len() || !is_code(rdp(o + ptr * (n + 1))) {
                        break;
                    }
                    n += 1;
                }
                return Some(n);
            }
            o += ptr;
        }
    }
    None
}

pub(super) fn layout(iface: Iface) -> Option<(Names, usize, usize)> {
    let mut layouts = crate::sys::lock(&LAYOUTS);
    let got = layouts.entry(iface).or_insert_with(|| {
        let r = row()?;
        let at = vt::CLASSES.iter().position(|c| *c == iface.class())?;
        let index = *vt::VERSIONS.get(r)?.1.get(at)?;
        if index < 0 {
            return None;
        }
        let names = iface.layout_at(index as usize);
        let base = MODULE.load(Ordering::Relaxed);
        match rtti_slots(base, iface.class()) {
            Some(n) if n == names.len() => Some(Layout { certain: n, names, slots: n }),
            None => Some(Layout { certain: names.len(), names, slots: names.len() }),
            Some(n) => {
                if let Some(near) = nearby_layout(r, at, iface.table(), n) {
                    log!(
                        "galaxy {}: this DLL has {n} slots, the SDK's headers {}: a nearby SDK's {n}-slot layout fits",
                        iface.class(),
                        names.len()
                    );
                    return Some(Layout { certain: n, names: near, slots: n });
                }
                // IUser's first methods (SignedIn, GetGalaxyID) are the same in every version.
                let certain = if iface == Iface::User { 3 } else { 0 };
                log!(
                    "galaxy {}: this DLL has {n} slots, the SDK's headers {}: {}",
                    iface.class(),
                    names.len(),
                    if certain > 0 { "only its first methods are answered" } else { "left alone" }
                );
                (certain > 0).then_some(Layout { certain, names, slots: n.max(names.len()) })
            }
        }
    });
    got.as_ref().map(|l| (l.names, l.certain, l.slots))
}

/// A DLL between two SDKs whose headers PeerParty has (1.152.10, between 1.152.9 and
/// 1.152.11) can have a class as the next one has it: the layout with the DLL's own slot
/// count from the same x.y series, newer versions first, then older.
pub(super) fn nearby_layout(
    row: usize,
    at: usize,
    table: &'static [&'static [u16]],
    slots: usize,
) -> Option<Names> {
    let (series, ..) = *vt::VERSIONS.get(row)?;
    let same = |r: &usize| {
        vt::VERSIONS
            .get(*r)
            .is_some_and(|(v, ..)| (v.0, v.1) == (series.0, series.1))
    };
    let newer = (row + 1..vt::VERSIONS.len()).take_while(same);
    let older = (0..row).rev().take_while(same);
    newer
        .chain(older)
        .filter_map(|r| vt::VERSIONS.get(r)?.1.get(at).copied())
        .filter(|i| *i >= 0)
        .filter_map(|i| table.get(i as usize).copied())
        .map(|s| Names::new(vt::NAMES, s))
        .find(|names| names.len() == slots)
}

pub(super) fn slot_of(iface: Iface, name: &str) -> Option<usize> {
    let (names, certain, _) = layout(iface)?;
    names
        .iter()
        .position(|n| *n == name)
        .filter(|i| *i < certain)
}
