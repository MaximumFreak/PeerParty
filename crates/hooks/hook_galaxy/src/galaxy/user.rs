use super::*;

// ---- IListenerRegistrar ----

pub(super) fn registrar() -> Vec<(&'static str, usize)> {
    vec![
        ("Register", register as *const () as usize),
        ("Unregister", unregister as *const () as usize),
        // Older SDKs: the type as uint32_t, the same call.
        ("Register~2@1", register as *const () as usize),
        ("Unregister~2@1", unregister as *const () as usize),
    ]
}

vmethod! {
    fn register(this: usize, kind: u32, listener: usize) {
        if listener != 0 {
            listener_live(listener);
            let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
            let v = st.listeners.entry(kind).or_default();
            if !v.contains(&listener) {
                v.push(listener);
            }
        }
        // A layout names one of these: the older SDKs' slot is the same call.
        real!(this, "Register", fn(u32, usize) -> (), (), kind, listener);
        real!(this, "Register~2@1", fn(u32, usize) -> (), (), kind, listener);
    }
}

vmethod! {
    fn unregister(this: usize, kind: u32, listener: usize) {
        // Global or specific (a call's listener being cancelled): either way no
        // queued call reaches it now, unless it is still registered for another type.
        {
            let mut st = crate::galaxy::lock_sdk(&S, "galaxy.s");
            if let Some(v) = st.listeners.get_mut(&kind) {
                v.retain(|l| *l != listener);
            }
            if listener != 0 && !st.listeners.values().any(|v| v.contains(&listener)) {
                crate::sys::lock(&GONE).insert(listener);
            }
        }
        // A layout names one of these: the older SDKs' slot is the same call.
        real!(this, "Unregister", fn(u32, usize) -> (), (), kind, listener);
        real!(this, "Unregister~2@1", fn(u32, usize) -> (), (), kind, listener);
    }
}

// ---- IUser ----

pub(super) fn user() -> Vec<(&'static str, usize)> {
    vec![
        ("SignedIn", signed_in as *const () as usize),
        ("GetGalaxyID", get_galaxy_id as *const () as usize),
        ("IsLoggedOn", signed_in as *const () as usize),
        ("SignInCredentials", sign_in_2 as *const () as usize),
        ("SignInToken", sign_in_1 as *const () as usize),
        ("SignInLauncher", sign_in_0 as *const () as usize),
        ("SignInSteam", sign_in_steam as *const () as usize),
        ("SignInGalaxy", sign_in_galaxy as *const () as usize),
        ("SignInPS4", sign_in_1 as *const () as usize),
        ("SignInXB1", sign_in_1 as *const () as usize),
        ("SignInXbox", sign_in_xbox as *const () as usize),
        ("SignInXBLive", sign_in_4 as *const () as usize),
        ("SignInAnonymous", sign_in_0 as *const () as usize),
        ("SignInAnonymousTelemetry", sign_in_0 as *const () as usize),
        ("SignInServerKey", sign_in_1 as *const () as usize),
        ("SignInAuthorizationCode", sign_in_2 as *const () as usize),
        ("RequestUserData", request_user_data as *const () as usize),
        (
            "IsUserDataAvailable",
            is_user_data_available as *const () as usize,
        ),
        ("GetUserData", get_user_data as *const () as usize),
        ("GetUserDataCopy", get_user_data_copy as *const () as usize),
        ("SetUserData", set_user_data as *const () as usize),
        (
            "GetUserDataCount",
            get_user_data_count as *const () as usize,
        ),
        (
            "GetUserDataByIndex",
            get_user_data_by_index as *const () as usize,
        ),
        ("DeleteUserData", delete_user_data as *const () as usize),
        // Older SDKs: no listener, and before 1.73 no user (this player's own data).
        (
            "RequestUserData~0",
            request_user_data_0 as *const () as usize,
        ),
        (
            "RequestUserData~1",
            request_user_data_1 as *const () as usize,
        ),
        ("SetUserData~2", set_user_data_2 as *const () as usize),
        ("DeleteUserData~1", delete_user_data_1 as *const () as usize),
        ("GetUserData~1", get_user_data_1 as *const () as usize),
        (
            "GetUserDataCopy~3",
            get_user_data_copy_3 as *const () as usize,
        ),
        (
            "GetUserDataCount~0",
            get_user_data_count_0 as *const () as usize,
        ),
        (
            "GetUserDataByIndex~5",
            get_user_data_by_index_5 as *const () as usize,
        ),
    ]
}

