//! Windows' side of starting and hosting a game: the injected start (launch.rs, with
//! wow64.rs for 32-bit games and packaged.rs for Microsoft Store ones), the programs the
//! game starts (tree.rs), .bat files that start a game (wrapper.rs), the invite events
//! (invite.rs), the console PeerParty was started from (console.rs), WinHTTP for the
//! update check (http.rs) and the game libraries in the registry (scan.rs).
//!
//! The Win32 helpers more than one of those needs are here, once: UTF-16 strings, a
//! process's program, an owner-only security descriptor for pipes, and COM's GUIDs and
//! method calls.

pub use peerparty_sys::win_console as console;
pub use peerparty_sys::win_cpu as cpu;
pub use peerparty_sys::win_http as http;
pub mod invite;
pub mod launch;
pub mod packaged;
pub mod tree;
pub mod wow64;
pub mod wrapper;

pub use peerparty_rt::os::windows::{Guid, os_error, wide, wide_bytes};

/// Calls method `slot` of a COM object (its address as a usize).
macro_rules! vcall {
    ($obj:expr, $slot:expr, fn($($t:ty),*) -> $r:ty $(, $arg:expr)*) => {{
        // SAFETY: Caller supplies a live COM interface pointer whose first word is its vtable.
        let vt = unsafe { *($obj as *const *const usize) };
        // SAFETY: Caller guarantees `$slot` is within the interface vtable and matches the fn signature.
        let f: unsafe extern "system" fn(usize $(, $t)*) -> $r = unsafe { std::mem::transmute(*vt.add($slot)) };
        // SAFETY: Caller upholds the COM method's preconditions, argument validity, and threading rules.
        unsafe { f($obj $(, $arg)*) }
    }};
}
pub(crate) use vcall;
