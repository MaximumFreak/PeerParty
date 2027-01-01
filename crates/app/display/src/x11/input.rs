//! X11 forwarded input queue, keysym-to-VK translation, and the non-blocking `WakePipe`.

use peerparty_base::sync::Mutex;
use std::ffi::c_int;

use super::common::lock;
use super::ffi::KeySym;

/// Queued X11 keyboard/mouse input forwarded from any monitor's compositor window to the
/// focused game pane (click-to-focus on all setups + X11 fallback KBM routing when evdev
/// keyboards/mice are unreadable).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForwardedInput {
    /// Keyboard key transition on `monitor`.
    Key {
        /// Source monitor index.
        monitor: usize,
        /// Windows virtual-key code (`VK_*`).
        vk: u8,
        /// `true` on press, `false` on release.
        down: bool,
    },
    /// Pointer motion event on `monitor`.
    MouseMove {
        /// Source monitor index.
        monitor: usize,
        /// Client X coordinate in pixels.
        cx: i32,
        /// Client Y coordinate in pixels.
        cy: i32,
        /// Horizontal relative delta in pixels.
        dx: i32,
        /// Vertical relative delta in pixels.
        dy: i32,
    },
    /// Mouse button transition on `monitor`.
    MouseButton {
        /// Source monitor index.
        monitor: usize,
        /// Client X coordinate in pixels.
        cx: i32,
        /// Client Y coordinate in pixels.
        cy: i32,
        /// Mouse button bitmask (`MOUSE_*`).
        bit: u32,
        /// `true` on press, `false` on release.
        down: bool,
    },
    /// Scroll wheel event on `monitor`.
    MouseWheel {
        /// Source monitor index.
        monitor: usize,
        /// Client X coordinate in pixels.
        cx: i32,
        /// Client Y coordinate in pixels.
        cy: i32,
        /// Scroll wheel delta in Win32 wheel units.
        delta: i32,
    },
    /// Releases all held forwarded keys and mouse buttons.
    ReleaseAll,
}

static FORWARDED: Mutex<Vec<ForwardedInput>> = Mutex::new(Vec::new());
static DISCARD_HOOK_INIT: std::sync::Once = std::sync::Once::new();

/// Enqueues a forwarded X11 input event, coalescing consecutive mouse moves on the same monitor.
pub fn push_forwarded(ev: ForwardedInput) {
    DISCARD_HOOK_INIT.call_once(|| {
        crate::unix::input::set_discard_hook(discard_input_for_monitor);
    });
    let mut q = lock(&FORWARDED);
    if let ForwardedInput::MouseMove {
        monitor,
        cx,
        cy,
        dx,
        dy,
    } = ev
        && let Some(ForwardedInput::MouseMove {
            monitor: pm,
            cx: pcx,
            cy: pcy,
            dx: pdx,
            dy: pdy,
        }) = q.last_mut()
        && *pm == monitor
    {
        *pcx = cx;
        *pcy = cy;
        *pdx = pdx.saturating_add(dx);
        *pdy = pdy.saturating_add(dy);
        return;
    }
    if q.len() < 1024 {
        q.push(ev);
    }
}

/// Drains queued X11 game input events into `out`, preserving `FORWARDED` capacity across ticks.
pub fn drain_input_into(out: &mut Vec<ForwardedInput>) {
    out.clear();
    let mut q = lock(&FORWARDED);
    if !q.is_empty() {
        out.extend_from_slice(&q);
        q.clear();
    }
}

/// Drains queued X11 game input events across all monitor compositor windows while preserving
/// `FORWARDED` capacity across ticks.
pub fn drain_input() -> Vec<ForwardedInput> {
    let mut q = lock(&FORWARDED);
    if q.is_empty() {
        return Vec::new();
    }
    q.drain(..).collect()
}