// IUser's older shapes: the same calls without a listener (results go to the global
// listeners, as those SDKs had only those) or without a user (this player).
vmethod! {
    fn request_user_data_0(this: usize) {
        // SAFETY: forwards `this` from the caller's ABI call for the local player and global listener 0.
        unsafe { request_user_data(this, by_value(&my_id()), 0) }
    }
}
vmethod! {
    fn request_user_data_1(this: usize, user: Gid) {
        // SAFETY: forwards `this` and `user` from the caller's ABI call with global listener 0.
        unsafe { request_user_data(this, user, 0) }
    }
}
vmethod! {
    fn set_user_data_2(this: usize, key: *const c_char, value: *const c_char) {
        // SAFETY: `key` and `value` are passed directly from the caller's ABI call; listener 0 means global.
        unsafe { set_user_data(this, key, value, 0) }
    }
}
vmethod! {
    fn delete_user_data_1(this: usize, key: *const c_char) {
        // SAFETY: `key` is passed directly from the caller's ABI call; listener 0 means global.
        unsafe { delete_user_data(this, key, 0) }
    }
}
vmethod! {
    fn get_user_data_1(this: usize, key: *const c_char) -> *const c_char {
        // SAFETY: `key` is passed directly from the caller's ABI call; user 0 means the local player.
        unsafe { get_user_data(this, key, by_value(&0)) }
    }
}
vmethod! {
    fn get_user_data_copy_3(this: usize, key: *const c_char, buf: *mut c_char, len: u32) {
        // SAFETY: `key`, `buf`, and `len` are passed directly from the caller's ABI call; user 0 means the local player.
        unsafe { get_user_data_copy(this, key, buf, len, by_value(&0)) }
    }
}
vmethod! {
    fn get_user_data_count_0(this: usize) -> u32 {
        // SAFETY: forwards `this` from the caller's ABI call; user 0 means the local player.
        unsafe { get_user_data_count(this, by_value(&0)) }
    }
}
vmethod! {
    fn get_user_data_by_index_5(this: usize, index: u32, key: *mut c_char, klen: u32, value: *mut c_char, vlen: u32) -> bool {
        // SAFETY: all output buffer pointers and lengths are forwarded from the caller's ABI call; user 0 means the local player.
        unsafe { get_user_data_by_index(this, index, key, klen, value, vlen, by_value(&0)) != 0 }
    }
}

pub(super) fn signed_in_now(listener: usize) {
    ours();
    let first = !SIGNED_IN.swap(true, Ordering::Relaxed);
    let me = my_id();
    if first {
        log!("galaxy signed in on the LAN as {me} ({})", my_name());
    }
    let auth = targets(AUTH, listener);
    let states = targets(OPERATIONAL_STATE_CHANGE, 0);
    later(move || {
        for l in auth {
            virt!(l, 1, fn());
        }
        for l in states {
            virt!(
                l,
                1,
                fn(u32),
                OPERATIONAL_STATE_SIGNED_IN | OPERATIONAL_STATE_LOGGED_ON
            );
        }
    });
}

vmethod! {
    fn signed_in(_this: usize) -> bool {
        ours();
        SIGNED_IN.load(Ordering::Relaxed)
    }
}

vmethod! {
    fn get_galaxy_id(_this: usize, ret: *mut u64) -> *mut u64 {
        ours();
        if !ret.is_null() {
            // SAFETY: caller provides a writable `GalaxyID` out-pointer when non-null.
            unsafe { *ret = my_id() };
        }
        ret
    }
}

macro_rules! sign_in_shims {
    ($( $with_listener:ident / $bare:ident ($($pad:ident),*) ; )*) => {
        $(
            vmethod! { fn $with_listener(_this: usize, $($pad: usize,)* listener: usize) { signed_in_now(listener) } }
            vmethod! { fn $bare(_this: usize $(, $pad: usize)*) { signed_in_now(0) } }
        )*
    };
}

// SignIn overloads with a trailing listener and older bare overloads (global listeners).
sign_in_shims! {
    sign_in_0 / sign_in_bare_0();
    sign_in_1 / sign_in_bare_1(_a);
    sign_in_2 / sign_in_bare_2(_a, _b);
    sign_in_3 / sign_in_bare_3(_a, _b, _c);
    sign_in_4 / sign_in_bare_4(_a, _b, _c, _d);
}

// User data: Galaxy keeps it on GOG's servers and throws "not logged on" when
// asked without them. Ours lives for the run; anyone else's is empty.

