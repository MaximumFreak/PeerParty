//! Struct layouts, enum constants, process-heap helpers, and message builder for Vivox core 5.27.1.

use windows_sys::Win32::System::Memory::{GetProcessHeap, HEAP_ZERO_MEMORY, HeapAlloc, HeapFree};

macro_rules! consts {
    ($ty:ty: $($(#[$m:meta])* $name:ident = $val:expr),* $(,)?) => { $($(#[$m])* pub(super) const $name: $ty = $val;)* };
}

// vx_message_base_t / vx_{req,resp,evt}_base_t
consts!(usize: MSG_TYPE = 0x00, MSG_CREATE_TIME = 0x08, REQ_TYPE = 0x18, RESP_TYPE = 0x18,
    RESP_RETURN_CODE = 0x1c, RESP_STATUS_CODE = 0x20, RESP_REQUEST = 0x30, EVT_TYPE = 0x18,
    /// Room for the biggest struct used (set_3d_position ends at 0x130).
    REQ_SIZE = 0x200, MSG_SIZE = 0x100);
consts!(i32: MSG_REQUEST = 1, MSG_RESPONSE = 2, MSG_EVENT = 3);

/// vx_event_type.
pub(super) mod evt {
    macro_rules! evt_consts {
        ($ty:ty: $($name:ident = $val:expr),* $(,)?) => { $(pub(in super::super) const $name: $ty = $val;)* };
    }
    evt_consts!(i32: ACCOUNT_LOGIN_STATE_CHANGE = 2, MEDIA_STREAM_UPDATED = 20,
        TEXT_STREAM_UPDATED = 21, SESSION_REMOVED = 25, PARTICIPANT_ADDED = 26,
        PARTICIPANT_REMOVED = 27, PARTICIPANT_UPDATED = 28, AUDIO_DEVICE_HOT_SWAP = 41,
        CONNECTION_STATE_CHANGED = 53);
}

// States, error codes (VX_E_*), vx_get_message results, vx_control_communications_operation
consts!(i32: LOGGED_OUT = 0, LOGGED_IN = 1, LOGGING_IN = 2, LOGGING_OUT = 3,
    MEDIA_DISCONNECTED = 1, MEDIA_CONNECTED = 2, MEDIA_CONNECTING = 6, MEDIA_DISCONNECTING = 7,
    TEXT_DISCONNECTED = 0, TEXT_CONNECTED = 1, CONNECTION_CONNECTED = 1,
    E_SUCCESS = 0, E_NO_EXIST = 0x3e9, E_INVALID_ARGUMENT = 0x3f0, E_NOT_INITIALIZED = 0x3f4,
    E_ALREADY_INITIALIZED = 0x43d, GET_MESSAGE_AVAILABLE = 0, GET_MESSAGE_NO_MESSAGE = -1,
    COMMS_BLOCK = 0, COMMS_UNBLOCK = 1, COMMS_LIST = 2, COMMS_CLEAR = 3,
    DEVICE_SPECIFIC = 0, DEVICE_DEFAULT_SYSTEM = 1, DEVICE_DEFAULT_COMMUNICATION = 3);

// Request fields (grouped by struct).
consts!(usize:
    CONNECTOR_CREATE_HANDLE = 0xa8,
    LOGIN_DISPLAYNAME = 0x38, LOGIN_ACCOUNT_HANDLE = 0x78, LOGIN_ACCT_NAME = 0x80,
    LOGOUT_ACCOUNT_HANDLE = 0x30,
    ADD_GROUP = 0x30, ADD_URI = 0x38, ADD_CONNECT_AUDIO = 0x50, ADD_CONNECT_TEXT = 0x5c, ADD_SESSION = 0x68, ADD_ACCOUNT = 0x78,
    REMOVE_SESSION = 0x30, TX_SESSION = 0x30, DEVICE_SPECIFIER = 0x30, LEVEL = 0x30,
    POS_SESSION = 0x30, POS_SPEAKER = 0x38, POS_LISTENER = 0xb0, POS_LISTENER_AT = 0xe0, POS_LISTENER_UP = 0xf8,
    MUTE_LEVEL = 0x38, RENDER_VOLUME_SESSION = 0x30, RENDER_VOLUME = 0x38,
    MUTE_FOR_ME_SESSION = 0x30, MUTE_FOR_ME_URI = 0x38, MUTE_FOR_ME_MUTE = 0x40,
    VOLUME_FOR_ME_SESSION = 0x30, VOLUME_FOR_ME_URI = 0x38, VOLUME_FOR_ME_VOLUME = 0x40,
    COMMS_OPERATION = 0x38, COMMS_USER_URIS = 0x40);

// Response & vx_device_t fields.
consts!(usize:
    CONNECTOR_RESP_HANDLE = 0x40, CONNECTOR_RESP_VERSION = 0x48,
    COMMS_RESP_BLOCKED_URIS = 0x40, SET_DEVICE_RESP_OPEN = 0x40,
    DEVICES_COUNT = 0x40, DEVICES_LIST = 0x48, DEVICES_CURRENT = 0x50,
    DEVICES_EFFECTIVE = 0x58, DEVICES_DEFAULT = 0x60, DEVICES_DEFAULT_COMMUNICATION = 0x68,
    DEVICE_ID = 0x00, DEVICE_NAME = 0x08, DEVICE_TYPE = 0x10, DEVICE_SIZE = 0x18);

// Event fields (grouped by struct).
consts!(usize:
    LOGIN_EVT_STATE = 0x28, LOGIN_EVT_ACCOUNT = 0x30,
    CONNECTION_EVT_STATE = 0x28, CONNECTION_EVT_ACCOUNT = 0x30,
    EVT_GROUP = 0x28, EVT_SESSION = 0x30, MEDIA_EVT_STATE = 0x48,
    TEXT_EVT_ENABLED = 0x38, TEXT_EVT_STATE = 0x3c, REMOVED_EVT_URI = 0x38, PART_URI = 0x38,
    PART_ADDED_ACCOUNT = 0x40, PART_ADDED_DISPLAY_NAME = 0x48, PART_ADDED_DISPLAYNAME = 0x68, PART_ADDED_CURRENT_USER = 0x80,
    PART_REMOVED_ACCOUNT = 0x40, PART_REMOVED_CURRENT_USER = 0x60,
    PART_UPDATED_SPEAKING = 0x44, PART_UPDATED_VOLUME = 0x48, PART_UPDATED_ENERGY = 0x50,
    PART_UPDATED_ACTIVE_MEDIA = 0x58, PART_UPDATED_MUTED_FOR_ME = 0x5c, PART_UPDATED_CURRENT_USER = 0x90);

pub(super) fn heap_alloc(n: usize) -> usize {
    // SAFETY: `GetProcessHeap()` returns the process heap handle and `HeapAlloc` with `HEAP_ZERO_MEMORY` returns null or a zeroed `n`-byte block.
    unsafe { HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, n) as usize }
}

pub(super) fn heap_free(p: usize) {
    if p != 0 {
        // SAFETY: `p` is a non-null block previously allocated from the process heap by `heap_alloc`.
        unsafe { HeapFree(GetProcessHeap(), 0, p as *const _) };
    }
}

pub(super) fn heap_str(s: &str) -> usize {
    let b = s.as_bytes();
    let p = heap_alloc(b.len() + 1);
    if p != 0 {
        // SAFETY: `p` is a newly allocated zeroed buffer of `b.len() + 1` bytes, non-overlapping with `b`.
        unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), p as *mut u8, b.len()) };
    }
    p
}

