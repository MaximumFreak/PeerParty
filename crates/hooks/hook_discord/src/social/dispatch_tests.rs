use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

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
use super::handles::live_opaque_count;

static CALLS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn on_guilds(
    _res: *mut Discord_ClientResult,
    _span: Discord_GuildMinimalSpan,
    _ud: *mut c_void,
) {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_channels(
    _res: *mut Discord_ClientResult,
    _span: Discord_GuildChannelSpan,
    _ud: *mut c_void,
) {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_res_str(
    _res: *mut Discord_ClientResult,
    _s: Discord_String,
    _ud: *mut c_void,
) {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_auth(
    _res: *mut Discord_ClientResult,
    _code: Discord_String,
    _redir: Discord_String,
    _ud: *mut c_void,
) {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_child_token(
    _res: *mut Discord_ClientResult,
    _tok: Discord_String,
    _ty: i32,
    _exp: i32,
    _scopes: Discord_String,
    _ud: *mut c_void,
) {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_fetch_user(
    _res: *mut Discord_ClientResult,
    _id: u64,
    _name: Discord_String,
    _ud: *mut c_void,
) {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_connected_user(
    _res: *mut Discord_ClientResult,
    _user: *mut Discord_UserHandle,
    _ud: *mut c_void,
) {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_device(_dev: *const Discord_AudioDevice, _ud: *mut c_void) {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_devices(_span: Discord_AudioDeviceSpan, _ud: *mut c_void) {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_voice_settings(
    _res: *mut Discord_ClientResult,
    _vs: *mut Discord_VoiceSettings,
    _ud: *mut c_void,
) {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn on_guild_voice(
    _res: *mut Discord_ClientResult,
    _snap: *mut Discord_DiscordClientGuildVoiceSnapshot,
    _ud: *mut c_void,
) {
    CALLS.fetch_add(1, Ordering::Relaxed);
}

#[test]
fn scoped_callbacks_do_not_leak_live_opaques() {
    let _g = crate::test_guard();
    CALLS.store(0, Ordering::Relaxed);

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
        assert_eq!(
            live_opaque_count(),
            baseline,
            "callback-scoped opaques must be dropped when callbacks return"
        );
        Discord_Client_Drop(&mut client);
    }
}