/// Discards queued X11 game input events belonging to `mon` (or all monitors when `None`),
/// preserving unblocked monitors' queued fallback input while UI capture is active elsewhere.
pub fn discard_input_for_monitor(mon: Option<usize>) {
    let mut q = lock(&FORWARDED);
    match mon {
        None => q.clear(),
        Some(target) => q.retain(|ev| match *ev {
            ForwardedInput::Key { monitor, .. }
            | ForwardedInput::MouseMove { monitor, .. }
            | ForwardedInput::MouseButton { monitor, .. }
            | ForwardedInput::MouseWheel { monitor, .. } => monitor != target,
            ForwardedInput::ReleaseAll => true,
        }),
    }
}

/// Translates an X11 keysym to a Windows Virtual-Key code (`VK_*`) understood by `host/mod.rs`,
/// `layout_studio.rs`, and `InputBlock` SHM.
pub(super) fn keysym_to_vk(sym: KeySym) -> Option<u32> {
    let s = sym as u32;
    Some(match s {
        0xFF1B => 0x1B,                         // Escape
        0xFF09 | 0xFE20 => 0x09,                // Tab / ISO_Left_Tab (Shift+Tab)
        0xFF08 => 0x08,                         // BackSpace
        0xFF0D | 0xFF8D => 0x0D,                // Return / KP_Enter
        0x0020 => 0x20,                         // Space
        0xFF63 => 0x2D,                         // Insert
        0xFFFF => 0x2E,                         // Delete
        0xFF50 => 0x24,                         // Home
        0xFF57 => 0x23,                         // End
        0xFF51 => 0x25,                         // Left
        0xFF52 => 0x26,                         // Up
        0xFF53 => 0x27,                         // Right
        0xFF54 => 0x28,                         // Down
        0xFF55 => 0x21,                         // Page_Up
        0xFF56 => 0x22,                         // Page_Down
        0xFFE1 => 0xA0,                         // Shift_L
        0xFFE2 => 0xA1,                         // Shift_R
        0xFFE3 => 0xA2,                         // Control_L
        0xFFE4 => 0xA3,                         // Control_R
        0xFFE9 => 0xA4,                         // Alt_L
        0xFFEA => 0xA5,                         // Alt_R
        0xFFEB => 0x5B,                         // Super_L
        0xFFEC => 0x5C,                         // Super_R
        0xFFE5 => 0x14,                         // Caps_Lock
        0xFF7F => 0x90,                         // Num_Lock
        0xFF14 => 0x91,                         // Scroll_Lock
        0xFF13 => 0x13,                         // Pause
        0xFFBE..=0xFFC9 => 0x70 + (s - 0xFFBE), // F1..F12
        0x0030..=0x0039 => s,                   // '0'..'9'
        0x0021 => 0x31,                         // '!' -> '1'
        0x0040 => 0x32,                         // '@' -> '2'
        0x0023 => 0x33,                         // '#' -> '3'
        0x0024 => 0x34,                         // '$' -> '4'
        0x0025 => 0x35,                         // '%' -> '5'
        0x005E => 0x36,                         // '^' -> '6'
        0x0026 => 0x37,                         // '&' -> '7'
        0x002A => 0x38,                         // '*' -> '8'
        0x0028 => 0x39,                         // '(' -> '9'
        0x0029 => 0x30,                         // ')' -> '0'
        0xFFB0..=0xFFB9 => 0x60 + (s - 0xFFB0), // KP_0..KP_9
        0xFFAA => 0x6A,                         // KP_Multiply
        0xFFAB => 0x6B,                         // KP_Add
        0xFFAD => 0x6D,                         // KP_Subtract
        0xFFAE => 0x6E,                         // KP_Decimal
        0xFFAF => 0x6F,                         // KP_Divide
        0x0041..=0x005A => s,                   // 'A'..'Z'
        0x0061..=0x007A => s - 0x20,            // 'a'..'z' -> 'A'..'Z'
        0x002C | 0x003C => 0xBC,                // ',' / '<' (VK_OEM_COMMA)
        0x002D | 0x005F => 0xBD,                // '-' / '_' (VK_OEM_MINUS)
        0x002E | 0x003E => 0xBE,                // '.' / '>' (VK_OEM_PERIOD)
        0x002F | 0x003F => 0xBF,                // '/' / '?' (VK_OEM_2)
        0x003B | 0x003A => 0xBA,                // ';' / ':' (VK_OEM_1)
        0x003D | 0x002B => 0xBB,                // '=' / '+' (VK_OEM_PLUS)
        0x0027 | 0x0022 => 0xDE,                // '\'' / '"' (VK_OEM_7)
        0x005B | 0x007B => 0xDB,                // '[' / '{'
        0x005D | 0x007D => 0xDD,                // ']' / '}'
        0x005C | 0x007C => 0xDC,                // '\\' / '|' (VK_OEM_5)
        0x0060 | 0x007E => 0xC0,                // '`' / '~' (VK_OEM_3)
        _ => return None,
    })
}

