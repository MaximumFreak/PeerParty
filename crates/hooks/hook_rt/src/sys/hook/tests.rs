use super::*;
#[cfg(windows)]
use std::ffi::CString;
#[cfg(windows)]
use std::hint::black_box;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

// State of `freeze_does_not_touch_the_heap_while_paused`. All atomics: the freezer
// must not allocate between the holder's HeapLock and HeapUnlock.
#[cfg(windows)]
static SEAM_THREAD: AtomicU32 = AtomicU32::new(0);
#[cfg(windows)]
static LOCK_NOW: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static LOCKED: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static RELEASE: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static DONE: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static TIMED_OUT: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static HOLDER_HANDLE: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static WATCHDOG_HANDLE: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static WATCHDOG_UP: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static SETUP_FAILED: AtomicBool = AtomicBool::new(false);

/// Called by `freeze` on thread `me` right before the first pause: the thread the
/// test named gets a watchdog (made now, so it is not in the snapshot and stays
/// running) and the holder takes the heap lock; the holder is then paused with it.
#[cfg(windows)]
pub(super) fn before_pause(me: u32) {
    use windows_sys::Win32::System::Threading::CreateThread;
    if SEAM_THREAD.load(Ordering::Acquire) != me {
        return;
    }
    // SAFETY: Spawns a test watchdog thread with no shared mutable pointers.
    let h = unsafe {
        CreateThread(
            std::ptr::null(),
            0,
            Some(watchdog),
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
        )
    };
    WATCHDOG_HANDLE.store(h as usize, Ordering::Release);
    // Nothing is paused yet, so the watchdog can't end these waits: they are bounded
    // (a few seconds each, up to ~78 s at the default 15.6 ms timer resolution) and a failed set-up is reported by the test, never a hang.
    let wait = |flag: &AtomicBool| {
        for _ in 0..5000 {
            if flag.load(Ordering::Acquire) {
                return;
            }
            // SAFETY: `Sleep(1)` has no preconditions.
            unsafe { windows_sys::Win32::System::Threading::Sleep(1) };
        }
        SETUP_FAILED.store(true, Ordering::Release);
    };
    if h.is_null() {
        SETUP_FAILED.store(true, Ordering::Release);
        return;
    }
    // A thread's start-up allocates: wait for it before the heap is locked.
    wait(&WATCHDOG_UP);
    if SETUP_FAILED.load(Ordering::Acquire) {
        return;
    }
    LOCK_NOW.store(true, Ordering::Release);
    wait(&LOCKED);
}

/// Heap-free bound: if `freeze` is still blocked after 500 sleeps of 20 ms (~10 s, up to ~16 s at the default timer resolution), lets the paused holder
/// go so the test fails instead of hanging.
#[cfg(windows)]
unsafe extern "system" fn watchdog(_: *mut std::ffi::c_void) -> u32 {
    use windows_sys::Win32::System::Threading::{ResumeThread, Sleep};
    WATCHDOG_UP.store(true, Ordering::Release);
    for _ in 0..500 {
        if DONE.load(Ordering::Acquire) {
            return 0;
        }
        // SAFETY: `Sleep(20)` has no preconditions.
        unsafe { Sleep(20) };
    }
    TIMED_OUT.store(true, Ordering::Release);
    RELEASE.store(true, Ordering::Release);
    // SAFETY: `HOLDER_HANDLE` stores the live thread handle created by the test before `freeze`.
    unsafe { ResumeThread(HOLDER_HANDLE.load(Ordering::Acquire) as _) };
    0
}

#[test]
fn calls_skip_takes_name_prefixes() {
    assert!(calls_skipped(
        "SteamAPI_RunCallbacks",
        "SteamInternal_, SteamAPI_Run"
    ));
    assert!(!calls_skipped(
        "SteamAPI_Init",
        "SteamInternal_,SteamAPI_Run"
    ));
    assert!(calls_skipped("anything", "*"));
    assert!(!calls_skipped("SteamAPI_Init", ""));
    assert!(!calls_skipped("SteamAPI_Init", " , "));
}

