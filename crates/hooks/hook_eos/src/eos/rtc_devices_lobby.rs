//! EOS_RTCAudio device enumeration/selection, EOS_RTCData, lobby RTC room sync,
//! and platform-tick event pumping.

use super::*;

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
pub(super) struct PlatformUserOptions {
    ApiVersion: i32,
    PlatformUserId: *const c_char,
}

#[repr(C)]
struct PlatformUserInfo {
    result: i32,
    client_data: usize,
    user: *const c_char,
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn platform_user(_h: usize, o: *const PlatformUserOptions, cd: usize, cb: usize) {
        let (r, user) = if o.is_null() {
            (INVALID_PARAMETERS, 0)
        } else {
            // SAFETY: `o` was checked non-null above.
            (SUCCESS, intern(&str_of(unsafe { (*o).PlatformUserId })) as usize)
        };
        later(move || {
            let info = PlatformUserInfo { result: r, client_data: cd, user: user as *const c_char };
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn query_devices(_h: usize, _o: usize, cd: usize, cb: usize) {
        later(move || {
            let info = super::super::abi::Completion { ResultCode: SUCCESS, ClientData: cd };
            // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
    }
}

/// Input and output device information share one layout (and the deprecated
/// AudioInputDeviceInfo / AudioOutputDeviceInfo too).
#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct DeviceInfo {
    ApiVersion: i32,
    bDefaultDevice: i32,
    DeviceId: *const c_char,
    DeviceName: *const c_char,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
pub(super) struct IndexOptions {
    ApiVersion: i32,
    DeviceIndex: u32,
}

/// Windows' devices one way, and which is EOS's default (the system default).
fn device_list(output: bool) -> Vec<(voice::Endpoint, bool)> {
    let snap = voice::snapshot();
    let side = snap.side(output);
    side.list
        .iter()
        .map(|e| (e.clone(), side.system.as_deref() == Some(e.id.as_str())))
        .collect()
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn input_count(_h: usize, _o: usize) -> u32 {
        device_list(false).len() as u32
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn output_count(_h: usize, _o: usize) -> u32 {
        device_list(true).len() as u32
    }
}

/// Copies an audio device info struct at `o.DeviceIndex` into `*out`.
///
/// # Safety
/// Non-null `o` and `out` must be valid for reading `IndexOptions` and writing a `usize`.
unsafe fn copy_device(o: *const IndexOptions, out: *mut usize, output: bool) -> i32 {
    if o.is_null() || out.is_null() {
        return INVALID_PARAMETERS;
    }
    // SAFETY: `out` was checked non-null above.
    unsafe { *out = 0 };
    let Some((e, default)) = device_list(output)
        .into_iter()
        // SAFETY: `o` was checked non-null above.
        .nth(unsafe { (*o).DeviceIndex } as usize)
    else {
        return NOT_FOUND;
    };
    let mut keep = Vec::new();
    let info = DeviceInfo {
        ApiVersion: 1,
        bDefaultDevice: default as i32,
        DeviceId: owned_str(&mut keep, &e.id),
        DeviceName: owned_str(&mut keep, &e.name),
    };
    // SAFETY: `out` was checked non-null above.
    unsafe { *out = hand_out(info, keep) };
    SUCCESS
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn copy_input(_h: usize, o: *const IndexOptions, out: *mut usize) -> i32 {
        // SAFETY: `o` and `out` are forwarded from the EOS caller.
        unsafe { copy_device(o, out, false) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn copy_output(_h: usize, o: *const IndexOptions, out: *mut usize) -> i32 {
        // SAFETY: `o` and `out` are forwarded from the EOS caller.
        unsafe { copy_device(o, out, true) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn release_device(p: usize) {
        release(p);
    }
}

/// The deprecated by-index calls hand out a pointer the SDK owns: each distinct
/// device's info is made once and kept.
fn device_by_index(o: *const IndexOptions, output: bool) -> usize {
    struct Kept(DeviceInfo);
    // SAFETY: `Kept` is leaked once and only ever read through immutable `&DeviceInfo`
    // pointers pointing to interned static C strings.
    unsafe impl Send for Kept {}
    if o.is_null() {
        return 0;
    }
    let Some((e, default)) = device_list(output)
        .into_iter()
        // SAFETY: `o` was checked non-null above.
        .nth(unsafe { (*o).DeviceIndex } as usize)
    else {
        return 0;
    };
    let mut kept = super::super::lock_sdk(&STATE.kept, "eos.rtc.kept");
    *kept
        .entry((output, e.id.clone(), e.name.clone(), default))
        .or_insert_with(|| {
            let info = Box::leak(Box::new(Kept(DeviceInfo {
                ApiVersion: 1,
                bDefaultDevice: default as i32,
                DeviceId: intern(&e.id),
                DeviceName: intern(&e.name),
            })));
            &info.0 as *const DeviceInfo as usize
        })
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn input_by_index(_h: usize, o: *const IndexOptions) -> usize {
        device_by_index(o, false)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn output_by_index(_h: usize, o: *const IndexOptions) -> usize {
        device_by_index(o, true)
    }
}

/// Device settings start `{ApiVersion, LocalUserId, RealDeviceId}` (the deprecated
/// SetAudioInput/OutputSettings' DeviceId is in the same place).
#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
pub(super) struct DeviceSettingsOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RealDeviceId: *const c_char,
}

#[repr(C)]
struct DeviceSettingsInfo {
    result: i32,
    client_data: usize,
    device: *const c_char,
}

/// The game's device: an empty id is the default device.
///
/// # Safety
/// If `o` is non-null, it must point to a readable `DeviceSettingsOptions`.
unsafe fn choose(o: *const DeviceSettingsOptions, output: bool) -> Option<String> {
    if o.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees non-null `o` points to a readable `DeviceSettingsOptions`.
    let id = str_of(unsafe { (*o).RealDeviceId });
    voice::choose_device(
        output,
        if id.is_empty() {
            voice::Choice::System
        } else {
            voice::Choice::Device(id.clone())
        },
    );
    Some(id)
}

/// Applies device settings from `o` and completes asynchronously via `cb`.
///
/// # Safety
/// If `o` is non-null, it must point to a readable `DeviceSettingsOptions`.
unsafe fn device_settings(o: *const DeviceSettingsOptions, cd: usize, cb: usize, output: bool) {
    // SAFETY: Caller guarantees non-null `o` points to a readable `DeviceSettingsOptions`.
    let (r, device) = match unsafe { choose(o, output) } {
        Some(id) => (SUCCESS, intern(&id) as usize),
        None => (INVALID_PARAMETERS, 0),
    };
    later(move || {
        let info = DeviceSettingsInfo {
            result: r,
            client_data: cd,
            device: device as *const c_char,
        };
        // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
        unsafe { call(cb, &info) };
    });
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn input_settings(_h: usize, o: *const DeviceSettingsOptions, cd: usize, cb: usize) {
        // SAFETY: `o` is forwarded from the EOS caller.
        unsafe { device_settings(o, cd, cb, false) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn output_settings(_h: usize, o: *const DeviceSettingsOptions, cd: usize, cb: usize) {
        // SAFETY: `o` is forwarded from the EOS caller.
        unsafe { device_settings(o, cd, cb, true) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn old_input_settings(_h: usize, o: *const DeviceSettingsOptions) -> i32 {
        // SAFETY: `o` is forwarded from the EOS caller.
        if unsafe { choose(o, false) }.is_some() { SUCCESS } else { INVALID_PARAMETERS }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn old_output_settings(_h: usize, o: *const DeviceSettingsOptions) -> i32 {
        // SAFETY: `o` is forwarded from the EOS caller.
        if unsafe { choose(o, true) }.is_some() { SUCCESS } else { INVALID_PARAMETERS }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn notify_devices_changed(_h: usize, _o: usize, cd: usize, cb: usize) -> u64 {
        add_listener(Kind::RtcAudioDevices, cb, cd, None)
    }
}

/// Windows' devices changed since the last look: AudioDevicesChanged.
pub(super) fn devices_changed() {
    let now = voice::devices_version();
    let before = STATE.devices_seen.swap(now, Ordering::Relaxed);
    if before == 0 || before == now {
        return;
    }
    #[expect(non_snake_case, reason = "EOS C ABI struct fields")]
    #[repr(C)]
    struct Info {
        ClientData: usize,
    }
    for_each_listener(Kind::RtcAudioDevices, None, |f, cd| {
        // SAFETY: `f` is a registered `RtcAudioDevices` callback and `Info` lives for the call.
        unsafe { call(f, &Info { ClientData: cd }) };
    });
}

// ---- EOS_RTCData ----

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
pub(super) struct SendDataOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    DataLengthBytes: u32,
    pub(super) Data: *const u8,
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn send_data(_h: usize, o: *const SendDataOptions) -> i32 {
        let (Some(lan), false) = (lan(), o.is_null()) else { return INVALID_PARAMETERS };
        // SAFETY: `o` was checked non-null above and points to a `SendDataOptions`.
        let o = unsafe { &*o };
        if o.DataLengthBytes > MAX_DATA {
            return LIMIT_EXCEEDED;
        }
        // SAFETY: `DataLengthBytes` is bounded by `MAX_DATA`; `bounded_bytes` rejects null when non-empty.
        let Some(data) = (unsafe {
            crate::sys::ffi::bounded_bytes(o.Data, o.DataLengthBytes as usize, MAX_DATA as usize)
        }) else {
            return INVALID_PARAMETERS;
        };
        let data = data.to_vec();
        let room = str_of(o.RoomName);
        if voice::send_data(lan, &key(&room), &data) { SUCCESS } else { NOT_FOUND }
    }
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
pub(super) struct DataSendingOptions {
    ApiVersion: i32,
    LocalUserId: usize,
    RoomName: *const c_char,
    bDataEnabled: i32,
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn data_sending(_h: usize, o: *const DataSendingOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return complete(cb, cd, INVALID_PARAMETERS, 0, "", 0i32);
        }
        // SAFETY: `o` was checked non-null above and points to a `DataSendingOptions`.
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let ok = voice::set_data_sending(&key(&room), o.bDataEnabled != 0);
        complete(cb, cd, if ok { SUCCESS } else { NOT_FOUND }, o.LocalUserId, &room, o.bDataEnabled);
    }
}

crate::sys::ffi::ffi_fn! {
    /// Receiving data is always on (the data is the game's own; it can ignore it).
    pub(super) unsafe extern "system" fn data_receiving(_h: usize, o: *const ReceivingOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return complete(cb, cd, INVALID_PARAMETERS, 0, "", PeerFlag { peer: 0, flag: 0 });
        }
        // SAFETY: `o` was checked non-null above and points to a `ReceivingOptions`.
        let o = unsafe { &*o };
        let room = str_of(o.RoomName);
        let ok = voice::joined(&key(&room));
        complete(cb, cd, if ok { SUCCESS } else { NOT_FOUND }, o.LocalUserId, &room, PeerFlag { peer: o.ParticipantId, flag: o.bEnabled });
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn notify_data(_h: usize, o: *const RoomOptions, cd: usize, cb: usize) -> u64 {
        notify_room(Kind::RtcData, o, cd, cb)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn notify_data_participant(_h: usize, o: *const RoomOptions, cd: usize, cb: usize) -> u64 {
        let id = notify_room(Kind::RtcDataParticipant, o, cd, cb);
        replay_members(o, id, move |me, name, puid| {
            let info = DataParticipantInfo {
                ClientData: cd,
                LocalUserId: me,
                RoomName: name,
                ParticipantId: puid,
                DataStatus: DATA_ENABLED,
            };
            // SAFETY: `cb` is a registered listener (checked by `replay_members`) and `info` lives for the call.
            unsafe { call(cb, &info) };
        });
        id
    }
}

// ---- the lobby's room ----

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
pub(super) struct LobbyRoomOptions {
    pub(super) ApiVersion: i32,
    pub(super) LobbyId: *const c_char,
    pub(super) LocalUserId: usize,
    pub(super) LocalRTCOptions: usize,
}

/// Whether we're in `lobby` and it has a voice room.
fn in_room_lobby(lobby: &str) -> bool {
    lan().is_some_and(|l| {
        l.my_lobbies("eos.lobby")
            .iter()
            .any(|x| x.id == lobby && lobby_has_room(x))
    })
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn get_rtc_room_name(
        _h: usize,
        o: *const LobbyRoomOptions,
        out: *mut c_char,
        len: *mut u32,
    ) -> i32 {
        if o.is_null() || len.is_null() {
            return INVALID_PARAMETERS;
        }
        // Asking is no reason to start voice: only a lobby with a room has one.
        // SAFETY: `o` was checked non-null above.
        let lobby = str_of(unsafe { (*o).LobbyId });
        if !in_room_lobby(&lobby) {
            return NOT_FOUND;
        }
        let name = lobby_room(&lobby);
        let need = name.len() as u32 + 1;
        // SAFETY: `len` was checked non-null above.
        let have = unsafe { *len };
        // SAFETY: `len` was checked non-null above.
        unsafe { *len = need };
        if out.is_null() || have < need {
            return LIMIT_EXCEEDED;
        }
        // SAFETY: `out` is non-null and `have >= name.len() + 1`.
        unsafe {
            std::ptr::copy_nonoverlapping(name.as_ptr(), out as *mut u8, name.len());
            *out.add(name.len()) = 0;
        }
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn is_rtc_room_connected(_h: usize, o: *const LobbyRoomOptions, out: *mut i32) -> i32 {
        if o.is_null() || out.is_null() {
            return INVALID_PARAMETERS;
        }
        // SAFETY: `o` was checked non-null above.
        let lobby = str_of(unsafe { (*o).LobbyId });
        if !in_room_lobby(&lobby) {
            return NOT_FOUND;
        }
        // SAFETY: `out` was checked non-null above.
        unsafe { *out = voice::joined(&key(&lobby_room(&lobby))) as i32 };
        SUCCESS
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn notify_lobby_room(_h: usize, _o: usize, cd: usize, cb: usize) -> u64 {
        add_listener(Kind::LobbyRtcConnection, cb, cd, None)
    }
}

#[repr(C)]
struct LobbyRoomDone {
    result: i32,
    client_data: usize,
    lobby: *const c_char,
}

fn lobby_done(cb: usize, cd: usize, r: i32, lobby: &str) {
    let lobby = intern(lobby) as usize;
    later(move || {
        let info = LobbyRoomDone {
            result: r,
            client_data: cd,
            lobby: lobby as *const c_char,
        };
        // SAFETY: Caller supplied completion callback `cb` and `info` lives for the call.
        unsafe { call(cb, &info) };
    });
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn join_lobby_room(_h: usize, o: *const LobbyRoomOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return lobby_done(cb, cd, INVALID_PARAMETERS, "");
        }
        // SAFETY: `o` was checked non-null above and points to a `LobbyRoomOptions`.
        let o = unsafe { &*o };
        let lobby = str_of(o.LobbyId);
        if !in_room_lobby(&lobby) {
            return lobby_done(cb, cd, NOT_FOUND, &lobby);
        }
        lobby_voice_for(&lobby, o.LocalRTCOptions);
        super::super::lock_sdk(&STATE.lobby_rooms, "eos.rtc.lobby_rooms").remove(&lobby);
        // Join voice now (without waiting for the tick's throttle), but defer the
        // notification callback until EOS_Platform_Tick so callers never see a
        // re-entrant callback before join_lobby_room returns.
        sync_lobby_rooms_now(true);
        lobby_done(cb, cd, SUCCESS, &lobby);
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn leave_lobby_room(_h: usize, o: *const LobbyRoomOptions, cd: usize, cb: usize) {
        if o.is_null() {
            return lobby_done(cb, cd, INVALID_PARAMETERS, "");
        }
        // SAFETY: `o` was checked non-null above.
        let lobby = str_of(unsafe { (*o).LobbyId });
        let Some(lan) = lan() else { return lobby_done(cb, cd, NOT_FOUND, &lobby) };
        let left = voice::leave(lan, &key(&lobby_room(&lobby)));
        if left {
            super::super::lock_sdk(&STATE.lobby_rooms, "eos.rtc.lobby_rooms").insert(lobby.clone(), false);
            let left_lobby = lobby.clone();
            later(move || fire_lobby_room(&left_lobby, false));
        }
        lobby_done(cb, cd, if left { SUCCESS } else { NOT_FOUND }, &lobby);
    }
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
pub(super) struct LobbyRoomChanged {
    ClientData: usize,
    LobbyId: *const c_char,
    LocalUserId: usize,
    pub(super) bIsConnected: i32,
    DisconnectReason: i32,
}

fn fire_lobby_room(lobby: &str, connected: bool) {
    let id = intern(lobby);
    for_each_listener(Kind::LobbyRtcConnection, None, |f, cd| {
        let info = LobbyRoomChanged {
            ClientData: cd,
            LobbyId: id,
            LocalUserId: local(),
            bIsConnected: connected as i32,
            DisconnectReason: SUCCESS,
        };
        // SAFETY: `f` is a registered `LobbyRtcConnection` callback and `info` lives for the call.
        unsafe { call(f, &info) };
    });
}

/// Lobby rooms follow the lobbies: joined when we're in a lobby (unless the game left
/// its room by hand), left with it.
fn sync_lobby_rooms() {
    // Every tick: looked at four times a second at most.
    {
        let mut last = super::super::lock_sdk(&STATE.last_sync, "eos.rtc.last");
        if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(250)) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    sync_lobby_rooms_now(false);
}

fn sync_lobby_rooms_now(defer_notify: bool) {
    let Some(lan) = lan() else { return };
    // Only lobbies with a voice room: each joined as the game asked for it.
    let lobbies: Vec<String> = lan
        .my_lobbies("eos.lobby")
        .into_iter()
        .filter(lobby_has_room)
        .map(|l| l.id)
        .collect();
    let mut changes = Vec::new();
    let gone: Vec<String>;
    {
        let mut rooms = super::super::lock_sdk(&STATE.lobby_rooms, "eos.rtc.lobby_rooms");
        for l in &lobbies {
            if !rooms.contains_key(l) {
                rooms.insert(l.clone(), true);
                changes.push((l.clone(), true));
            }
        }
        gone = rooms
            .keys()
            .filter(|l| !lobbies.contains(l))
            .cloned()
            .collect();
        for l in &gone {
            if rooms.remove(l) == Some(true) {
                changes.push((l.clone(), false));
            }
        }
    }
    if !gone.is_empty() {
        let mut wishes = super::super::lock_sdk(&STATE.lobby_wishes, "eos.rtc.lobby_wishes");
        for l in &gone {
            wishes.remove(l);
        }
    }
    for (l, join) in changes {
        let room = key(&lobby_room(&l));
        if join {
            let wish = super::super::lock_sdk(&STATE.lobby_wishes, "eos.rtc.lobby_wishes")
                .get(&l)
                .copied()
                .unwrap_or_default();
            voice::join(lan, &room, !wish.manual_in, !wish.manual_out);
            if wish.muted {
                voice::set_sending(&room, false);
            }
        } else {
            voice::leave(lan, &room);
        }
        if defer_notify {
            later(move || fire_lobby_room(&l, join));
        } else {
            fire_lobby_room(&l, join);
        }
    }
}

// ---- events ----

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
pub(super) struct ParticipantStatusInfo {
    pub(super) ClientData: usize,
    pub(super) LocalUserId: usize,
    pub(super) RoomName: *const c_char,
    pub(super) ParticipantId: usize,
    pub(super) ParticipantStatus: i32,
    pub(super) ParticipantMetadataCount: u32,
    pub(super) ParticipantMetadata: usize,
    pub(super) bParticipantInBlocklist: i32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct AudioParticipantInfo {
    ClientData: usize,
    LocalUserId: usize,
    RoomName: *const c_char,
    ParticipantId: usize,
    bSpeaking: i32,
    AudioStatus: i32,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
pub(super) struct BeforeRenderInfo {
    ClientData: usize,
    LocalUserId: usize,
    RoomName: *const c_char,
    Buffer: *mut AudioBuffer,
    pub(super) ParticipantId: usize,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
pub(super) struct DataReceivedInfo {
    ClientData: usize,
    LocalUserId: usize,
    RoomName: *const c_char,
    DataLengthBytes: u32,
    pub(super) Data: *const u8,
    ParticipantId: usize,
}

#[expect(non_snake_case, reason = "EOS C ABI struct fields")]
#[repr(C)]
struct DataParticipantInfo {
    ClientData: usize,
    LocalUserId: usize,
    RoomName: *const c_char,
    ParticipantId: usize,
    DataStatus: i32,
}

pub fn on_event(lan: &Lan, ev: &Event) {
    voice::on_event(lan, ev);
}

/// Runs from EOS_Platform_Tick: room traffic becomes the game's notifications.
pub fn pump(lan: &Lan) {
    sync_lobby_rooms();
    devices_changed();
    voice::pump(lan);
    let me = local();
    for k in voice::rooms() {
        let Some(room) = k.strip_prefix("eos:") else {
            continue;
        };
        let name = intern(room);
        for ev in voice::take(&k) {
            match ev {
                RoomEvent::Joined(p) | RoomEvent::Left(p) => {
                    let joined = matches!(ev, RoomEvent::Joined(_));
                    trace("RTC participant", || format!("{room} {p} joined={joined}"));
                    let puid = ids::puid(p);
                    for_each_listener(Kind::RtcParticipantStatus, Some(room), |f, cd| {
                        let info = ParticipantStatusInfo {
                            ClientData: cd,
                            LocalUserId: me,
                            RoomName: name,
                            ParticipantId: puid,
                            ParticipantStatus: if joined { STATUS_JOINED } else { STATUS_LEFT },
                            ParticipantMetadataCount: 0,
                            ParticipantMetadata: 0,
                            bParticipantInBlocklist: 0,
                        };
                        // SAFETY: `f` is a registered `RtcParticipantStatus` callback and `info` lives for the call.
                        unsafe { call(f, &info) };
                    });
                    if joined {
                        for_each_listener(Kind::RtcDataParticipant, Some(room), |f, cd| {
                            let info = DataParticipantInfo {
                                ClientData: cd,
                                LocalUserId: me,
                                RoomName: name,
                                ParticipantId: puid,
                                DataStatus: DATA_ENABLED,
                            };
                            // SAFETY: `f` is a registered `RtcDataParticipant` callback and `info` lives for the call.
                            unsafe { call(f, &info) };
                        });
                    }
                }
                RoomEvent::Speaking(p, speaking) => {
                    for_each_listener(Kind::RtcAudioParticipant, Some(room), |f, cd| {
                        let info = AudioParticipantInfo {
                            ClientData: cd,
                            LocalUserId: me,
                            RoomName: name,
                            ParticipantId: ids::puid(p),
                            bSpeaking: speaking as i32,
                            AudioStatus: AUDIO_ENABLED,
                        };
                        // SAFETY: `f` is a registered `RtcAudioParticipant` callback and `info` lives for the call.
                        unsafe { call(f, &info) };
                    });
                }
                RoomEvent::Audio(p, mut frame) => {
                    let ch = frame.channels.max(1);
                    let mut buffer = AudioBuffer {
                        ApiVersion: 1,
                        Frames: if frame.samples.is_empty() {
                            std::ptr::null_mut()
                        } else {
                            frame.samples.as_mut_ptr()
                        },
                        FramesCount: frame.samples.len() as u32 / ch,
                        SampleRate: frame.rate,
                        Channels: ch,
                    };
                    for_each_listener(Kind::RtcBeforeRender, Some(room), |f, cd| {
                        let info = BeforeRenderInfo {
                            ClientData: cd,
                            LocalUserId: me,
                            RoomName: name,
                            Buffer: &mut buffer,
                            ParticipantId: ids::puid(p),
                        };
                        // SAFETY: `f` is a registered `RtcBeforeRender` callback and `info`/`buffer` live for the call.
                        unsafe { call(f, &info) };
                    });
                }
                // The SDK never delivers more; a game's buffer may be sized to it.
                RoomEvent::Data(_, data) if data.len() > MAX_DATA as usize => {}
                RoomEvent::Data(p, data) => {
                    for_each_listener(Kind::RtcData, Some(room), |f, cd| {
                        let info = DataReceivedInfo {
                            ClientData: cd,
                            LocalUserId: me,
                            RoomName: name,
                            DataLengthBytes: data.len() as u32,
                            Data: if data.is_empty() {
                                std::ptr::null()
                            } else {
                                data.as_ptr()
                            },
                            ParticipantId: ids::puid(p),
                        };
                        // SAFETY: `f` is a registered `RtcData` callback and `info` lives for the call.
                        unsafe { call(f, &info) };
                    });
                }
            }
        }
    }
}
