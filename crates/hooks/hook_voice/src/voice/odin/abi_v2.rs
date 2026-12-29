//! ODIN Voice 2.x C ABI stand-in (`odin_initialize` / `odin_v2.h`, 63 exports).

use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_hook_rt::util::json;

use crate::net::{self, Front};

use super::state::write_c_string;
use super::x64::{read_cstr, to_cstring};

// ---- Forwarders for inactive mode ----

macro_rules! fwd {
    ($name:ident, $ty:ty, $($arg:expr),*) => {{
        let f = real(stringify!($name));
        if f != 0 {
            // SAFETY: `f` is the resolved address of the real SDK export matching `$name` with signature `$ty`.
            return unsafe { std::mem::transmute::<usize, $ty>(f)($($arg),*) };
        }
    }};
}

mod codec;
mod events;
mod misc;
mod pipeline;
mod room;
mod types;

pub use types::*;

static STATE: LazyLock<Mutex<V2State>> =
    LazyLock::new(|| Mutex::new("voice.odin.v2.state", V2State::default()));

/// Serializes out-of-lock callback dispatch against `odin_room_free` / `odin_shutdown`
/// so freed `OdinRoom` / `OdinSocket` / `OdinCipher` pointers are never dereferenced
/// concurrently. Never acquired while holding `STATE`.
static DISPATCH_LOCK: LazyLock<Mutex<()>> =
    LazyLock::new(|| Mutex::new("voice.odin.v2.dispatch", ()));

thread_local! {
    static IN_DISPATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn free_v2_resources(cipher_ptr: usize, sockets: Vec<usize>, room_ptr: usize) {
    if cipher_ptr != 0 {
        let cp = cipher_ptr as *mut OdinCipher;
        if readable_ptr(cp)
            // SAFETY: `readable_ptr` verifies `cp` is readable for `OdinCipher`; `DISPATCH_LOCK` guards teardown.
            && let Some(free_fn) = unsafe { cp.read_unaligned().free }
        {
            // SAFETY: `free_fn` is the host-provided cipher destructor matching `OdinCipher::free`.
            unsafe { free_fn(cp) };
        }
    }
    for sp in sockets {
        if sp != 0 {
            // SAFETY: Each `sp` was allocated via `Box::into_raw(Box::new(OdinSocket { .. }))` and removed from `STATE`.
            drop(unsafe { Box::from_raw(sp as *mut OdinSocket) });
        }
    }
    if room_ptr != 0 {
        // SAFETY: `room_ptr` was allocated via `Box::into_raw(Box::new(OdinRoom { .. }))` and removed from `STATE`.
        drop(unsafe { Box::from_raw(room_ptr as *mut OdinRoom) });
    }
}

fn dispatch_calls(calls: Vec<PendingV2Call>) {
    if calls.is_empty() {
        return;
    }
    let _guard = if IN_DISPATCH.get() {
        None
    } else {
        Some(crate::voice::lock_sdk(
            &DISPATCH_LOCK,
            "voice.odin.v2.dispatch",
        ))
    };
    let prev = IN_DISPATCH.replace(true);

    for call in calls {
        match call {
            PendingV2Call::Rpc {
                room_ptr,
                cb,
                user_data,
                json,
            } => {
                // SAFETY: `DISPATCH_LOCK` keeps `room_ptr` alive for the duration of this host callback.
                unsafe {
                    cb(
                        room_ptr as *mut OdinRoom,
                        json.as_ptr(),
                        user_data as *mut c_void,
                    );
                };
            }
            PendingV2Call::Datagram {
                room_ptr,
                cb,
                user_data,
                props,
                mut bytes,
                cipher_ptr,
            } => {
                if cipher_ptr != 0 {
                    let cipher = cipher_ptr as *mut OdinCipher;
                    if readable_ptr(cipher)
                        // SAFETY: `readable_ptr` verifies `cipher` is readable; `DISPATCH_LOCK` keeps it alive.
                        && let Some(decrypt) = unsafe { cipher.read_unaligned().decrypt_datagram }
                    {
                        let mut plain = vec![0u8; bytes.len().max(1)];
                        // SAFETY: `cipher`, `bytes`, and `plain` are valid for the stated lengths.
                        let n = unsafe {
                            decrypt(
                                cipher,
                                props.peer_id,
                                bytes.as_ptr(),
                                bytes.len() as u32,
                                plain.as_mut_ptr(),
                                plain.len() as u32,
                            )
                        };
                        if n < 0 || (n as usize) > plain.len() {
                            continue;
                        }
                        plain.truncate(n as usize);
                        bytes = plain;
                    }
                }
                // SAFETY: `DISPATCH_LOCK` keeps `room_ptr` alive; `props` and `bytes` live through the call.
                unsafe {
                    cb(
                        room_ptr as *mut OdinRoom,
                        &props,
                        bytes.as_ptr(),
                        bytes.len() as u32,
                        user_data as *mut c_void,
                    );
                };
            }
            PendingV2Call::Socket {
                socket_ptr,
                cb,
                user_data,
                bytes,
            } => {
                // SAFETY: `DISPATCH_LOCK` keeps `socket_ptr` alive; `bytes` lives through the call.
                unsafe {
                    cb(
                        socket_ptr as *mut OdinSocket,
                        bytes.as_ptr(),
                        bytes.len() as u32,
                        user_data as *mut c_void,
                    );
                };
            }
        }
    }

    IN_DISPATCH.set(prev);
    if !prev {
        let to_free = {
            let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
            std::mem::take(&mut s.deferred_frees)
        };
        for item in to_free {
            free_v2_resources(item.cipher_ptr, item.sockets, item.room_ptr);
        }
    }
}

fn rpc_notification(method: &str, params: json::Json) -> CString {
    let s = json::Json::obj(vec![
        ("jsonrpc", json::Json::str("2.0")),
        ("method", json::Json::str(method)),
        ("params", params),
    ])
    .to_string();
    to_cstring(&s)
}

fn start_pump_thread(stop: Arc<AtomicBool>) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("peerparty-odin-v2".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if let Some(lan) = net::lan() {
                    events::pump_once(lan);
                }
                net::wait_events(Front::Odin, Duration::from_millis(15));
            }
        })
        .ok()
}