#[cfg(windows)]
#[test]
fn decodes_version_callback_and_init_blob() {
    let ver = CString::new("SteamNetworkingSockets012").unwrap();
    let got = detail(
        "SteamInternal_FindOrCreateUserInterface",
        [9, ver.as_ptr() as usize, 0, 0, 0, 0, 0],
    );
    assert_eq!(got, "user=9 ver=SteamNetworkingSockets012");
    let got = detail("SteamAPI_RegisterCallback", [0x1000, 333, 0, 0, 0, 0, 0]);
    assert_eq!(got, "id=333 obj=0x1000");
    let mut blob = b"SteamUser023\0SteamFriends017\0\0".to_vec();
    let got = detail(
        "SteamInternal_SteamAPI_Init",
        [blob.as_mut_ptr() as usize, 0, 0, 0, 0, 0, 0],
    );
    assert_eq!(got, "interfaces=SteamUser023 SteamFriends017");
}

#[cfg(windows)]
#[inline(never)]
unsafe extern "C" fn sum7(
    a: usize,
    b: usize,
    c: usize,
    d: usize,
    e: usize,
    f: usize,
    g: usize,
) -> usize {
    a + b + c + d + e + f + g
}

/// `sum7` again, a function of its own for the swap path.
#[cfg(windows)]
#[inline(never)]
unsafe extern "C" fn sum8(
    a: usize,
    b: usize,
    c: usize,
    d: usize,
    e: usize,
    f: usize,
    g: usize,
) -> usize {
    black_box(a + b + c + d + e + f) + g
}

#[cfg(windows)]
#[inline(never)]
unsafe extern "C" fn mix(n: u64, f: f64) -> f64 {
    f + n as f64
}

#[cfg(windows)]
#[inline(never)]
unsafe extern "C" fn find_iface(user: usize, ver: *const i8) -> usize {
    let _ = ver;
    user
}

#[cfg(all(windows, target_arch = "x86_64"))]
static FLAG: i32 = -1;

/// A crash seen in a game: a prologue starting with `cmp dword [rip+d], imm8`. The
/// trampoline has to keep both the displacement and the trailing immediate.
/// x86 has no RIP-relative addressing.
#[cfg(all(windows, target_arch = "x86_64"))]
#[test]
fn relocates_rip_operand_with_trailing_immediate() {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
    };
    // SAFETY: Allocates one RWX test page containing the 14-byte x64 test sequence and its
    // trailing `i32` operand, then installs and invokes the detour stub on it.
    unsafe {
        let code = VirtualAlloc(
            std::ptr::null(),
            0x1000,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        ) as *mut u8;
        assert!(!code.is_null());
        // cmp dword [rip+d], -1 ; sete al ; movzx eax, al ; ret
        // d points at a copy of FLAG placed right after the code.
        let mut f = vec![
            0x83, 0x3D, 0, 0, 0, 0, 0xFF, 0x0F, 0x94, 0xC0, 0x0F, 0xB6, 0xC0, 0xC3,
        ];
        let data_off = 0x40usize;
        let disp = (data_off - 7) as i32;
        f[2..6].copy_from_slice(&disp.to_le_bytes());
        std::ptr::copy_nonoverlapping(f.as_ptr(), code, f.len());
        code.add(data_off).cast::<i32>().write(FLAG);
        let func: unsafe extern "C" fn() -> u32 = std::mem::transmute(code);
        assert_eq!(black_box(func)(), 1);

        let summary = install(
            &[Export {
                name: "CmpRipImm8".into(),
                addr: code as *const (),
            }],
            &HashSet::new(),
            None,
        );
        assert_eq!(summary.hooked, 1, "{:?}", summary.samples);
        assert_eq!(black_box(func)(), 1);
        code.add(data_off).cast::<i32>().write(0);
        assert_eq!(black_box(func)(), 0);
    }
}

