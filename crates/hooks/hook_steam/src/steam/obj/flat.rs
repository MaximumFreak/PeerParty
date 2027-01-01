use super::*;

// ---- the flat API's methods ----

pub(super) const FLAT_THUNK: usize = 112;

/// Methods that return a class or struct by value (a CSteamID, a SteamIPAddress_t, an
/// Input*ActionData_t / InputMotionData_t). The C++ method returns it through a hidden
/// pointer after `this`; the flat function in a register, or through a hidden pointer
/// before `self`. A trampoline can't bridge that: PeerParty's own get adapters
/// (`adapters`), the rest stay with steam_api's flat function.
pub(super) const RETURNS_CLASS: &[&str] = &[
    "GetSteamID",
    "GetFriendByIndex",
    "GetClanByIndex",
    "GetClanOwner",
    "GetClanOfficerByIndex",
    "GetChatMemberByIndex",
    "GetCoplayFriend",
    "GetFriendFromSourceByIndex",
    "GetLobbyByIndex",
    "GetLobbyMemberByIndex",
    "GetLobbyOwner",
    "CreateUnauthenticatedUserConnection",
    "GetPublicIP",
    "GetAppOwner",
    "GetDigitalActionData",
    "GetAnalogActionData",
    "GetMotionData",
];

/// "SteamAPI_ISteamUser_GetSteamID" -> ("SteamUser", "GetSteamID"), for the interfaces
/// PeerParty stands in for.
pub(super) fn flat_interface(name: &str) -> Option<(&str, &str)> {
    let (iface, method) = name.strip_prefix("SteamAPI_I")?.split_once('_')?;
    let ours = matches!(
        iface,
        "SteamUser"
            | "SteamFriends"
            | "SteamMatchmaking"
            | "SteamMatchmakingServers"
            | "SteamNetworking"
            | "SteamNetworkingSockets"
            | "SteamNetworkingMessages"
            | "SteamNetworkingUtils"
            | "SteamGameServer"
            | "SteamClient"
            | "SteamUtils"
            | "SteamRemoteStorage"
            | "SteamApps"
            | "SteamUserStats"
            | "SteamUGC"
            | "SteamInput"
            | "SteamController"
    );
    (ours && !method.is_empty()).then_some((iface, method))
}

/// The C++ method a flat function can be trampolined to.
pub(super) fn flat_method(name: &str) -> Option<&str> {
    flat_interface(name)
        .map(|(_, m)| m)
        .filter(|m| !RETURNS_CLASS.contains(m))
}

/// The stand-in's own method `name` (PeerParty's, or the stub to the real one), when
/// `this` is a stand-in whose version has that method.
///
/// # Safety
/// If `this` is registered in `STATE.reals`, it must point to a live `Proxy` with a valid vtable.
pub(super) unsafe fn member(this: usize, name: &str) -> Option<usize> {
    if !STATE.reals.read().contains_key(&this) {
        return None;
    }
    // SAFETY: `this` is a registered stand-in key in `STATE.reals`, which only stores leaked `Proxy` allocations.
    let proxy = unsafe { &*(this as *const Proxy) };
    let i = stand_in_slot(proxy.version, name)?;
    // SAFETY: `stand_in_slot` returned an in-bounds slot index for `proxy.vtable`.
    Some(unsafe { (*proxy.vtable.add(i)).load(std::sync::atomic::Ordering::Acquire) })
}

/// Fallback for flat API calls into an older interface version whose vtable entry carries
/// an arity suffix (`Method~N`) because a newer SDK later changed the signature. Matches
/// only when there is a single `{name}~<digits>` slot so overloaded methods are never
/// mis-dispatched.
pub(super) fn unique_suffixed_slot(version: &str, name: &str) -> Option<usize> {
    let names = layout(version)?.1;
    let mut matches = names.iter().enumerate().filter(|(_, entry)| {
        entry
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('~'))
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    });
    let (idx, _) = matches.next()?;
    matches.next().is_none().then_some(idx)
}

pub(super) fn resolve_stand_in_slot(version: &str, name: &str) -> Option<usize> {
    let find = |n: &str| slot(version, n).or_else(|| unique_suffixed_slot(version, n));
    find(name).or_else(|| name.strip_suffix("_DEPRECATED").and_then(find))
}

