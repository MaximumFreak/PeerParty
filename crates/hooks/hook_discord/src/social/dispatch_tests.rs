use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use peerparty_core::sync::traced::Mutex;

use super::abi::{
    Discord_AudioDevice, Discord_AudioDeviceSpan, Discord_Client, Discord_ClientResult,
    Discord_DiscordClientGuildVoiceSnapshot, Discord_GuildChannelSpan, Discord_GuildMinimalSpan,
    Discord_String, Discord_UserHandle, Discord_VoiceSettings,
};
use super::client::{
    Discord_Client_AcceptActivityInvite, Discord_Client_Authorize, Discord_Client_Drop,
    Discord_Client_ExchangeChildToken, Discord_Client_FetchCurrentUser,
    Discord_Client_GetCurrentInputDevice, Discord_Client_GetDiscordClientConnectedUser,
    Discord_Client_GetDiscordClientGuildVoiceChannel,
    Discord_Client_GetDiscordClientGuildVoiceChannels, Discord_Client_GetGuildChannels,
    Discord_Client_GetOutputDevices, Discord_Client_GetUserGuilds, Discord_Client_GetVoiceSettings,
    Discord_Client_Init, Discord_Client_JoinLinkedLobbyGuild, Discord_RunCallbacks,
};
use super::handles::{
    Discord_AudioDevice_Drop, Discord_ClientResult_Drop,
    Discord_DiscordClientGuildVoiceSnapshot_Drop, Discord_UserHandle_Drop,
    Discord_VoiceSettings_Drop, is_opaque_live, live_opaque_count,
};

static CALLS: AtomicUsize = AtomicUsize::new(0);
static RESULTS: Mutex<Vec<usize>> = Mutex::new("test.discord.results", Vec::new());
static USERS: Mutex<Vec<usize>> = Mutex::new("test.discord.users", Vec::new());
static DEVICES: Mutex<Vec<usize>> = Mutex::new("test.discord.devices", Vec::new());
static VOICE_SETTINGS: Mutex<Vec<usize>> = Mutex::new("test.discord.voice_settings", Vec::new());
static SNAPSHOTS: Mutex<Vec<usize>> = Mutex::new("test.discord.snapshots", Vec::new());

unsafe fn record_result(res: *mut Discord_ClientResult) {
    if !res.is_null() {
        // SAFETY: Caller passes a valid `Discord_ClientResult*` transferring ownership of `opaque`.
        RESULTS.lock().push(unsafe { (*res).opaque as usize });
    }
}

