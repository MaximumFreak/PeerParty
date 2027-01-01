//! DirectInput data format parsing (`DIDATAFORMAT`), standard joystick layouts, and axis ranges.

use std::sync::{Arc, OnceLock};

use super::abi::{DIPROP_RANGE, DataFormat, ObjFormat, PropRange};
use super::state::{Dev, Format, Obj, What, update_dev};
use crate::input::slot;

/// Which object `o` of a data format is: by its GUID (X axis ... POV, button), else by
/// its type (`DIDFT_AXIS`, `DIDFT_POV`, `DIDFT_BUTTON`), numbered in order.
pub(super) fn parse_format(f: &DataFormat) -> Option<Format> {
    if f.objs.is_null()
        || f.num_objs > 1024
        || f.data_size > 64 * 1024
        || (f.obj_size as usize) < size_of::<ObjFormat>()
    {
        return None;
    }
    let mut objs = Vec::with_capacity(f.num_objs as usize);
    let (mut axes, mut sliders, mut povs, mut buttons) = (0u8, 0u8, 0u8, 0u8);
    // DIJOYSTATE2 repeats the 8 axis GUIDs for velocity, acceleration, and force;
    // record only the first (position) occurrence of each axis so buffered reads do
    // not emit duplicate events for the same axis.
    let mut seen_axes = 0u8;
    for i in 0..f.num_objs as usize {
        // SAFETY: `f.objs` is non-null, `i < f.num_objs <= 1024`, and `f.obj_size >= size_of::<ObjFormat>()`,
        // matching the `DIDATAFORMAT::rgodf` array contract passed to `SetDataFormat`.
        let o = unsafe { &*((f.objs as usize + i * f.obj_size as usize) as *const ObjFormat) };
        let data1 = if o.guid.is_null() {
            None
        } else {
            // SAFETY: `o.guid` is non-null and points to a `GUID` whose first field is a `u32` (`Data1`).
            Some(unsafe { o.guid.cast::<u32>().read_unaligned() })
        };
        let what = match data1 {
            Some(0xA36D02E0) => Some(What::Axis(0)),
            Some(0xA36D02E1) => Some(What::Axis(1)),
            Some(0xA36D02E2) => Some(What::Axis(2)),
            Some(0xA36D02F4) => Some(What::Axis(3)),
            Some(0xA36D02F5) => Some(What::Axis(4)),
            Some(0xA36D02E3) => Some(What::Axis(5)),
            Some(0xA36D02E4) => {
                sliders = sliders.saturating_add(1);
                Some(What::Axis(5 + sliders.min(2)))
            }
            Some(0xA36D02F2) => Some(What::Pov(0)),
            Some(0xA36D02F0) => Some(What::Button(0)),
            Some(_) => None,
            // DIDFT_AXIS, DIDFT_BUTTON, DIDFT_POV.
            None if o.ty & 0x3 != 0 => Some(What::Axis(8)),
            None if o.ty & 0xC != 0 => Some(What::Button(0)),
            None if o.ty & 0x10 != 0 => Some(What::Pov(0)),
            None => None,
        };
        let what = match what {
            // Any axis: the next one not named yet, in X ... Rz order.
            Some(What::Axis(8)) => {
                while axes < 8 && (seen_axes & (1 << axes)) != 0 {
                    axes += 1;
                }
                (axes < 8).then_some(What::Axis(axes))
            }
            Some(What::Axis(n)) if n < 8 && (seen_axes & (1 << n)) != 0 => None,
            Some(What::Pov(_)) => {
                povs = povs.saturating_add(1);
                Some(What::Pov(povs - 1))
            }
            Some(What::Button(_)) => {
                buttons = buttons.saturating_add(1);
                Some(What::Button(buttons - 1))
            }
            w => w,
        };
        let width = if matches!(what, Some(What::Button(_))) {
            1
        } else {
            4
        };
        if let Some(what) = what
            && o.ofs
                .checked_add(width)
                .is_some_and(|end| end <= f.data_size)
        {
            if let What::Axis(n) = what
                && n < 8
            {
                seen_axes |= 1 << n;
            }
            objs.push(Obj { ofs: o.ofs, what });
        }
    }
    Some(Format {
        size: f.data_size,
        objs,
    })
}