/// A user data's owner: GalaxyID() (0) is this player.
pub(super) fn user_data_of(user: Gid) -> Vec<(String, String)> {
    let id = gid(user);
    if id != 0 && id != my_id() {
        return Vec::new();
    }
    crate::galaxy::lock_sdk(&S, "galaxy.s")
        .user_data
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub(super) fn user_data_value_of(id: u64, key: &str) -> Option<String> {
    if id != 0 && id != my_id() {
        return None;
    }
    crate::galaxy::lock_sdk(&S, "galaxy.s")
        .user_data
        .get(key)
        .cloned()
}

pub(super) fn user_data_count_of(id: u64) -> usize {
    if id != 0 && id != my_id() {
        return 0;
    }
    crate::galaxy::lock_sdk(&S, "galaxy.s").user_data.len()
}

/// User data changed or arrived: the call's listener and the global specific ones, and
/// for this player's own also the global user data listeners.
pub(super) fn user_data_updated(id: u64, listener: usize) {
    let id = if id == 0 { my_id() } else { id };
    let specific = targets(SPECIFIC_USER_DATA, listener);
    let own = if id == my_id() {
        targets(USER_DATA, 0)
    } else {
        Vec::new()
    };
    later(move || {
        for l in specific {
            virt!(l, 1, fn(Gid), by_value(&id));
        }
        for l in own {
            virt!(l, 1, fn());
        }
    });
}

vmethod! {
    fn request_user_data(_this: usize, user: Gid, listener: usize) {
        ours();
        user_data_updated(gid(user), listener);
    }
}

vmethod! { fn is_user_data_available(_this: usize, _user: Gid) -> bool { ours(); true } }

vmethod! {
    fn get_user_data(_this: usize, key: *const c_char, user: Gid) -> *const c_char {
        ours();
        let k = s(key);
        c_str(&user_data_value_of(gid(user), &k).unwrap_or_default())
    }
}

vmethod! {
    fn get_user_data_copy(_this: usize, key: *const c_char, buf: *mut c_char, len: u32, user: Gid) {
        ours();
        let k = s(key);
        copy_out(&user_data_value_of(gid(user), &k).unwrap_or_default(), buf, len);
    }
}

vmethod! {
    fn set_user_data(_this: usize, key: *const c_char, value: *const c_char, listener: usize) {
        ours();
        crate::galaxy::lock_sdk(&S, "galaxy.s").user_data.insert(s(key), s(value));
        user_data_updated(0, listener);
    }
}

vmethod! { fn get_user_data_count(_this: usize, user: Gid) -> u32 { ours(); user_data_count_of(gid(user)) as u32 } }

vmethod! {
    fn get_user_data_by_index(_this: usize, index: u32, key: *mut c_char, klen: u32, value: *mut c_char, vlen: u32, user: Gid) -> bool {
        ours();
        let Some((k, v)) = user_data_of(user).into_iter().nth(index as usize) else { return false };
        copy_out(&k, key, klen);
        copy_out(&v, value, vlen);
        true
    }
}

vmethod! {
    fn delete_user_data(_this: usize, key: *const c_char, listener: usize) {
        ours();
        crate::galaxy::lock_sdk(&S, "galaxy.s").user_data.remove(&s(key));
        user_data_updated(0, listener);
    }
}

/// PeerParty's answer for an older SDK's shape of a method (`name~args` or
/// `name~args@listener` in vt.rs). Every argument of these is pointer-sized or
/// smaller, so on x86 each takes one stack slot.
pub(super) fn old_shape(iface: Iface, name: &str) -> Option<usize> {
    let (base, shape) = name.split_once('~')?;
    let (args, listener) = match shape.split_once('@') {
        Some((a, l)) => (a.parse::<usize>().ok()?, Some(l.parse::<usize>().ok()?)),
        None => (shape.parse::<usize>().ok()?, None),
    };
    let f: usize = match (iface, base) {
        // Every sign-in signs in on the LAN; the listener, when there is one, is last.
        (Iface::User, b) if b.starts_with("SignIn") => match (args, listener) {
            (1, Some(0)) => sign_in_0 as *const () as usize,
            (2, Some(1)) => sign_in_1 as *const () as usize,
            (3, Some(2)) => sign_in_2 as *const () as usize,
            (4, Some(3)) => sign_in_3 as *const () as usize,
            (5, Some(4)) => sign_in_4 as *const () as usize,
            (0, None) => sign_in_bare_0 as *const () as usize,
            (1, None) => sign_in_bare_1 as *const () as usize,
            (2, None) => sign_in_bare_2 as *const () as usize,
            (3, None) => sign_in_bare_3 as *const () as usize,
            (4, None) => sign_in_bare_4 as *const () as usize,
            _ => return None,
        },
        (Iface::Matchmaking, _) if listener.is_none() => {
            return super::matchmaking::matchmaking_old_shape(base, args);
        }
        (Iface::Friends, _) if listener.is_none() => {
            return super::friends::friends_old_shape(base, args);
        }
        _ => return None,
    };
    Some(f)
}

vmethod! { fn sign_in_steam(_this: usize, _ticket: usize, _size: u32, _name: usize, listener: usize) { signed_in_now(listener) } }
vmethod! { fn sign_in_galaxy(_this: usize, _online: bool, _timeout: u32, listener: usize) { signed_in_now(listener) } }
vmethod! { fn sign_in_xbox(_this: usize, _id: u64, listener: usize) { signed_in_now(listener) } }