#[cfg(windows)]
#[test]
fn stub_preserves_registers_and_logs_the_version() {
    let dir = std::env::temp_dir().join(format!("peerparty-hook-test-{}", std::process::id()));
    let log_path = log::open_in(dir, "stub").expect("log");

    install(
        &[Export {
            name: "SumSeven".into(),
            addr: sum7 as *const (),
        }],
        &HashSet::new(),
        None,
    );
    install(
        &[Export {
            name: "Mix".into(),
            addr: mix as *const (),
        }],
        &HashSet::new(),
        None,
    );
    install(
        &[Export {
            name: "SteamInternal_FindOrCreateUserInterface".into(),
            addr: find_iface as *const (),
        }],
        &HashSet::new(),
        None,
    );

    // SAFETY: Invokes local test functions and the installed swap stub with matching ABIs.
    unsafe {
        let sum7 = black_box(
            sum7 as unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize) -> usize,
        );
        assert_eq!(sum7(1, 2, 3, 4, 5, 6, 7), 28);
        assert_eq!(LAST_ARGS.get(), [1, 2, 3, 4, 5, 6, 7]);

        let mix = black_box(mix as unsafe extern "C" fn(u64, f64) -> f64);
        let got = mix(4, 1.5);
        assert!((got - 5.5).abs() < 1e-9, "{got}");

        let ver = CString::new("SteamMatchMaking009").unwrap();
        let find = black_box(find_iface as unsafe extern "C" fn(usize, *const i8) -> usize);
        assert_eq!(find(7, ver.as_ptr()), 7);

        // Through the swap: the function's code stays as it was, and its stub (what the
        // game is handed by name) logs, then runs it.
        let before: Vec<u8> = std::slice::from_raw_parts(sum8 as *const u8, 16).to_vec();
        let summary = install(
            &[Export {
                name: "SumEight".into(),
                addr: sum8 as *const (),
            }],
            &HashSet::new(),
            Some(0x5eed),
        );
        assert_eq!(summary.hooked, 1);
        assert_eq!(
            std::slice::from_raw_parts(sum8 as *const u8, 16),
            &before[..]
        );
        assert_eq!(stub_for(0x5eed, "Other"), None);
        let stub: unsafe extern "C" fn(usize, usize, usize, usize, usize, usize, usize) -> usize =
            std::mem::transmute(stub_for(0x5eed, "SumEight").expect("stub"));
        assert_eq!(stub(1, 2, 3, 4, 5, 6, 8), 29);
    }

    let text = std::fs::read_to_string(&log_path).unwrap();
    assert!(text.contains("call SumEight n=1"), "{text}");
    assert!(text.contains("call SumSeven n=1"), "{text}");
    assert!(
        text.contains("SteamInternal_FindOrCreateUserInterface"),
        "{text}"
    );
    assert!(text.contains("SteamMatchMaking009"), "{text}");
    assert!(text.contains("user=7"), "{text}");
}

#[cfg(windows)]
unsafe extern "C" fn ret_22() -> u32 {
    22
}

/// `RawDetour::enable`/`disable` run inside `frozen` while every other thread is
/// paused and may hold the process heap lock; toggling must never touch the heap,
/// and must restore distinct protections across a straddled page boundary.
#[cfg(windows)]
#[test]
fn enable_does_not_allocate_while_process_heap_is_locked() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::System::Memory::{
        GetProcessHeap, HeapLock, HeapUnlock, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
        MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualProtect, VirtualQuery,
    };

    // SAFETY: Allocates two private test pages (`RX` + `RWX`), writes a 6-byte stub across the
    // boundary, toggles a `RawDetour` while holding `HeapLock`, checks page protections, and frees.
    unsafe {
        let pages = VirtualAlloc(
            std::ptr::null(),
            0x2000,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        ) as *mut u8;
        assert!(!pages.is_null());

        // `mov eax, 11 ; ret` (6 bytes, valid on x86 and x86_64) straddling the 4 KiB
        // boundary between page 0 (RX) and page 1 (RWX).
        let entry = pages.add(0x1000 - 2);
        let body: [u8; 6] = [0xB8, 11, 0, 0, 0, 0xC3];
        std::ptr::copy_nonoverlapping(body.as_ptr(), entry, body.len());

        let mut old = 0u32;
        assert_ne!(
            VirtualProtect(pages.cast(), 0x1000, PAGE_EXECUTE_READ, &mut old),
            0
        );

        let func: unsafe extern "C" fn() -> u32 = std::mem::transmute(entry);
        assert_eq!(black_box(func)(), 11);

        let prot = |p: *const u8| -> u32 {
            let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            assert_ne!(
                VirtualQuery(p.cast(), &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()),
                0
            );
            mbi.Protect
        };

        // Hold HOOK_LOCK so no parallel test can hold retour's POOL lock while blocked on the heap.
        with_lock(|| {
            let detour = RawDetour::new(entry.cast(), ret_22 as *const ()).unwrap();
            let locked = Arc::new(AtomicBool::new(false));
            let release = Arc::new(AtomicBool::new(false));
            let (l, r) = (locked.clone(), release.clone());
            let holder = std::thread::spawn(move || {
                let heap = GetProcessHeap();
                assert_ne!(HeapLock(heap), 0);
                l.store(true, Ordering::Release);
                while !r.load(Ordering::Acquire) {
                    std::hint::spin_loop();
                }
                assert_ne!(HeapUnlock(heap), 0);
            });
            struct ReleaseGuard(Arc<AtomicBool>);
            impl Drop for ReleaseGuard {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let guard = ReleaseGuard(release);
            while !locked.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }

            let e1 = detour.enable();
            let e2 = detour.disable();
            let e3 = detour.enable();

            drop(guard);
            holder.join().unwrap();

            e1.unwrap();
            e2.unwrap();
            e3.unwrap();
            assert_eq!(black_box(func)(), 22);
            assert_eq!(prot(pages), PAGE_EXECUTE_READ);
            assert_eq!(prot(pages.add(0x1000)), PAGE_EXECUTE_READWRITE);

            detour.disable().unwrap();
            assert_eq!(black_box(func)(), 11);
            assert_eq!(prot(pages), PAGE_EXECUTE_READ);
            assert_eq!(prot(pages.add(0x1000)), PAGE_EXECUTE_READWRITE);
        });

        VirtualFree(pages.cast(), 0, MEM_RELEASE);
    }
}