/// `slot` for a stand-in's version (one of vt.rs's own strings), remembered: every flat
/// API call through a stand-in asks, and `slot` searches the tables by name.
pub(super) fn stand_in_slot(version: &'static str, name: &str) -> Option<usize> {
    let key = version.as_ptr() as usize;
    if let Some(&i) = STATE.slots.read().get(&key).and_then(|m| m.get(name)) {
        return i;
    }
    let i = resolve_stand_in_slot(version, name);
    STATE
        .slots
        .write()
        .entry(key)
        .or_default()
        .insert(name.to_string(), i);
    i
}

crate::sys::ffi::ffi_fn! {
    /// Where flat method `i` goes for `self`: the stand-in's own method, as Valve's flat
    /// functions call it; else steam_api's own flat function, with the real object written
    /// back over the `self` the trampoline saved.
    #[cfg(not(target_arch = "x86"))]
    extern "C" fn flat_target(this: usize, i: usize, saved_this: *mut usize) -> usize {
        let Some((methods, _)) = STATE.flat.methods.get() else {
            return 0;
        };
        let Some((_, real, method)) = methods.get(i) else {
            return 0;
        };
        // SAFETY: `this` is the flat-API `self` pointer supplied by the caller.
        if let Some(f) = unsafe { member(this, method) } {
            return f;
        }
        if !saved_this.is_null() {
            // SAFETY: trampoline passes a valid stack slot pointer for `saved_this`.
            unsafe { *saved_this = unwrap(this) };
        }
        *real
    }
}

crate::sys::ffi::ffi_fn! {
    /// x86: as `flat_target`, with whether the target is the stand-in's (thiscall) method
    /// in the high half, else steam_api's own (cdecl) flat function.
    #[cfg(target_arch = "x86")]
    extern "C" fn flat_target32(this: usize, i: usize, saved_this: *mut usize) -> u64 {
        let Some((methods, _)) = STATE.flat.methods.get() else {
            return 0;
        };
        let Some((_, real, method)) = methods.get(i) else {
            return 0;
        };
        // SAFETY: `this` is the flat-API `self` pointer supplied by the caller.
        if let Some(f) = unsafe { member(this, method) } {
            return 1 << 32 | f as u64;
        }
        if !saved_this.is_null() {
            // SAFETY: trampoline passes a valid stack slot pointer for `saved_this`.
            unsafe { *saved_this = unwrap(this) };
        }
        *real as u64
    }
}

/// Encodes the x86 flat-API trampoline for method index `i` calling `target`.
/// Copies a fixed 96 bytes (24 dwords) of stack arguments for the stand-in thiscall
/// path—a simple trade-off that covers all known Steam flat signatures without
/// per-method arity metadata, while `lea esp,[ebp-8]` restores the stack afterward.
#[cfg(any(target_arch = "x86", test))]
pub(super) fn encode_flat_thunk_x86(i: usize, target: u32) -> Vec<u8> {
    const ARGS: u8 = 24; // 24 dwords = 96 bytes copied
    // push ebp; mov ebp,esp; lea eax,[ebp+8]; push eax; push i; push dword [ebp+8]
    let mut c: Vec<u8> = vec![0x55, 0x89, 0xE5, 0x8D, 0x45, 0x08, 0x50, 0x68];
    c.extend((i as u32).to_le_bytes());
    c.extend([0xFF, 0x75, 0x08]);
    // mov eax, flat_target32; call eax; add esp,12
    c.push(0xB8);
    c.extend(target.to_le_bytes());
    c.extend([0xFF, 0xD0, 0x83, 0xC4, 0x0C]);
    // test eax,eax; jnz dispatch; xor edx,edx; mov esp,ebp; pop ebp; ret
    // Returns 0 cleanly instead of jumping to 0x0 when resolution fails.
    c.extend([0x85, 0xC0, 0x75, 0x06, 0x31, 0xD2, 0x89, 0xEC, 0x5D, 0xC3]);
    // dispatch: test edx,edx; jnz member
    c.extend([0x85, 0xD2, 0x75, 0x05]);
    // steam_api's own: mov esp,ebp; pop ebp; jmp eax
    c.extend([0x89, 0xEC, 0x5D, 0xFF, 0xE0]);
    // member: push esi; push edi; sub esp,ARGS*4; lea esi,[ebp+12]; mov edi,esp;
    // mov ecx,ARGS; rep movsd; mov ecx,[ebp+8]; call eax
    c.extend([
        0x56,
        0x57,
        0x83,
        0xEC,
        ARGS * 4,
        0x8D,
        0x75,
        0x0C,
        0x89,
        0xE7,
        0xB9,
    ]);
    c.extend((ARGS as u32).to_le_bytes());
    c.extend([0xF3, 0xA5, 0x8B, 0x4D, 0x08, 0xFF, 0xD0]);
    // lea esp,[ebp-8]; pop edi; pop esi; pop ebp; ret (eax, edx and st0 kept)
    c.extend([0x8D, 0x65, 0xF8, 0x5F, 0x5E, 0x5D, 0xC3]);
    c
}

