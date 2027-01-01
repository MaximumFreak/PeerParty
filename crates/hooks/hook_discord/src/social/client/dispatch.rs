use std::ffi::c_void;
use std::marker::PhantomData;
use std::sync::Arc;

use peerparty_core::sync::traced::Mutex;

use super::super::abi::{CallbackBox, Discord_Client, Discord_ClientResult, Discord_FreeFn};
use super::super::handles::{box_opaque, drop_opaque, ref_opaque};
use super::super::state::{ClientHandle, ClientResultData, SocialState, lock_social};

/// Looks up the shared [`SocialState`] stored in `client`'s opaque handle.
pub(crate) fn client_state(client: *mut Discord_Client) -> Option<Arc<Mutex<SocialState>>> {
    if client.is_null() {
        return None;
    }
    // SAFETY: Caller passed a valid `Discord_Client` pointer whose `opaque` holds a `ClientHandle`.
    let h = unsafe { ref_opaque::<ClientHandle>((*client).opaque) }?;
    Some(Arc::clone(&h.0))
}

/// RAII guard for a `Discord_ClientResult` borrowed by a synchronous C callback.
pub(super) struct ScopedResult(pub(super) Discord_ClientResult);

impl ScopedResult {
    pub(super) fn new(data: ClientResultData) -> Self {
        Self(Discord_ClientResult {
            opaque: box_opaque(data),
        })
    }
}

impl Drop for ScopedResult {
    fn drop(&mut self) {
        // SAFETY: `self.0.opaque` was allocated via `box_opaque::<ClientResultData>` and
        // borrowed only for the duration of the synchronous C callback.
        unsafe { drop_opaque::<ClientResultData>(&mut self.0.opaque) };
    }
}

/// RAII guard for an opaque SDK handle borrowed by a synchronous C callback.
///
/// Drops through the handle's own `opaque` slot so the cleanup remains idempotent
/// even if the C callback calls `Discord_*_Drop` on the borrowed handle.
pub(super) struct ScopedHandle<H, T: 'static> {
    pub(super) handle: H,
    opaque_mut: fn(&mut H) -> &mut *mut c_void,
    _marker: PhantomData<T>,
}

impl<H, T: 'static> ScopedHandle<H, T> {
    pub(super) fn new(
        val: T,
        wrap: fn(*mut c_void) -> H,
        opaque_mut: fn(&mut H) -> &mut *mut c_void,
    ) -> Self {
        Self {
            handle: wrap(box_opaque(val)),
            opaque_mut,
            _marker: PhantomData,
        }
    }
}

impl<H, T: 'static> Drop for ScopedHandle<H, T> {
    fn drop(&mut self) {
        // SAFETY: The opaque slot was allocated via `box_opaque::<T>` and borrowed only
        // for the duration of the synchronous C callback; `drop_opaque` is idempotent.
        unsafe { drop_opaque::<T>((self.opaque_mut)(&mut self.handle)) };
    }
}

/// Queues a one-shot callback on `client`'s pump queue, or runs it immediately if
/// `client` is null / uninitialized.
pub(super) fn dispatch_cb<F>(
    client: *mut Discord_Client,
    lock_label: &'static str,
    cb: Option<F>,
    free: Discord_FreeFn,
    ud: *mut c_void,
    invoke: impl FnOnce(F, *mut c_void) + Send + 'static,
) where
    F: Copy + Send + 'static,
{
    let boxed = CallbackBox::new(cb, free, ud);
    let run = move || {
        if let Some(f) = boxed.func {
            invoke(f, boxed.user_data());
        }
    };
    if let Some(state) = client_state(client) {
        lock_social(&state, lock_label).push_cb(run);
    } else {
        run();
    }
}