#[cfg(windows)]
#[test]
fn frozen_enable_does_not_deadlock_with_allocating_threads() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        VirtualAlloc, VirtualFree, VirtualProtect,
    };

    // SAFETY: Allocates one private test page, protects it RX, toggles a `RawDetour` under
    // `frozen`, joins all worker threads, and frees the page.
    unsafe {
        let code = VirtualAlloc(
            std::ptr::null(),
            0x1000,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_EXECUTE_READWRITE,
        ) as *mut u8;
        assert!(!code.is_null());
        let body: [u8; 6] = [0xB8, 11, 0, 0, 0, 0xC3];
        std::ptr::copy_nonoverlapping(body.as_ptr(), code, body.len());
        let mut old = 0u32;
        assert_ne!(
            VirtualProtect(code.cast(), 0x1000, PAGE_EXECUTE_READ, &mut old),
            0
        );

        let stop = Arc::new(AtomicBool::new(false));
        let workers: Vec<_> = (0..4)
            .map(|i| {
                let s = stop.clone();
                std::thread::spawn(move || {
                    let mut n = 0usize;
                    while !s.load(Ordering::Relaxed) {
                        let v = vec![i as u8; 64 + (n & 1023)];
                        black_box(v);
                        n = n.wrapping_add(1);
                    }
                })
            })
            .collect();

        with_lock(|| {
            let detour = RawDetour::new(code.cast(), ret_22 as *const ()).unwrap();
            for _ in 0..64 {
                try_frozen(code as usize, || detour.enable())
                    .expect("freeze succeeded")
                    .unwrap();
                try_frozen(code as usize, || detour.disable())
                    .expect("freeze succeeded")
                    .unwrap();
            }
        });

        stop.store(true, Ordering::Relaxed);
        for w in workers {
            w.join().unwrap();
        }
        VirtualFree(code.cast(), 0, MEM_RELEASE);
    }
}

