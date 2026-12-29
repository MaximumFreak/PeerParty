use crate::log;

use super::types::{CREATE_NEW_CONSOLE, CREATE_NO_WINDOW, DETACHED_PROCESS};

/// The flags a split-screen copy (`split`) starts a program with, when they change: a
/// console program started from a process without a console (`has_console`) gets a new
/// console window, in Windows Terminal on Windows 11, over the session's window, where it
/// only hides the panes. CREATE_NO_WINDOW gives it its console without the window (and is
/// ignored for a program that isn't a console one). A program that asked for a console of
/// its own (CREATE_NEW_CONSOLE) or for none (DETACHED_PROCESS) is started as it asked, and
/// one started from a process with a console shares that console, window or not.
pub(super) fn hidden_console(flags: u32, split: bool, has_console: bool) -> Option<u32> {
    (split
        && !has_console
        && flags & (CREATE_NEW_CONSOLE | DETACHED_PROCESS | CREATE_NO_WINDOW) == 0)
        .then_some(flags | CREATE_NO_WINDOW)
}

/// Whether this process has a console (shown or not).
pub(super) fn has_console() -> bool {
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid writable buffer with length 1.
    unsafe { windows_sys::Win32::System::Console::GetConsoleProcessList(&mut pid, 1) != 0 }
}

/// Whether the program `path` is a console one (its PE Subsystem is
/// IMAGE_SUBSYSTEM_WINDOWS_CUI), when its file can be read.
pub(super) fn console_program(path: &str) -> Option<bool> {
    use std::io::Read;
    let mut head = Vec::with_capacity(1024);
    std::fs::File::open(path.trim_matches('"'))
        .ok()?
        .take(1024)
        .read_to_end(&mut head)
        .ok()?;
    console_subsystem(&head)
}

/// Whether a PE file starting with `head` is a console program.
pub(super) fn console_subsystem(head: &[u8]) -> Option<bool> {
    let rd16 = |o: usize| {
        head.get(o..o + 2)?
            .try_into()
            .ok()
            .map(u16::from_le_bytes)
    };
    let nt = head
        .get(0x3c..0x40)?
        .try_into()
        .ok()
        .map(u32::from_le_bytes)? as usize;
    if rd16(0)? != 0x5a4d || head.get(nt..nt.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    // Subsystem sits at the same offset in PE32 and PE32+ optional headers.
    Some(rd16(nt.checked_add(24 + 68)?)? == 3)
}

/// What a child's log line adds when it was started without a console window.
pub(super) fn console_note(image: &str) -> &'static str {
    match console_program(image) {
        Some(true) => {
            "; a console program: its console has no window (one would cover the split-screen session's window)"
        }
        Some(false) => "",
        None => {
            "; if it's a console program, its console has no window (one would cover the split-screen session's window)"
        }
    }
}

/// Says in a split-screen copy's log whether it's a console program, and so whether the
/// launcher started it with its console's window hidden (launcher launch.rs).
pub(crate) fn note_own_console() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if console_program(&exe.to_string_lossy()) == Some(true) {
        log!(
            "child: {} is a console program: {} (in split screen a console window would cover the session's window, and closing it would close the game)",
            exe.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            if has_console() {
                "its console has no window (the launcher started it so)"
            } else {
                "it has no console"
            }
        );
    }
}
