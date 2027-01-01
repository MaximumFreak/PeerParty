use crate::log;
use crate::sys::pe::Export;
use crate::sys::win::LastErrorGuard;

use super::console::{console_note, has_console, hidden_console};
use super::env::{Block, companion_env, scrubbed_env};
use super::filter::{Follow, follow_verdict};
use super::handover::{
    hand_over_when_claimed, is_shared_follow, make_follow_event,
    should_signal_parent_on_child_handover, signal_parent_handover,
};
use super::inject::inject;
use super::path::{image_of, is_peerparty, long_wstr, norm_path};
use super::state::{STATE, is_helper};
use super::types::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateInternal, ProcessInformation,
};

pub(crate) fn attach_kernelbase(exports: &[Export]) -> usize {
    let Some(e) = exports.iter().find(|e| e.name == "CreateProcessInternalW") else {
        log!("child: CreateProcessInternalW not exported");
        return 0;
    };
    // SAFETY: `e.addr` is the `CreateProcessInternalW` export matching `CreateInternal`.
    usize::from(unsafe {
        STATE.create.arm_at(
            e.addr as usize,
            create_hook as CreateInternal,
            "child:",
            "CreateProcessInternalW",
        )
    })
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn create_hook(
        token: usize,
        app: *const u16,
        cmd: *mut u16,
        pa: usize,
        ta: usize,
        inherit: i32,
        flags: u32,
        env: usize,
        dir: *const u16,
        si: usize,
        pi: *mut ProcessInformation,
        new_token: usize,
    ) -> i32 {
        let Some(real) = STATE.create.get() else {
            return 0;
        };
        // A process started while one is being followed (`attach_from_outside` starts
        // `peerparty.exe --attach`) is just started.
        thread_local!(static INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        if INSIDE.with(|i| i.replace(true)) {
            // SAFETY: Forwards caller-provided `CreateProcessInternalW` arguments unchanged to the original function.
            return unsafe { real.call(token, app, cmd, pa, ta, inherit, flags, env, dir, si, pi, new_token) };
        }
        struct Leave;
        impl Drop for Leave {
            fn drop(&mut self) {
                INSIDE.with(|i| i.set(false));
            }
        }
        let _leave = Leave;
        let image = image_of(app, cmd, dir);
        let cmdline = long_wstr(cmd);
        let (flags, console) = match hidden_console(flags, crate::window::wants_hooks(), has_console()) {
            Some(f) => (f, console_note(&image)),
            None => (flags, ""),
        };
        let mode = match follow_verdict(&image, &cmdline) {
            Ok(mode) => mode,
            Err(why) => {
                log!("child: {image} is left alone ({why}){console}");
                // A program left alone gets no PeerParty variables: they mean nothing to it, and
                // the room code and pipe name shouldn't travel on in a crash report's copy of its
                // environment. PeerParty's own program keeps them (its `--attach` needs them).
                let ours = is_peerparty(&norm_path(&image), crate::config::HookConfig::global().process.exe.as_deref().map(norm_path).as_deref());
                if !ours && let Some(block) = scrubbed_env(env, flags & CREATE_UNICODE_ENVIRONMENT != 0) {
                    let (env, flags) = match &block {
                        Block::Wide(b) => (b.as_ptr() as usize, flags | CREATE_UNICODE_ENVIRONMENT),
                        Block::Ansi(b) => (b.as_ptr() as usize, flags),
                    };
                    // SAFETY: `block` stays alive across the call and all other arguments are forwarded from the caller.
                    return unsafe { real.call(token, app, cmd, pa, ta, inherit, flags, env, dir, si, pi, new_token) };
                }
                // SAFETY: Forwards caller-provided `CreateProcessInternalW` arguments unchanged to the original function.
                return unsafe { real.call(token, app, cmd, pa, ta, inherit, flags, env, dir, si, pi, new_token) };
            }
        };
        let asked_suspended = flags & CREATE_SUSPENDED != 0;
        let companion_block = match mode {
            Follow::CompanionServer => {
                let key = crate::net::game_key();
                let game = key.strip_prefix("exe:").unwrap_or(&key).to_string();
                let mut extras = vec![
                    (peerparty_protocol::env::DEDICATED, "1".to_string()),
                    (peerparty_protocol::env::GAME, game),
                ];
                let host = crate::config::HookConfig::global()
                    .process
                    .companion_of
                    .clone()
                    .or_else(|| crate::net::lan().map(|l| l.me().hex()));
                if let Some(host) = host {
                    extras.push((peerparty_protocol::env::COMPANION_OF, host));
                }
                companion_env(env, flags & CREATE_UNICODE_ENVIRONMENT != 0, &extras)
            }
            Follow::SdkHelper => companion_env(env, flags & CREATE_UNICODE_ENVIRONMENT != 0, &[]),
            Follow::Share => {
                let overrides = super::env::share_overrides(&image);
                super::env::with_env_overrides(
                    env,
                    flags & CREATE_UNICODE_ENVIRONMENT != 0,
                    &overrides,
                )
            }
            Follow::HandOver => None,
        };
        let (child_env, child_flags) = match &companion_block {
            Some(Block::Wide(b)) => (b.as_ptr() as usize, flags | CREATE_UNICODE_ENVIRONMENT),
            Some(Block::Ansi(b)) => (b.as_ptr() as usize, flags),
            None => (env, flags),
        };
        // SAFETY: `companion_block` (if any) stays alive across the call and all other arguments are forwarded from the caller.
        let ok = unsafe { real.call(token, app, cmd, pa, ta, inherit, child_flags | CREATE_SUSPENDED, child_env, dir, si, pi, new_token) };
        if ok == 0 || pi.is_null() {
            return ok;
        }
        let _err = LastErrorGuard::new();
        // SAFETY: `CreateProcessInternalW` succeeded and `pi` was verified non-null, so it holds an initialized `ProcessInformation`.
        let info = unsafe { &*pi };
        // Made before the child can run (`--attach` may resume it). The helper has no pipe
        // to give (its game connects at once), and a companion server leaves the parent's
        // overlay and LAN session untouched.
        let event = (matches!(mode, Follow::HandOver | Follow::Share) && !is_helper() && crate::ipc::enabled())
            .then(|| make_follow_event(info.pid, mode == Follow::Share))
            .flatten();
        match inject(info, &image) {
            Ok(()) => {
                match mode {
                    Follow::CompanionServer => log!(
                        "child: peerparty goes into companion server {image} (pid {}){console}",
                        info.pid
                    ),
                    Follow::SdkHelper => log!(
                        "child: peerparty goes into SDK helper {image} (pid {}){console}",
                        info.pid
                    ),
                    Follow::Share => log!(
                        "child: peerparty shares the overlay with {image} (pid {}){console}",
                        info.pid
                    ),
                    Follow::HandOver => {
                        log!("child: peerparty goes into {image} (pid {}){console}", info.pid);
                    }
                }
                if let Some((event, share_ev)) = event {
                    hand_over_when_claimed(
                        event,
                        share_ev,
                        info.process,
                        info.pid,
                        &image,
                        mode == Follow::Share,
                    );
                    if should_signal_parent_on_child_handover(
                        mode == Follow::Share,
                        is_shared_follow(std::process::id()),
                        crate::config::HookConfig::global().process.share_overlay,
                    ) {
                        signal_parent_handover();
                    }
                } else if mode == Follow::HandOver && is_helper() {
                    signal_parent_handover();
                }
            }
            Err(e) => {
                if let Some((event, share_ev)) = event {
                    // SAFETY: `event` and optional `share_ev` are owned event handles returned by `make_follow_event` and closed once here.
                    unsafe {
                        windows_sys::Win32::Foundation::CloseHandle(event as _);
                        if share_ev != 0 {
                            windows_sys::Win32::Foundation::CloseHandle(share_ev as _);
                        }
                    }
                    // Nothing will claim its grant: left listed, this starter would look
                    // pending (`starter_pending`) for the whole run.
                    if let Some(g) = STATE.remove_grant(info.pid) {
                        // SAFETY: `g` was removed from `STATE` and this is its sole owner.
                        unsafe { windows_sys::Win32::Foundation::CloseHandle(g as _) };
                    }
                }
                log!("child: {image} (pid {}) started without peerparty: {e} (flags {flags:#x}, token {token:#x}){console}", info.pid);
            }
        }
        if !asked_suspended {
            // SAFETY: `info.thread` is the valid suspended main thread handle from `CreateProcessInternalW`.
            unsafe { windows_sys::Win32::System::Threading::ResumeThread(info.thread as _) };
        }
        ok
    }
}