/// Encodes the x64 flat-API trampoline for method index `i` calling `target`.
#[cfg(any(not(target_arch = "x86"), test))]
pub(super) fn encode_flat_thunk_x64(i: usize, target: u64) -> Vec<u8> {
    let xmm = [(0x44u8, 0x20u8), (0x4C, 0x30), (0x54, 0x40), (0x5C, 0x50)];
    // push rcx; push rdx; push r8; push r9; sub rsp,0x68 (aligned for the call)
    let mut c: Vec<u8> = vec![0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x48, 0x83, 0xEC, 0x68];
    // movdqu [rsp+0x20..0x50], xmm0-3
    for (r, off) in xmm {
        c.extend([0xF3, 0x0F, 0x7F, r, 0x24, off]);
    }
    // mov rdx, i; lea r8, [rsp+0x80] (the saved rcx); mov rax, flat_target; call rax
    c.extend([0x48, 0xBA]);
    c.extend((i as u64).to_le_bytes());
    c.extend([0x4C, 0x8D, 0x84, 0x24, 0x80, 0x00, 0x00, 0x00]);
    c.extend([0x48, 0xB8]);
    c.extend(target.to_le_bytes());
    c.extend([0xFF, 0xD0]);
    for (r, off) in xmm {
        c.extend([0xF3, 0x0F, 0x6F, r, 0x24, off]);
    }
    // add rsp,0x68; pop r9; pop r8; pop rdx; pop rcx;
    // test rax,rax; jz +2; jmp rax; ret (returns 0 cleanly on null target)
    c.extend([
        0x48, 0x83, 0xC4, 0x68, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59, 0x48, 0x85, 0xC0, 0x74, 0x02,
        0xFF, 0xE0, 0xC3,
    ]);
    c
}

/// x86: a flat function is cdecl (`self` and the arguments on the stack, the caller pops)
/// and the C++ method thiscall (`this` in ecx, the method pops its arguments). The
/// trampoline asks `flat_target32(self, i, &self)`; for steam_api's own function it
/// jumps there with the real object in `self`; for the stand-in's method it copies the
/// stack arguments (as many as any Steam method has), calls it with `this` in ecx and
/// puts the stack back itself, however much the method popped.
#[cfg(target_arch = "x86")]
pub(super) unsafe fn make_flat_thunks(n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let target = flat_target32 as *const () as usize as u32;
    // SAFETY: emits valid flat-API trampoline stubs into executable memory.
    unsafe { exec_block(n, FLAT_THUNK, |i| encode_flat_thunk_x86(i, target)) }
}

/// One trampoline per flat method: keep the argument registers (rcx, rdx, r8, r9,
/// xmm0-3), ask `flat_target(self, i, &saved self)` where to go, restore, jump there.
/// Stack arguments and the caller's shadow space are untouched.
#[cfg(not(target_arch = "x86"))]
pub(super) unsafe fn make_flat_thunks(n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let target = flat_target as *const () as usize as u64;
    // SAFETY: emits valid flat-API trampoline stubs into executable memory.
    unsafe { exec_block(n, FLAT_THUNK, |i| encode_flat_thunk_x64(i, target)) }
}

/// A flat method PeerParty answers that returns a CSteamID: the stand-in's method with
/// its hidden return pointer, the value handed back in a register; else steam_api's own
/// flat function with the real object. `$old` is the same for the older flat API, whose
/// callers pass a hidden return pointer before `self`.
macro_rules! flat_returns_id {
    ($fn:ident, $old:ident, $flat:literal, $method:literal $(, $a:ident: $t:ty)*) => {
        crate::sys::ffi::ffi_fn! {
            pub(super) unsafe extern "C" fn $old(out: *mut u64, this: usize $(, $a: $t)*) -> *mut u64 {
                // SAFETY: forwards to the register-returning wrapper with the same `this` and args.
                let id = unsafe { $fn(this $(, $a)*) };
                if !out.is_null() {
                    // SAFETY: caller provides a writable hidden sret pointer for CSteamID when non-null.
                    unsafe { out.write_unaligned(id) };
                }
                out
            }
        }

        crate::sys::ffi::ffi_fn! {
            pub(super) unsafe extern "C" fn $fn(this: usize $(, $a: $t)*) -> u64 {
                // SAFETY: `this` is a Steam interface pointer supplied by the caller.
                if let Some(f) = unsafe { member(this, $method) } {
                    let mut id = 0u64;
                    call_vmethod!(f, this, fn(*mut u64 $(, $t)*) -> *mut u64, &mut id $(, $a)*);
                    return id;
                }
                let Some(real) = STATE.flat.real.get().and_then(|r| r.get($flat).copied()) else { return 0 };
                call_flat_id!(real, unwrap(this) $(, $a => $t)*)
            }
        }
    };
}