fn write_u32_c_string(text: &str, out: *mut c_char, out_len: *mut u32) -> OdinError {
    if !writable_ptr(out_len) {
        return err(
            OdinError::ArgumentNull,
            "length pointer is null or unwritable",
        );
    }
    // SAFETY: `out_len` was checked non-null and writable for `size_of::<u32>()` bytes.
    let cap = unsafe { out_len.read_unaligned() } as usize;
    match write_c_string(text, out as *mut u8, cap) {
        Ok(written) => {
            // SAFETY: `out_len` was checked non-null and writable for `size_of::<u32>()` bytes.
            unsafe { out_len.write_unaligned(written as u32) };
            OdinError::Success
        }
        Err(required) => {
            // SAFETY: `out_len` was checked non-null and writable for `size_of::<u32>()` bytes.
            unsafe { out_len.write_unaligned(required as u32) };
            err(OdinError::ArgumentTooSmall, "output buffer too small")
        }
    }
}

/// Acquires `DISPATCH_LOCK` (when not already dispatching on this thread), sets `IN_DISPATCH`,
/// and drains `deferred_frees` on exit so re-entrant `odin_*_free` calls never self-deadlock.
fn with_dispatch<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IN_DISPATCH.set(self.0);
            if !self.0 {
                let to_free = {
                    let mut s = crate::voice::lock_sdk(&STATE, "voice.odin.v2.state");
                    std::mem::take(&mut s.deferred_frees)
                };
                for item in to_free {
                    free_v2_resources(item.cipher_ptr, item.sockets, item.room_ptr);
                }
            }
        }
    }
    let prev = IN_DISPATCH.get();
    let _lock = (!prev).then(|| crate::voice::lock_sdk(&DISPATCH_LOCK, "voice.odin.v2.dispatch"));
    IN_DISPATCH.set(true);
    let _restore = Restore(prev);
    f()
}

