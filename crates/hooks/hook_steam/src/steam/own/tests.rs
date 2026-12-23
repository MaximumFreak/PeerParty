use super::flat::{get_app_owner_old, sanitize_launch_command_line};
use super::*;
use peerparty_core::sync::Mutex;

/// The tests share the one mapping.
static ONE: Mutex<()> = Mutex::new(());

#[test]
fn swaps_only_whole_steamids_and_maps_both_ways() {
    let _one = crate::sys::lock(&ONE);
    let own = 0x0110_0001_8000_0042u64;
    let steam = 0x0110_0001_0000_1234u64;
    STATE.own.store(0, Ordering::SeqCst);
    assert_eq!(to_steam(own), own);
    let mut cb = [0u8; 24];
    cb[..8].copy_from_slice(&480u64.to_le_bytes());
    cb[12..20].copy_from_slice(&steam.to_le_bytes());
    assert_eq!(rewrite(&mut cb.clone()), 0);
    STATE.steam.store(steam, Ordering::SeqCst);
    STATE.own.store(own, Ordering::SeqCst);
    assert_eq!(to_steam(own), steam);
    assert_eq!(to_game(steam), own);
    assert_eq!(to_steam(12345), 12345);
    assert_eq!(account_to_steam(own as u32), 0x1234);
    assert_eq!(account_to_steam(0x1234), 0x1234);
    // UserStatsReceived_t-like: the SteamID at an unaligned offset is found; a bare
    // account id (0x1234) elsewhere is left alone.
    cb[4..8].copy_from_slice(&0x1234u32.to_le_bytes());
    assert_eq!(rewrite(&mut cb), 1);
    assert_eq!(u64::from_le_bytes(cb[12..20].try_into().unwrap()), own);
    assert_eq!(u32::from_le_bytes(cb[4..8].try_into().unwrap()), 0x1234);
    STATE.own.store(0, Ordering::SeqCst);
}

vmethod! {
    fn test_run_result(this: usize, param: *mut u8, _failed: bool, _call: u64) {
        // SAFETY: Test passes a valid `[usize; 2]` object and a non-empty `param` buffer.
        unsafe { *(this as *mut usize).add(1) = 100 + *param as usize };
    }
}
vmethod! {
    fn test_run(this: usize, param: *mut u8) {
        // SAFETY: Test passes a valid `[usize; 2]` object and a 16-byte `param` buffer.
        unsafe { *(this as *mut usize).add(1) = *(param.add(8)) as usize };
    }
}
vmethod! {
    fn test_size(_this: usize) -> i32 { 16 }
}
vmethod! {
    fn test_extra(_this: usize) -> i32 { 42 }
}

#[test]
fn copy_vtable_preserves_subclass_slots_beyond_16() {
    // RTTI slot (0), 3 CCallbackBase slots, 21 subclass virtual slots (24 total),
    // then a non-executable sentinel (0) marking the end of the vtable.
    let mut raw = vec![
        0usize,
        test_run_result as *const () as usize,
        test_run as *const () as usize,
        test_size as *const () as usize,
    ];
    raw.extend(std::iter::repeat_n(test_extra as *const () as usize, 21));
    raw.push(0usize);
    let vt = raw.as_ptr() as usize + W;
    let copy = copy_vtable(vt).unwrap();
    // SAFETY: `copy_vtable` preserves all 24 slots, so slot 23 is readable.
    let slot23 = unsafe { *((copy + 23 * W) as *const usize) };
    assert_eq!(slot23, test_extra as *const () as usize);
    assert_eq!(crate::steam::obj::call_vmethod!(slot23, 0, fn() -> i32), 42);
}

#[test]
fn a_wrapped_callback_object_sees_the_games_steamid() {
    let _one = crate::sys::lock(&ONE);
    let own = 0x0110_0001_8000_0077u64;
    let steam = 0x0110_0001_0000_4321u64;
    // A CCallbackBase: vtable [run result, run, size], then a field the test reads.
    let vt: &'static [usize] = Box::leak(Box::new([
        0usize,
        test_run_result as *const () as usize,
        test_run as *const () as usize,
        test_size as *const () as usize,
    ]));
    let mut obj = Box::new([vt.as_ptr() as usize + W, 0usize]);
    let p = obj.as_mut_ptr() as usize;
    let copy = copy_vtable(vt.as_ptr() as usize + W).unwrap();
    // SAFETY: `p` points to the live `[usize; 2]` test object.
    unsafe { *(p as *mut usize) = copy };
    STATE.steam.store(steam, Ordering::SeqCst);
    STATE.own.store(own, Ordering::SeqCst);
    let mut param = [0u8; 16];
    param[..8].copy_from_slice(&steam.to_le_bytes());
    param[8] = 7;
    // SAFETY: `p` has the copied vtable and `param` holds 16 writable bytes.
    unsafe { run(p, param.as_mut_ptr()) };
    assert_eq!(u64::from_le_bytes(param[..8].try_into().unwrap()), own);
    assert_eq!(obj[1], 7);
    // SAFETY: `p` has the copied vtable and `param` holds 16 writable bytes.
    unsafe { run_result(p, param.as_mut_ptr(), false, 1) };
    assert_eq!(obj[1], 100 + (own as u8) as usize);

    // Registering `copy` in `OURS` lets `original_vtable` unwrap it so `steam-lan`
    // callback delivery bypasses `steamown` and preserves another player's real SteamID.
    crate::sys::lock(&STATE.ours).insert(copy);
    let orig_vt = vt.as_ptr() as usize + W;
    // SAFETY: `p` points to the live test object with a readable vtable pointer.
    assert_eq!(unsafe { original_vtable(p) }, orig_vt);
    let mut lan_param = [0u8; 16];
    lan_param[..8].copy_from_slice(&steam.to_le_bytes());
    lan_param[8] = 9;
    // SAFETY: `original_vtable(p)` is the live `vt` slice with slot 1 readable.
    let slot = unsafe { *((original_vtable(p) + W) as *const usize) };
    crate::steam::obj::call_vmethod!(slot, p, fn(*mut u8), lan_param.as_mut_ptr());
    assert_eq!(
        u64::from_le_bytes(lan_param[..8].try_into().unwrap()),
        steam,
        "steam-lan callback delivered via original_vtable must not rewrite peer's SteamID"
    );
    assert_eq!(obj[1], 9);
    crate::sys::lock(&STATE.ours).remove(&copy);
    assert_eq!(
        // SAFETY: `p` points to the live test object with a readable vtable pointer.
        unsafe { original_vtable(p) },
        copy,
        "unwrapped vtable returned unchanged"
    );
    STATE.own.store(0, Ordering::SeqCst);
}

