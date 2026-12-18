//! DirectInput8 / legacy DirectInput COM ABI function types, constants, and `#[repr(C)]` layouts.
//!
//! All struct layouts and `extern "system"` signatures match the Windows DirectInput SDK
//! verbatim across both x86 (`i686-pc-windows-msvc`) and x64 (`x86_64-pc-windows-msvc`).

use crate::input::guid;

pub(super) type Create =
    unsafe extern "system" fn(isize, u32, *const [u8; 16], *mut usize, usize) -> i32;
pub(super) type CreateLegacy = unsafe extern "system" fn(isize, u32, *mut usize, usize) -> i32;
pub(super) type GetClassObject =
    unsafe extern "system" fn(*const [u8; 16], *const [u8; 16], *mut usize) -> i32;
pub(super) type CreateInstance =
    unsafe extern "system" fn(usize, usize, *const [u8; 16], *mut usize) -> i32;
pub(super) type CreateDevice =
    unsafe extern "system" fn(usize, *const [u8; 16], *mut usize, usize) -> i32;
pub(super) type EnumDevices = unsafe extern "system" fn(usize, u32, usize, usize, u32) -> i32;
pub(super) type DevRelease = unsafe extern "system" fn(usize) -> u32;
pub(super) type DevSetProperty = unsafe extern "system" fn(usize, usize, *const u8) -> i32;
pub(super) type DevGetState = unsafe extern "system" fn(usize, u32, *mut u8) -> i32;
pub(super) type DevGetData = unsafe extern "system" fn(usize, u32, *mut u8, *mut u32, u32) -> i32;
pub(super) type DevSetDataFormat = unsafe extern "system" fn(usize, *const DataFormat) -> i32;
pub(super) type DevSetCooperativeLevel = unsafe extern "system" fn(usize, isize, u32) -> i32;
pub(super) type DevCreateEffect =
    unsafe extern "system" fn(usize, *const [u8; 16], *const u8, *mut usize, usize) -> i32;
pub(super) type DevSendCommand = unsafe extern "system" fn(usize, u32) -> i32;

pub(super) const E_FAIL: i32 = 0x8000_4005_u32 as i32;
pub(super) const DIERR_DEVICENOTREG: i32 = 0x8004_0154_u32 as i32;
pub(super) const DIERR_UNSUPPORTED: i32 = 0x8000_4001_u32 as i32;
pub(super) const DIGDD_PEEK: u32 = 1;
/// `MAKEDIPROP(4)`: `DIPROP_RANGE`; `MAKEDIPROP(12)`: `DIPROP_GUIDANDPATH`.
pub(super) const DIPROP_RANGE: usize = 4;
pub(super) const DIPROP_GUIDANDPATH: usize = 12;
/// `DIDEVICEOBJECTDATA`: offset, data, time stamp, sequence, then the app's value.
pub(super) const EVENT_MIN: usize = 16;

pub(super) const IID_W: [u8; 16] = guid(
    0xBF798031,
    0x483A,
    0x4DA2,
    [0xAA, 0x99, 0x5D, 0x64, 0xED, 0x36, 0x97, 0x00],
);
pub(super) const IID_A: [u8; 16] = guid(
    0xBF798030,
    0x483A,
    0x4DA2,
    [0xAA, 0x99, 0x5D, 0x64, 0xED, 0x36, 0x97, 0x00],
);
pub(super) const CLSID_DIRECTINPUT8: [u8; 16] = guid(
    0x25E609E4,
    0xB259,
    0x11CF,
    [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00],
);
pub(super) const IID_ICLASSFACTORY: [u8; 16] = guid(
    0x00000001,
    0x0000,
    0x0000,
    [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
);
pub(super) const GUID_SYS_KEYBOARD: [u8; 16] = guid(
    0x6F1D2B61,
    0xD5A0,
    0x11CF,
    [0xBF, 0xC7, 0x44, 0x45, 0x53, 0x54, 0x00, 0x00],
);

pub(super) const DISCL_EXCLUSIVE: u32 = 0x1;
pub(super) const DISCL_NONEXCLUSIVE: u32 = 0x2;
pub(super) const DISCL_FOREGROUND: u32 = 0x4;
pub(super) const DISCL_BACKGROUND: u32 = 0x8;
pub(super) const DISCL_NOWINKEY: u32 = 0x10;

/// `DIDATAFORMAT`.
#[repr(C)]
pub(super) struct DataFormat {
    pub(super) size: u32,
    pub(super) obj_size: u32,
    pub(super) flags: u32,
    pub(super) data_size: u32,
    pub(super) num_objs: u32,
    pub(super) objs: *const ObjFormat,
}

/// `DIOBJECTDATAFORMAT`.
#[repr(C)]
pub(super) struct ObjFormat {
    pub(super) guid: *const [u8; 16],
    pub(super) ofs: u32,
    pub(super) ty: u32,
    pub(super) flags: u32,
}

/// `DIPROPGUIDANDPATH`: `DIPROPHEADER`, the class GUID and the device's interface path.
#[repr(C)]
pub(super) struct PropPath {
    pub(super) size: u32,
    pub(super) header_size: u32,
    pub(super) obj: u32,
    pub(super) how: u32,
    pub(super) class: [u8; 16],
    pub(super) path: [u16; 260],
}

/// `DIPROPRANGE`: `DIPROPHEADER` (size, header size, object, how) and the range.
#[repr(C)]
pub(super) struct PropRange {
    pub(super) size: u32,
    pub(super) header_size: u32,
    pub(super) obj: u32,
    pub(super) how: u32,
    pub(super) min: i32,
    pub(super) max: i32,
}