unsafe extern "C" fn on_guilds(
    res: *mut Discord_ClientResult,
    _span: Discord_GuildMinimalSpan,
    _ud: *mut c_void,
) {
    // SAFETY: `res` is valid for the callback invocation.
    unsafe { record_result(res) };
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_channels(
    res: *mut Discord_ClientResult,
    _span: Discord_GuildChannelSpan,
    _ud: *mut c_void,
) {
    // SAFETY: `res` is valid for the callback invocation.
    unsafe { record_result(res) };
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_res_str(
    res: *mut Discord_ClientResult,
    _s: Discord_String,
    _ud: *mut c_void,
) {
    // SAFETY: `res` is valid for the callback invocation.
    unsafe { record_result(res) };
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_auth(
    res: *mut Discord_ClientResult,
    _code: Discord_String,
    _redir: Discord_String,
    _ud: *mut c_void,
) {
    // SAFETY: `res` is valid for the callback invocation.
    unsafe { record_result(res) };
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_child_token(
    res: *mut Discord_ClientResult,
    _tok: Discord_String,
    _ty: i32,
    _exp: i32,
    _scopes: Discord_String,
    _ud: *mut c_void,
) {
    // SAFETY: `res` is valid for the callback invocation.
    unsafe { record_result(res) };
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_fetch_user(
    res: *mut Discord_ClientResult,
    _id: u64,
    _name: Discord_String,
    _ud: *mut c_void,
) {
    // SAFETY: `res` is valid for the callback invocation.
    unsafe { record_result(res) };
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_connected_user(
    res: *mut Discord_ClientResult,
    user: *mut Discord_UserHandle,
    _ud: *mut c_void,
) {
    // SAFETY: `res` and `user` are valid for the callback invocation.
    unsafe {
        record_result(res);
        if !user.is_null() {
            USERS.lock().push((*user).opaque as usize);
        }
    }
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_device(dev: *const Discord_AudioDevice, _ud: *mut c_void) {
    if !dev.is_null() {
        // SAFETY: `dev` is valid for the callback invocation.
        DEVICES.lock().push(unsafe { (*dev).opaque as usize });
    }
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_devices(span: Discord_AudioDeviceSpan, _ud: *mut c_void) {
    if !span.ptr.is_null() {
        let mut out = DEVICES.lock();
        for i in 0..span.size {
            // SAFETY: `span.ptr` spans `span.size` initialized `Discord_AudioDevice` values.
            out.push(unsafe { (*span.ptr.add(i)).opaque as usize });
        }
    }
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_voice_settings(
    res: *mut Discord_ClientResult,
    vs: *mut Discord_VoiceSettings,
    _ud: *mut c_void,
) {
    // SAFETY: `res` and `vs` are valid for the callback invocation.
    unsafe {
        record_result(res);
        if !vs.is_null() {
            VOICE_SETTINGS.lock().push((*vs).opaque as usize);
        }
    }
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_guild_voice(
    res: *mut Discord_ClientResult,
    snap: *mut Discord_DiscordClientGuildVoiceSnapshot,
    _ud: *mut c_void,
) {
    // SAFETY: `res` and `snap` are valid for the callback invocation.
    unsafe {
        record_result(res);
        if !snap.is_null() {
            SNAPSHOTS.lock().push((*snap).opaque as usize);
        }
    }
    CALLS.fetch_add(1, Ordering::Relaxed);
}

#[test]
fn callbacks_transfer_opaque_ownership_to_caller() {
    let _g = crate::test_guard();
    CALLS.store(0, Ordering::Relaxed);
    RESULTS.lock().clear();
    USERS.lock().clear();
    DEVICES.lock().clear();
    VOICE_SETTINGS.lock().clear();
    SNAPSHOTS.lock().clear();

    let mut client = Discord_Client::default();
    // SAFETY: Exercising client callbacks with a valid stack client and null userData.
    unsafe {
        Discord_Client_Init(&mut client);
        let baseline = live_opaque_count();

        Discord_Client_GetUserGuilds(&mut client, Some(on_guilds), None, std::ptr::null_mut());
        Discord_Client_GetGuildChannels(
            &mut client,
            1,
            Some(on_channels),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_JoinLinkedLobbyGuild(
            &mut client,
            1,
            None,
            None,
            std::ptr::null_mut(),
            Some(on_res_str),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_AcceptActivityInvite(
            &mut client,
            std::ptr::null_mut(),
            Some(on_res_str),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_AcceptActivityInvite(
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            Some(on_res_str),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_Authorize(
            &mut client,
            std::ptr::null_mut(),
            Some(on_auth),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_ExchangeChildToken(
            &mut client,
            Discord_String::default(),
            1,
            Some(on_child_token),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_FetchCurrentUser(
            &mut client,
            0,
            Discord_String::default(),
            Some(on_fetch_user),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_GetDiscordClientConnectedUser(
            &mut client,
            1,
            Some(on_connected_user),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_GetCurrentInputDevice(
            &mut client,
            Some(on_device),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_GetOutputDevices(&mut client, Some(on_devices), None, std::ptr::null_mut());
        Discord_Client_GetVoiceSettings(
            &mut client,
            Some(on_voice_settings),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_GetDiscordClientGuildVoiceChannel(
            &mut client,
            1,
            Some(on_guild_voice),
            None,
            std::ptr::null_mut(),
        );
        Discord_Client_GetDiscordClientGuildVoiceChannels(
            &mut client,
            1,
            Some(on_channels),
            None,
            std::ptr::null_mut(),
        );

        Discord_RunCallbacks();
        assert_eq!(CALLS.load(Ordering::Relaxed), 14);

        // Shallow-copied handles must remain live after callbacks return until caller calls Drop.
        let results: Vec<usize> = std::mem::take(&mut *RESULTS.lock());
        let users: Vec<usize> = std::mem::take(&mut *USERS.lock());
        let devices: Vec<usize> = std::mem::take(&mut *DEVICES.lock());
        let voice_settings: Vec<usize> = std::mem::take(&mut *VOICE_SETTINGS.lock());
        let snapshots: Vec<usize> = std::mem::take(&mut *SNAPSHOTS.lock());

        assert_eq!(results.len(), 12);
        assert_eq!(users.len(), 1);
        assert_eq!(devices.len(), 2);
        assert_eq!(voice_settings.len(), 1);
        assert_eq!(snapshots.len(), 1);

        for ptr in results
            .iter()
            .chain(users.iter())
            .chain(devices.iter())
            .chain(voice_settings.iter())
            .chain(snapshots.iter())
        {
            assert!(
                is_opaque_live(*ptr as *mut c_void),
                "callback-transferred opaque must remain live until caller calls Discord_*_Drop"
            );
        }

        for ptr in results {
            let mut h = Discord_ClientResult {
                opaque: ptr as *mut c_void,
            };
            Discord_ClientResult_Drop(&mut h);
        }
        for ptr in users {
            let mut h = Discord_UserHandle {
                opaque: ptr as *mut c_void,
            };
            Discord_UserHandle_Drop(&mut h);
        }
        for ptr in devices {
            let mut h = Discord_AudioDevice {
                opaque: ptr as *mut c_void,
            };
            Discord_AudioDevice_Drop(&mut h);
        }
        for ptr in voice_settings {
            let mut h = Discord_VoiceSettings {
                opaque: ptr as *mut c_void,
            };
            Discord_VoiceSettings_Drop(&mut h);
        }
        for ptr in snapshots {
            let mut h = Discord_DiscordClientGuildVoiceSnapshot {
                opaque: ptr as *mut c_void,
            };
            Discord_DiscordClientGuildVoiceSnapshot_Drop(&mut h);
        }

        assert_eq!(
            live_opaque_count(),
            baseline,
            "all callback-transferred opaques must be freed once caller calls Discord_*_Drop"
        );
        Discord_Client_Drop(&mut client);
    }
}