#[test]
fn launch_command_line_is_always_nul_terminated() {
    // Underlying client returns 0 without touching an uninitialized buffer.
    let mut buf = [0xA5u8; 32];
    // SAFETY: `buf` is writable for `buf.len()` bytes.
    let rc =
        unsafe { sanitize_launch_command_line(buf.as_mut_ptr().cast(), buf.len() as i32, || 0) };
    assert_eq!(rc, 0);
    assert_eq!(buf[0], 0, "empty return must NUL-terminate the buffer");

    // Underlying client writes scratch bytes and returns -1.
    let mut buf = [0xA5u8; 16];
    // SAFETY: `buf` is writable for `buf.len()` bytes.
    let rc = unsafe {
        sanitize_launch_command_line(buf.as_mut_ptr().cast(), buf.len() as i32, || {
            buf[0] = b'X';
            -1
        })
    };
    assert_eq!(rc, -1);
    assert_eq!(buf[0], 0);

    // Real launch arguments are preserved verbatim.
    let mut buf = [0xA5u8; 32];
    // SAFETY: `buf` is writable for `buf.len()` bytes.
    let rc = unsafe {
        sanitize_launch_command_line(buf.as_mut_ptr().cast(), buf.len() as i32, || {
            let msg = b"+connect_lobby 42\0";
            buf[..msg.len()].copy_from_slice(msg);
            msg.len() as i32
        })
    };
    assert_eq!(rc, 18);
    assert_eq!(&buf[..18], b"+connect_lobby 42\0");

    // Non-NUL-terminated write filling the whole buffer gets capped with NUL.
    let mut buf = [0xA5u8; 4];
    // SAFETY: `buf` is writable for `buf.len()` bytes.
    let rc = unsafe {
        sanitize_launch_command_line(buf.as_mut_ptr().cast(), buf.len() as i32, || {
            buf.copy_from_slice(b"ABCD");
            4
        })
    };
    assert_eq!(rc, 4);
    assert_eq!(&buf, b"ABC\0");

    // Null pointer or non-positive capacity does not touch memory.
    assert_eq!(
        // SAFETY: Null pointer is handled without dereferencing.
        unsafe { sanitize_launch_command_line(std::ptr::null_mut(), 16, || 0) },
        0
    );
    assert_eq!(
        // SAFETY: Zero capacity is handled without dereferencing.
        unsafe { sanitize_launch_command_line(buf.as_mut_ptr().cast(), 0, || 0) },
        0
    );

    // Both ISteamApps008 and 009 carry GetLaunchCommandLine in the vtable layout.
    assert_eq!(
        crate::steam::obj::slot("STEAMAPPS_INTERFACE_VERSION008", "GetLaunchCommandLine"),
        Some(26)
    );
    assert!(
        crate::steam::obj::slot("STEAMAPPS_INTERFACE_VERSION009", "GetLaunchCommandLine").is_some()
    );
}

#[test]
fn get_app_owner_old_writes_out_and_handles_null() {
    let mut out = 99u64;
    let p: *mut u64 = &mut out;
    // SAFETY: `p` is a valid writable `u64` slot.
    assert_eq!(unsafe { get_app_owner_old(p, 0) }, p);
    assert_eq!(out, 0);
    // SAFETY: Null `out` pointer is handled without dereferencing.
    assert!(unsafe { get_app_owner_old(std::ptr::null_mut(), 0) }.is_null());

    let mut buf = [0xAAu8; 16];
    // SAFETY: Offset 1 is within `buf` (16 bytes), leaving room for an 8-byte unaligned write.
    let unaligned = unsafe { buf.as_mut_ptr().add(1) }.cast::<u64>();
    // SAFETY: `unaligned` has 15 bytes available in `buf` for an unaligned `u64` write.
    assert_eq!(unsafe { get_app_owner_old(unaligned, 0) }, unaligned);
    assert_eq!(buf[0], 0xAA);
    assert_eq!(&buf[1..9], &0u64.to_le_bytes());
    assert_eq!(buf[9], 0xAA);
}
