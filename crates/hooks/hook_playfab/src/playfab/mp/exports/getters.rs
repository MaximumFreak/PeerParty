//! Lobby property and member getters for PlayFab Multiplayer exports.

use super::super::*;
use crate::playfab::common::pf_getter;

fn with_view<R>(lobby: usize, f: impl FnOnce(&View) -> R) -> Option<R> {
    let s = crate::playfab::common::lock_sdk(&STATE, "playfab.mp.state");
    s.lobbies.get(&lobby).map(|l| f(&l.view))
}

/// # Safety
///
/// `out`, if non-null, must point to writable storage for `T`.
unsafe fn put_view<T>(lobby: usize, out: *mut T, f: impl FnOnce(&View) -> T) -> i32 {
    match with_view(lobby, f) {
        Some(v) => {
            // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
            unsafe { put(out, v) };
            S_OK
        }
        None => E_INVALIDARG,
    }
}

/// # Safety
///
/// `count` and `out`, if non-null, must point to writable storage for `u32` and `usize`.
unsafe fn put_keys(
    lobby: usize,
    count: *mut u32,
    out: *mut usize,
    f: impl FnOnce(&View) -> Option<&Vec<usize>>,
) -> i32 {
    match with_view(lobby, |v| f(v).map(|k| (k.len() as u32, ptr_of(k)))) {
        Some(Some((n, p))) => {
            // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
            unsafe {
                put(count, n);
                put(out, p);
            }
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

/// # Safety
///
/// `out`, if non-null, must point to writable storage for a `usize`.
unsafe fn put_value(
    lobby: usize,
    out: *mut usize,
    f: impl FnOnce(&View) -> Option<Option<usize>>,
) -> i32 {
    match with_view(lobby, f) {
        Some(Some(v)) => {
            // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
            unsafe { put(out, v.unwrap_or(0)) };
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

pf_getter! {
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `usize`.
    pub(super) lobby_id(lobby: usize, out: *mut usize) -> i32 => {
        // SAFETY: Caller guarantees `out` is null or writable storage for `usize`.
        unsafe { put_view(lobby, out, |v| v.id.as_ptr() as usize) }
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `usize`.
    pub(super) lobby_connection(lobby: usize, out: *mut usize) -> i32 => {
        // SAFETY: Caller guarantees `out` is null or writable storage for `usize`.
        unsafe { put_view(lobby, out, |v| v.connection.as_ptr() as usize) }
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `u32`.
    pub(super) lobby_max_members(lobby: usize, out: *mut u32) -> i32 => {
        // SAFETY: Caller guarantees `out` is null or writable storage for `u32`.
        unsafe { put_view(lobby, out, |v| v.max_members) }
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `u32`.
    pub(super) lobby_migration(lobby: usize, out: *mut u32) -> i32 => {
        // SAFETY: Caller guarantees `out` is null or writable storage for `u32`.
        unsafe { put_view(lobby, out, |v| v.migration) }
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `u32`.
    pub(super) lobby_access(lobby: usize, out: *mut u32) -> i32 => {
        // SAFETY: Caller guarantees `out` is null or writable storage for `u32`.
        unsafe { put_view(lobby, out, |v| v.access) }
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `u32`.
    pub(super) lobby_lock(lobby: usize, out: *mut u32) -> i32 => {
        // SAFETY: Caller guarantees `out` is null or writable storage for `u32`.
        unsafe { put_view(lobby, out, |v| v.lock) }
    };
    /// # Safety
    ///
    /// `out`, if non-null, must point to writable storage for a `usize`.
    pub(super) lobby_owner(lobby: usize, out: *mut usize) -> i32 => {
        // SAFETY: Caller guarantees `out` is null or writable storage for `usize`.
        unsafe {
            put_view(lobby, out, |v| v.owner.as_ref().map_or(0, |(e, t)| key_ref(e, t) as *const EntityKey as usize))
        }
    };
    /// # Safety
    ///
    /// `count` and `out`, if non-null, must point to writable storage for `u32` and `usize`.
    pub(super) lobby_members(lobby: usize, count: *mut u32, out: *mut usize) -> i32 => {
        match with_view(lobby, |v| (v.member_keys.len() as u32, ptr_of(&v.member_keys))) {
            Some((n, p)) => {
                // SAFETY: `put` checks for null; caller guarantees writable storage when non-null.
                unsafe { put(count, n); put(out, p); }
                S_OK
            }
            None => E_INVALIDARG,
        }
    };
    /// # Safety
    ///
    /// `count` and `out`, if non-null, must point to writable storage for `u32` and `usize`.
    pub(super) lobby_search_keys(lobby: usize, count: *mut u32, out: *mut usize) -> i32 => {
        // SAFETY: Caller guarantees `count` and `out` are null or writable storage.
        unsafe { put_keys(lobby, count, out, |v| Some(&v.search_keys)) }
    };
    /// # Safety
    ///
    /// `k`, if non-null, must point to a readable NUL-terminated UTF-8 string; `out`, if
    /// non-null, must point to writable storage for a `usize`.
    pub(super) lobby_search_property(lobby: usize, k: *const c_char, out: *mut usize) -> i32 => {
        // SAFETY: Caller guarantees `k` is null or a readable NUL-terminated UTF-8 string.
        let k = unsafe { text(k) };
        // SAFETY: Caller guarantees `out` is null or writable storage for `usize`.
        unsafe { put_value(lobby, out, |v| Some(find_prop(&v.search, &k).map(|c| c.as_ptr() as usize))) }
    };
    /// # Safety
    ///
    /// `count` and `out`, if non-null, must point to writable storage for `u32` and `usize`.
    pub(super) lobby_property_keys(lobby: usize, count: *mut u32, out: *mut usize) -> i32 => {
        // SAFETY: Caller guarantees `count` and `out` are null or writable storage.
        unsafe { put_keys(lobby, count, out, |v| Some(&v.prop_keys)) }
    };
    /// # Safety
    ///
    /// `k`, if non-null, must point to a readable NUL-terminated UTF-8 string; `out`, if
    /// non-null, must point to writable storage for a `usize`.
    pub(super) lobby_property(lobby: usize, k: *const c_char, out: *mut usize) -> i32 => {
        // SAFETY: Caller guarantees `k` is null or a readable NUL-terminated UTF-8 string.
        let k = unsafe { text(k) };
        // SAFETY: Caller guarantees `out` is null or writable storage for `usize`.
        unsafe { put_value(lobby, out, |v| Some(find_prop(&v.props, &k).map(|c| c.as_ptr() as usize))) }
    };
    /// # Safety
    ///
    /// `member`, if non-null, must point to a readable `EntityKey`; `count` and `out`, if
    /// non-null, must point to writable storage for `u32` and `usize`.
    pub(super) lobby_member_keys(lobby: usize, member: *const EntityKey, count: *mut u32, out: *mut usize) -> i32 => {
        // SAFETY: Caller guarantees `member` is null or a readable `EntityKey`.
        let Some((entity, _)) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `count` and `out` are null or writable storage.
        unsafe { put_keys(lobby, count, out, |v| v.member(&entity).map(|m| &m.prop_keys)) }
    };
    /// # Safety
    ///
    /// `member`, if non-null, must point to a readable `EntityKey`; `k`, if non-null, must
    /// point to a readable NUL-terminated UTF-8 string; `out`, if non-null, must point to
    /// writable storage for a `usize`.
    pub(super) lobby_member_property(lobby: usize, member: *const EntityKey, k: *const c_char, out: *mut usize) -> i32 => {
        // SAFETY: Caller guarantees `member` is null or a readable `EntityKey`.
        let Some((entity, _)) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `k` is null or a readable NUL-terminated UTF-8 string.
        let k = unsafe { text(k) };
        // SAFETY: Caller guarantees `out` is null or writable storage for `usize`.
        unsafe { put_value(lobby, out, |v| v.member(&entity).map(|m| find_prop(&m.props, &k).map(|c| c.as_ptr() as usize))) }
    };
    /// # Safety
    ///
    /// `member`, if non-null, must point to a readable `EntityKey`; `out`, if non-null, must
    /// point to writable storage for a `u32`.
    pub(super) lobby_member_connection(lobby: usize, member: *const EntityKey, out: *mut u32) -> i32 => {
        // SAFETY: Caller guarantees `member` is null or a readable `EntityKey`.
        let Some((entity, _)) = (unsafe { entity_in(member) }) else { return E_INVALIDARG };
        // SAFETY: Caller guarantees `out` is null or writable storage for `u32`.
        unsafe { put_view(lobby, out, |v| u32::from(v.member(&entity).is_some())) }
    };
}