flat_returns_id!(
    flat_user_steam_id,
    flat_user_steam_id_old,
    "SteamAPI_ISteamUser_GetSteamID",
    "GetSteamID"
);
flat_returns_id!(
    flat_server_steam_id,
    flat_server_steam_id_old,
    "SteamAPI_ISteamGameServer_GetSteamID",
    "GetSteamID"
);
flat_returns_id!(
    flat_unauthenticated,
    flat_unauthenticated_old,
    "SteamAPI_ISteamGameServer_CreateUnauthenticatedUserConnection",
    "CreateUnauthenticatedUserConnection"
);
flat_returns_id!(
    flat_lobby_by_index,
    flat_lobby_by_index_old,
    "SteamAPI_ISteamMatchmaking_GetLobbyByIndex",
    "GetLobbyByIndex",
    i: i32
);
flat_returns_id!(
    flat_lobby_member,
    flat_lobby_member_old,
    "SteamAPI_ISteamMatchmaking_GetLobbyMemberByIndex",
    "GetLobbyMemberByIndex",
    lobby: u64,
    i: i32
);
flat_returns_id!(
    flat_lobby_owner,
    flat_lobby_owner_old,
    "SteamAPI_ISteamMatchmaking_GetLobbyOwner",
    "GetLobbyOwner",
    lobby: u64
);

crate::sys::ffi::ffi_fn! {
    /// SDK 1.47+ flat API: hidden sret pointer precedes `self` on both x64 and x86 (cdecl).
    pub(super) unsafe extern "C" fn flat_server_public_ip_struct(
        out: *mut crate::steam::gs::SteamIpAddress,
        this: usize,
    ) -> *mut crate::steam::gs::SteamIpAddress {
        if is_stand_in(this) {
            let ip = crate::steam::gs::SteamIpAddress::ipv4(crate::steam::gs::public_ip_v4());
            if !out.is_null() {
                // SAFETY: caller provides a writable hidden sret pointer when non-null.
                unsafe { out.write_unaligned(ip) };
            }
            return out;
        }
        if let Some(real) = STATE
            .flat
            .real
            .get()
            .and_then(|r| r.get("SteamAPI_ISteamGameServer_GetPublicIP").copied())
        {
            let f: unsafe extern "C" fn(
                *mut crate::steam::gs::SteamIpAddress,
                usize,
            ) -> *mut crate::steam::gs::SteamIpAddress =
                // SAFETY: `real` is the resolved `SteamAPI_ISteamGameServer_GetPublicIP` export.
                unsafe { std::mem::transmute(real) };
            // SAFETY: forwards to the real export with the unwrapped `this` pointer.
            return unsafe { f(out, unwrap(this)) };
        }
        if !out.is_null() {
            // SAFETY: caller provides a writable hidden sret pointer when non-null.
            unsafe { out.write_unaligned(crate::steam::gs::SteamIpAddress::ipv4(0)) };
        }
        out
    }
}

crate::sys::ffi::ffi_fn! {
    /// Pre-1.47 flat API: returns host-order IPv4 u32 in a register.
    pub(super) unsafe extern "C" fn flat_server_public_ip_u32(this: usize) -> u32 {
        if is_stand_in(this) {
            return crate::steam::gs::public_ip_v4();
        }
        if let Some(real) = STATE
            .flat
            .real
            .get()
            .and_then(|r| r.get("SteamAPI_ISteamGameServer_GetPublicIP").copied())
        {
            // SAFETY: `real` is the resolved `SteamAPI_ISteamGameServer_GetPublicIP` export.
            let f: unsafe extern "C" fn(usize) -> u32 = unsafe { std::mem::transmute(real) };
            // SAFETY: forwards to the real export with the unwrapped `this` pointer.
            return unsafe { f(unwrap(this)) };
        }
        0
    }
}
