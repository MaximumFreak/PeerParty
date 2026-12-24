//! The first things peerparty does on Windows (DLL search order, the parent's console)
//! have nothing to do on Unix: a program finds its libraries the system's way and
//! writes to the terminal it was started from.

/// No-op on Unix; restricts DLL search order on Windows.
pub fn only_system_dlls() {}

/// No-op on Unix; attaches to the parent console on Windows.
pub fn attach_console() {}
