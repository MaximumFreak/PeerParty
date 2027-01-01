#[cfg(test)]
pub(crate) use peerparty_hook_rt::sys::vtable;
pub(crate) use peerparty_hook_rt::sys::{
    detour, ffi, hook, lock, lock_order, pe, read, scan, win, wine,
};

pub(crate) mod exitlog;
pub(crate) mod swap;