/// # Safety
///
/// `p + off` must be readable for `size_of::<i32>()` bytes.
pub(super) unsafe fn rd_i32(p: usize, off: usize) -> i32 {
    // SAFETY: Caller guarantees `p + off` is readable for an unaligned `i32`.
    unsafe { ((p + off) as *const i32).read_unaligned() }
}

/// # Safety
///
/// `p + off` must be readable for `size_of::<usize>()` bytes.
pub(super) unsafe fn rd_ptr(p: usize, off: usize) -> usize {
    // SAFETY: Caller guarantees `p + off` is readable for an unaligned `usize`.
    unsafe { ((p + off) as *const usize).read_unaligned() }
}

/// # Safety
///
/// `p + off` must be readable for `size_of::<f64>()` bytes.
pub(super) unsafe fn rd_f64(p: usize, off: usize) -> f64 {
    // SAFETY: Caller guarantees `p + off` is readable for an unaligned `f64`.
    unsafe { ((p + off) as *const f64).read_unaligned() }
}

/// # Safety
///
/// `p + off` must be readable for 3 contiguous `f64` values (24 bytes).
pub(super) unsafe fn rd_vec3(p: usize, off: usize) -> [f64; 3] {
    // SAFETY: Caller guarantees `p + off` holds 3 readable `f64` values.
    unsafe { [rd_f64(p, off), rd_f64(p, off + 8), rd_f64(p, off + 16)] }
}