/// A thread paused by `freeze` may hold the process heap lock, and nothing runs to
/// release it, so `freeze` must not allocate or free once it has paused anyone.
#[cfg(windows)]
#[test]
fn freeze_does_not_touch_the_heap_while_paused() {
    use std::os::windows::io::AsRawHandle;
    use std::sync::atomic::AtomicBool;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapLock, HeapUnlock};
    use windows_sys::Win32::System::Threading::{GetCurrentThreadId, WaitForSingleObject};

    static READY: AtomicBool = AtomicBool::new(false);
    with_lock(|| {
        LOCK_NOW.store(false, Ordering::Release);
        LOCKED.store(false, Ordering::Release);
        RELEASE.store(false, Ordering::Release);
        DONE.store(false, Ordering::Release);
        TIMED_OUT.store(false, Ordering::Release);
        READY.store(false, Ordering::Release);
        WATCHDOG_UP.store(false, Ordering::Release);
        SETUP_FAILED.store(false, Ordering::Release);
        let holder = std::thread::spawn(|| {
            // SAFETY: Locks and unlocks the process heap around the `freeze` seam test.
            unsafe {
                READY.store(true, Ordering::Release);
                while !LOCK_NOW.load(Ordering::Acquire) {
                    if DONE.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::yield_now();
                }
                let heap = GetProcessHeap();
                // Signalled even when the lock fails, so the seam never waits for ever.
                let locked = HeapLock(heap) != 0;
                SETUP_FAILED.fetch_or(!locked, Ordering::AcqRel);
                LOCKED.store(true, Ordering::Release);
                // Paused here by `freeze`; resumed once `frozen` has run its closure.
                while !RELEASE.load(Ordering::Acquire) {
                    std::hint::spin_loop();
                }
                if locked {
                    HeapUnlock(heap);
                }
            }
        });
        HOLDER_HANDLE.store(holder.as_raw_handle() as usize, Ordering::Release);
        while !READY.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        // SAFETY: `GetCurrentThreadId` has no preconditions.
        let tid = unsafe { GetCurrentThreadId() };
        SEAM_THREAD.store(tid, Ordering::Release);

        let got = try_frozen(0, || {
            RELEASE.store(true, Ordering::Release);
            42u32
        })
        .expect("freeze succeeded");

        SEAM_THREAD.store(0, Ordering::Release);
        DONE.store(true, Ordering::Release);
        let w = WATCHDOG_HANDLE.load(Ordering::Acquire) as windows_sys::Win32::Foundation::HANDLE;
        if !w.is_null() {
            // SAFETY: `w` is the live watchdog thread handle created in `before_pause`.
            unsafe {
                WaitForSingleObject(w, 5000);
                CloseHandle(w);
            }
        }
        holder.join().unwrap();
        assert!(
            !SETUP_FAILED.load(Ordering::Acquire),
            "test set-up failed (watchdog or HeapLock)"
        );
        assert!(
            !TIMED_OUT.load(Ordering::Acquire),
            "freeze blocked on the heap lock held by a paused thread"
        );
        assert_eq!(got, 42);
    });
}

#[test]
fn should_freeze_skips_startup_and_wine() {
    assert!(should_freeze(false, false));
    assert!(!should_freeze(true, false));
    assert!(!should_freeze(false, true));
    assert!(!should_freeze(true, true));
}

#[test]
fn wx_block_rejects_zero_size() {
    assert!(wx_block(0).is_none());
}

#[test]
fn reset_swapped_for_test_clears_swapped_table() {
    let local = HookRuntimeState::new();
    crate::sys::lock(&local.swapped).insert((0xdead_beef, "test_export".to_string()), 0x1234);
    assert!(
        crate::sys::lock(&local.swapped).contains_key(&(0xdead_beef, "test_export".to_string()))
    );
    local.reset_swapped_for_test();
    assert!(
        !crate::sys::lock(&local.swapped).contains_key(&(0xdead_beef, "test_export".to_string()))
    );
}

#[test]
#[should_panic(expected = "lock-order inversion")]
fn hook_lock_rejects_acquisition_while_holding_arena() {
    let _arena = crate::sys::lock_order::enter(LockLevel::HookArena, "hook.arena");
    let _hook = hook_lock();
}

#[test]
#[should_panic(expected = "lock reentrancy")]
fn hook_lock_rejects_same_thread_reentrancy() {
    let _first = hook_lock();
    let _second = hook_lock();
}

#[test]
fn evict_swapped_removes_only_unloaded_base() {
    let unloaded = 0xCAFE_1000usize;
    let kept = 0xCAFE_2000usize;
    {
        let mut map = lock_ordered(&STATE.swapped, LockLevel::SwappedTable, "hook.swapped");
        map.insert((unloaded, "ExportA".to_string()), 0x1111);
        map.insert((unloaded, "ExportB".to_string()), 0x2222);
        map.insert((kept, "ExportA".to_string()), 0x3333);
    }
    evict_swapped(unloaded);
    assert_eq!(stub_for(unloaded, "ExportA"), None);
    assert_eq!(stub_for(unloaded, "ExportB"), None);
    assert_eq!(stub_for(kept, "ExportA"), Some(0x3333));
    evict_swapped(kept);
    assert_eq!(stub_for(kept, "ExportA"), None);
}