/// Whether `raw` / `parsed` matches DirectInput's relative mouse data format
/// (`c_dfDIMouse`: 16 bytes, 7 objects; or `c_dfDIMouse2`: 20 bytes, 11 objects —
/// relative X/Y/Z axes at offsets 0/4/8 and 4 or 8 buttons at 12..16/20, no POVs).
pub(super) fn is_mouse_format(raw: &DataFormat, parsed: &Format) -> bool {
    const DIDF_RELAXIS: u32 = 0x2;
    let expected_btns = match parsed.size {
        16 => 4u8,
        20 => 8u8,
        _ => return false,
    };
    if raw.flags & DIDF_RELAXIS == 0 {
        return false;
    }
    let mut axes = 0u8;
    let mut buttons = 0u16;
    for o in &parsed.objs {
        match o.what {
            What::Axis(a @ 0..=2) if o.ofs == u32::from(a) * 4 => axes |= 1 << a,
            What::Button(b) if b < expected_btns && o.ofs == 12 + u32::from(b) => {
                buttons |= 1 << b;
            }
            _ => return false,
        }
    }
    axes == 0b111 && buttons == ((1u16 << expected_btns) - 1)
}

/// Whether `parsed` matches DirectInput's 256-key keyboard format (`c_dfDIKeyboard`).
pub(super) fn is_keyboard_format(parsed: &Format) -> bool {
    parsed.size == 256
        && parsed.objs.len() == 256
        && parsed
            .objs
            .iter()
            .all(|o| matches!(o.what, What::Button(_)))
}

/// DirectInput's standard joystick format of `size` bytes (`DIJOYSTATE`, 80, or
/// `DIJOYSTATE2`, 272): eight axes, four hats, then 32 or 128 buttons.
pub(super) fn standard_joystick(size: u32) -> Option<Arc<Format>> {
    static SMALL: OnceLock<Arc<Format>> = OnceLock::new();
    static LARGE: OnceLock<Arc<Format>> = OnceLock::new();
    let (cell, buttons) = match size {
        80 => (&SMALL, 32),
        272 => (&LARGE, 128),
        _ => return None,
    };
    Some(
        cell.get_or_init(|| Arc::new(build_standard_joystick(size, buttons)))
            .clone(),
    )
}

fn build_standard_joystick(size: u32, buttons: u32) -> Format {
    let mut objs: Vec<Obj> = (0..8)
        .map(|i| Obj {
            ofs: i * 4,
            what: What::Axis(i as u8),
        })
        .collect();
    objs.extend((0..4).map(|i| Obj {
        ofs: 32 + i * 4,
        what: What::Pov(i as u8),
    }));
    objs.extend((0..buttons).map(|i| Obj {
        ofs: 48 + i,
        what: What::Button(i as u8),
    }));
    Format { size, objs }
}

/// Each axis's `(min, max)` (`DIPROP_RANGE`, by offset), None for the rest.
fn ranges_of(this: usize, f: &Format) -> Vec<Option<(i32, i32)>> {
    type GetProperty = unsafe extern "system" fn(usize, usize, *mut PropRange) -> i32;
    // SAFETY: `this` is a live `IDirectInputDevice8` COM pointer whose vtable slot 5 is `GetProperty`.
    let get: GetProperty = unsafe { std::mem::transmute(slot(this, 5)) };
    f.objs
        .iter()
        .map(|o| {
            if !matches!(o.what, What::Axis(_)) {
                return None;
            }
            // DIPH_BYOFFSET.
            let mut r = PropRange {
                size: 24,
                header_size: 16,
                obj: o.ofs,
                how: 1,
                min: 0,
                max: 0,
            };
            // SAFETY: `this` is a live `IDirectInputDevice8` pointer and `&mut r` is a valid initialized `DIPROPRANGE`.
            (unsafe { get(this, DIPROP_RANGE, &mut r) } >= 0 && r.max > r.min)
                .then_some((r.min, r.max))
        })
        .collect()
}

pub(super) fn format_of(d: &Dev, size: u32) -> Option<Arc<Format>> {
    d.format
        .clone()
        .filter(|f| f.size == size)
        .or_else(|| standard_joystick(size))
}

pub(super) fn ranges_for(d: &Dev, f: &Format) -> Arc<[Option<(i32, i32)>]> {
    if let Some(r) = d.ranges.as_ref().filter(|r| r.len() == f.objs.len()) {
        return r.clone();
    }
    let r: Arc<[Option<(i32, i32)>]> = ranges_of(d.this, f).into();
    update_dev(d.this, |k| k.ranges = Some(r.clone()));
    r
}