/// # Safety
///
/// `p + off` must be readable for a pointer field holding null or a NUL-terminated UTF-8 string.
pub(super) unsafe fn rd_str(p: usize, off: usize) -> String {
    // SAFETY: Caller guarantees `p + off` holds a readable pointer field.
    let s = unsafe { rd_ptr(p, off) };
    // Not `read::cstr`: that one is ASCII-only for logs, and a block list is newline-separated
    // and a display name can be any language.
    crate::sys::read::utf8(s, 64 * 1024).unwrap_or_default()
}

/// # Safety
///
/// `p + off` must be writable for `size_of::<i32>()` bytes.
pub(super) unsafe fn wr_i32(p: usize, off: usize, v: i32) {
    // SAFETY: Caller guarantees `p + off` is writable for an unaligned `i32`.
    unsafe { ((p + off) as *mut i32).write_unaligned(v) }
}

/// # Safety
///
/// `p + off` must be writable for `size_of::<usize>()` bytes.
pub(super) unsafe fn wr_ptr(p: usize, off: usize, v: usize) {
    // SAFETY: Caller guarantees `p + off` is writable for an unaligned `usize`.
    unsafe { ((p + off) as *mut usize).write_unaligned(v) }
}

/// # Safety
///
/// `p + off` must be writable for `size_of::<f64>()` bytes.
pub(super) unsafe fn wr_f64(p: usize, off: usize, v: f64) {
    // SAFETY: Caller guarantees `p + off` is writable for an unaligned `f64`.
    unsafe { ((p + off) as *mut f64).write_unaligned(v) }
}

/// A response or event being built, and the blocks it owns (its strings, a response's
/// request, a device list), freed together.
pub(super) struct Out {
    pub(super) p: usize,
    pub(super) owned: Vec<usize>,
}

// SAFETY: `Out` holds only plain process-heap addresses with exclusive ownership transferred through `STATE`.
unsafe impl Send for Out {}

impl Out {
    pub(super) fn new(kind: i32) -> Out {
        let p = heap_alloc(MSG_SIZE);
        if p != 0 {
            // SAFETY: `p` is a newly allocated zeroed `MSG_SIZE`-byte heap block.
            unsafe {
                wr_i32(p, MSG_TYPE, kind);
                ((p + MSG_CREATE_TIME) as *mut u64).write_unaligned(now_ms());
            }
        }
        Out {
            p,
            owned: Vec::new(),
        }
    }

    pub(super) fn response(req: usize, kind: i32, owned: bool) -> Out {
        let mut o = Out::new(MSG_RESPONSE);
        o.i32(RESP_TYPE, kind)
            .i32(RESP_RETURN_CODE, 0)
            .i32(RESP_STATUS_CODE, 0)
            .ptr(RESP_REQUEST, req);
        if owned {
            o.owned.push(req);
        }
        o
    }

    pub(super) fn event(kind: i32) -> Out {
        let mut o = Out::new(MSG_EVENT);
        o.i32(EVT_TYPE, kind);
        o
    }

    pub(super) fn i32(&mut self, off: usize, v: i32) -> &mut Out {
        if self.p != 0 {
            // SAFETY: `self.p` is a valid `MSG_SIZE`-byte heap allocation owned by `self`.
            unsafe { wr_i32(self.p, off, v) };
        }
        self
    }

    pub(super) fn f64(&mut self, off: usize, v: f64) -> &mut Out {
        if self.p != 0 {
            // SAFETY: `self.p` is a valid `MSG_SIZE`-byte heap allocation owned by `self`.
            unsafe { wr_f64(self.p, off, v) };
        }
        self
    }

    pub(super) fn ptr(&mut self, off: usize, v: usize) -> &mut Out {
        if self.p != 0 {
            // SAFETY: `self.p` is a valid `MSG_SIZE`-byte heap allocation owned by `self`.
            unsafe { wr_ptr(self.p, off, v) };
        }
        self
    }

    pub(super) fn str(&mut self, off: usize, s: &str) -> &mut Out {
        let c = heap_str(s);
        self.owned.push(c);
        self.ptr(off, c)
    }

    pub(super) fn free(self) {
        for p in self.owned {
            heap_free(p);
        }
        heap_free(self.p);
    }
}

pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