/// # Safety
///
/// `pipe_ptr` and `handle` must come from `Box::into_raw` after removal from `STATE`.
unsafe fn drain_and_free<T>(pipe_ptr: usize, handle: *mut T) {
    if !IN_DISPATCH.get() {
        drop(crate::voice::lock_sdk(
            &DISPATCH_LOCK,
            "voice.odin.v2.dispatch",
        ));
    }
    // SAFETY: Caller removed both pointers from `STATE` and verified ownership.
    unsafe {
        drop(Box::from_raw(pipe_ptr as *mut OdinPipeline));
        drop(Box::from_raw(handle));
    }
}

pub fn resolve(name: &str) -> Option<usize> {
    match name {
        "odin_initialize" => Some(room::odin_initialize as *const () as usize),
        "odin_shutdown" => Some(room::odin_shutdown as *const () as usize),
        "odin_error_get_last_error" => Some(room::odin_error_get_last_error as *const () as usize),
        "odin_error_reset_last_error" => {
            Some(room::odin_error_reset_last_error as *const () as usize)
        }
        "odin_room_create" => Some(room::odin_room_create as *const () as usize),
        "odin_room_close" => Some(room::odin_room_close as *const () as usize),
        "odin_room_get_name" => Some(room::odin_room_get_name as *const () as usize),
        "odin_room_get_connection_id" => {
            Some(room::odin_room_get_connection_id as *const () as usize)
        }
        "odin_room_get_connection_stats" => {
            Some(room::odin_room_get_connection_stats as *const () as usize)
        }
        "odin_room_resend_user_data" => {
            Some(room::odin_room_resend_user_data as *const () as usize)
        }
        "odin_room_send_rpc" => Some(room::odin_room_send_rpc as *const () as usize),
        "odin_room_send_loopback_rpc" => {
            Some(room::odin_room_send_loopback_rpc as *const () as usize)
        }
        "odin_room_send_datagram" => Some(room::odin_room_send_datagram as *const () as usize),
        "odin_room_free" => Some(room::odin_room_free as *const () as usize),
        "odin_decoder_create" => Some(codec::odin_decoder_create as *const () as usize),
        "odin_decoder_get_pipeline" => Some(codec::odin_decoder_get_pipeline as *const () as usize),
        "odin_decoder_push" => Some(codec::odin_decoder_push as *const () as usize),
        "odin_decoder_pop" => Some(codec::odin_decoder_pop as *const () as usize),
        "odin_decoder_get_stats" => Some(codec::odin_decoder_get_stats as *const () as usize),
        "odin_decoder_get_active_channels" => {
            Some(codec::odin_decoder_get_active_channels as *const () as usize)
        }
        "odin_decoder_get_positions" => {
            Some(codec::odin_decoder_get_positions as *const () as usize)
        }
        "odin_decoder_is_silent" => Some(codec::odin_decoder_is_silent as *const () as usize),
        "odin_decoder_set_event_callback" => {
            Some(codec::odin_decoder_set_event_callback as *const () as usize)
        }
        "odin_decoder_free" => Some(codec::odin_decoder_free as *const () as usize),
        "odin_encoder_create" => Some(codec::odin_encoder_create as *const () as usize),
        "odin_encoder_create_ex" => Some(codec::odin_encoder_create_ex as *const () as usize),
        "odin_encoder_get_pipeline" => Some(codec::odin_encoder_get_pipeline as *const () as usize),
        "odin_encoder_push" => Some(codec::odin_encoder_push as *const () as usize),
        "odin_encoder_pop" => Some(codec::odin_encoder_pop as *const () as usize),
        "odin_encoder_set_position" => Some(codec::odin_encoder_set_position as *const () as usize),
        "odin_encoder_clear_position" => {
            Some(codec::odin_encoder_clear_position as *const () as usize)
        }
        "odin_encoder_is_silent" => Some(codec::odin_encoder_is_silent as *const () as usize),
        "odin_encoder_set_event_callback" => {
            Some(codec::odin_encoder_set_event_callback as *const () as usize)
        }
        "odin_encoder_free" => Some(codec::odin_encoder_free as *const () as usize),
        "odin_pipeline_insert_vad_effect" => {
            Some(pipeline::odin_pipeline_insert_vad_effect as *const () as usize)
        }
        "odin_pipeline_get_vad_config" => {
            Some(pipeline::odin_pipeline_get_vad_config as *const () as usize)
        }
        "odin_pipeline_set_vad_config" => {
            Some(pipeline::odin_pipeline_set_vad_config as *const () as usize)
        }
        "odin_pipeline_insert_apm_effect" => {
            Some(pipeline::odin_pipeline_insert_apm_effect as *const () as usize)
        }
        "odin_pipeline_get_apm_config" => {
            Some(pipeline::odin_pipeline_get_apm_config as *const () as usize)
        }
        "odin_pipeline_set_apm_config" => {
            Some(pipeline::odin_pipeline_set_apm_config as *const () as usize)
        }
        "odin_pipeline_update_apm_playback" => {
            Some(pipeline::odin_pipeline_update_apm_playback as *const () as usize)
        }
        "odin_pipeline_insert_vi_effect" => {
            Some(pipeline::odin_pipeline_insert_vi_effect as *const () as usize)
        }
        "odin_pipeline_get_vi_config" => {
            Some(pipeline::odin_pipeline_get_vi_config as *const () as usize)
        }
        "odin_pipeline_set_vi_config" => {
            Some(pipeline::odin_pipeline_set_vi_config as *const () as usize)
        }
        "odin_pipeline_insert_custom_effect" => {
            Some(pipeline::odin_pipeline_insert_custom_effect as *const () as usize)
        }
        "odin_pipeline_get_effect_id" => {
            Some(pipeline::odin_pipeline_get_effect_id as *const () as usize)
        }
        "odin_pipeline_get_effect_index" => {
            Some(pipeline::odin_pipeline_get_effect_index as *const () as usize)
        }
        "odin_pipeline_get_effect_type" => {
            Some(pipeline::odin_pipeline_get_effect_type as *const () as usize)
        }
        "odin_pipeline_get_effect_count" => {
            Some(pipeline::odin_pipeline_get_effect_count as *const () as usize)
        }
        "odin_pipeline_move_effect" => {
            Some(pipeline::odin_pipeline_move_effect as *const () as usize)
        }
        "odin_pipeline_remove_effect" => {
            Some(pipeline::odin_pipeline_remove_effect as *const () as usize)
        }
        "odin_socket_create" => Some(misc::odin_socket_create as *const () as usize),
        "odin_socket_info" => Some(misc::odin_socket_info as *const () as usize),
        "odin_socket_send" => Some(misc::odin_socket_send as *const () as usize),
        "odin_socket_reset" => Some(misc::odin_socket_reset as *const () as usize),
        "odin_token_generator_create" => {
            Some(misc::odin_token_generator_create as *const () as usize)
        }
        "odin_token_generator_free" => Some(misc::odin_token_generator_free as *const () as usize),
        "odin_token_generator_get_access_key" => {
            Some(misc::odin_token_generator_get_access_key as *const () as usize)
        }
        "odin_token_generator_get_key_id" => {
            Some(misc::odin_token_generator_get_key_id as *const () as usize)
        }
        "odin_token_generator_get_public_key" => {
            Some(misc::odin_token_generator_get_public_key as *const () as usize)
        }
        "odin_token_generator_sign" => Some(misc::odin_token_generator_sign as *const () as usize),
        "odin_debug_dump_state" => Some(misc::odin_debug_dump_state as *const () as usize),
        "odin_debug_set_logging_hook" => {
            Some(misc::odin_debug_set_logging_hook as *const () as usize)
        }
        _ => None,
    }
}

#[cfg(test)]
use events::{MAX_INBOUND_SOCKETS_PER_PEER, MAX_INBOUND_SOCKETS_PER_ROOM, handle_socket_data};
#[cfg(test)]
use peerparty_core::PeerId;

#[cfg(test)]
mod tests;