/// Non-blocking self-pipe so the host thread wakes the X11/Wayland/Vulkan compositor thread
/// immediately via `poll()` without 500 Hz busy-sleeping.
pub struct WakePipe {
    /// Read end file descriptor monitored by `poll()`.
    pub read_fd: c_int,
    write_fd: c_int,
}

impl WakePipe {
    pub(super) fn new() -> Option<WakePipe> {
        let mut fds = [-1 as c_int; 2];
        #[cfg(target_os = "linux")]
        {
            // SAFETY: `fds` is a valid writable 2-element `c_int` array.
            let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
            if rc != 0 {
                return None;
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            // SAFETY: `fds` is a valid writable 2-element `c_int` array.
            let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
            if rc != 0 {
                return None;
            }
            for &fd in &fds {
                // SAFETY: `fd` was just returned by `libc::pipe` and is open.
                unsafe {
                    let fl = libc::fcntl(fd, libc::F_GETFL);
                    if fl >= 0 {
                        let _ = libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
                    }
                    let fdfl = libc::fcntl(fd, libc::F_GETFD);
                    if fdfl >= 0 {
                        let _ = libc::fcntl(fd, libc::F_SETFD, fdfl | libc::FD_CLOEXEC);
                    }
                }
            }
        }
        let [read_fd, write_fd] = fds;
        Some(WakePipe { read_fd, write_fd })
    }

    pub(super) fn wake(&self) {
        let b: u8 = 1;
        // SAFETY: `self.write_fd` is owned by `self` and `b` is valid for a 1-byte read.
        unsafe {
            let _ = libc::write(self.write_fd, (&b as *const u8).cast(), 1);
        }
    }

    /// Drains all pending wake bytes from the pipe.
    pub fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: `self.read_fd` is owned by `self` and `buf` is valid for `buf.len()` bytes.
            let n = unsafe { libc::read(self.read_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

impl Drop for WakePipe {
    fn drop(&mut self) {
        // SAFETY: `read_fd` and `write_fd` are uniquely owned by `self` and closed once on drop.
        unsafe {
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::WakePipe;

    #[test]
    fn wake_pipe_sets_cloexec_and_nonblock() {
        let pipe = WakePipe::new().expect("WakePipe::new");
        for fd in [pipe.read_fd, pipe.write_fd] {
            // SAFETY: `fd` is owned by `pipe` and remains open for the duration of this test.
            let fd_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert_ne!(fd_flags, -1);
            assert_ne!(
                fd_flags & libc::FD_CLOEXEC,
                0,
                "WakePipe fd must have FD_CLOEXEC set"
            );
            // SAFETY: `fd` is owned by `pipe` and remains open for the duration of this test.
            let status_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            assert_ne!(status_flags, -1);
            assert_ne!(
                status_flags & libc::O_NONBLOCK,
                0,
                "WakePipe fd must have O_NONBLOCK set"
            );
        }
    }
}
