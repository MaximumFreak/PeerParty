use super::*;

#[test]
fn find_all_bytes_finds_multiple_and_overlapping() {
    assert_eq!(find_all_bytes(b"ababa", b"aba"), vec![0, 2]);
    assert_eq!(find_all_bytes(b"hello", b"world"), Vec::<usize>::new());
    assert_eq!(find_all_bytes(b"hi", b""), Vec::<usize>::new());
    assert_eq!(find_all_bytes(b"a", b"ab"), Vec::<usize>::new());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn find_lea_in_slice_matches_rip_relative_targets() {
    // 48 8D 0D <disp32>: lea rcx, [rip + disp32]
    // At va = 0x1000, next RIP = 0x1007. Target = 0x2000 => disp = 0x0FF9.
    let disp: i32 = 0x0FF9;
    let mut code = vec![0x90, 0x90];
    code.extend_from_slice(&[0x48, 0x8D, 0x0D]);
    code.extend_from_slice(&disp.to_le_bytes());
    code.push(0xC3);

    // Slice starts at 0x0FFE so the LEA is at 0x1000.
    assert_eq!(find_lea_in_slice(0x0FFE, &code, &[0x2000]), Some(0x1000));
    assert_eq!(find_lea_in_slice(0x0FFE, &code, &[0x3000]), None);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn last_call_before_picks_last_external_call_in_window() {
    let mut buf = [0x90u8; 64];
    let base = buf.as_ptr() as usize;
    let func_start = base;
    let func_end = base + 32;
    let ext_target = base + 48;
    let int_target = base + 4;

    // First call at +8 -> external target (base + 48)
    let disp1 = (ext_target as isize - (base + 8 + 5) as isize) as i32;
    buf[8] = 0xE8;
    buf[9..13].copy_from_slice(&disp1.to_le_bytes());

    // Second call at +16 -> internal target (inside func_start..func_end), must be ignored
    let disp2 = (int_target as isize - (base + 16 + 5) as isize) as i32;
    buf[16] = 0xE8;
    buf[17..21].copy_from_slice(&disp2.to_le_bytes());

    let lea_va = base + 24;
    let ranges = [(base, buf.len())];
    assert_eq!(
        last_call_before(func_start, func_end, lea_va, 32, &ranges),
        Some(ext_target)
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn find_ssl_connect_before_finds_call_before_cmp_eax_1() {
    let mut buf = [0x90u8; 96];
    let base = buf.as_ptr() as usize;
    let target_fn = base + 80;

    // Place CALL target_fn at +16 followed by `cmp eax, 1` (83 f8 01) at +24
    let disp = (target_fn as isize - (base + 16 + 5) as isize) as i32;
    buf[16] = 0xE8;
    buf[17..21].copy_from_slice(&disp.to_le_bytes());
    buf[24..27].copy_from_slice(&[0x83, 0xF8, 0x01]);

    let lea_va = base + 48;
    let ranges = [(base, buf.len())];
    assert_eq!(
        find_ssl_connect_before(base, lea_va, &ranges),
        Some(target_fn)
    );
}

#[test]
fn zero_word_mask_and_find_new_ctx_code_cb_detect_installed_callback() {
    let mut ctx_mem = [0usize; CTX_SCAN_WORDS];
    ctx_mem[2] = 0x1111; // pre-existing non-zero word
    let ctx_addr = ctx_mem.as_ptr() as usize;
    let mask = zero_word_mask(ctx_addr).expect("readable ctx");
    assert_eq!(mask & (1u64 << 2), 0);
    assert_ne!(mask & (1u64 << 18), 0);

    // Simulate CURLOPT_SSL_CTX_FUNCTION installing app_verify_callback at word 18.
    let fake_code_base = 0x4000_0000usize;
    let fake_cb = fake_code_base + 0x1234;
    ctx_mem[18] = fake_cb;
    let ranges = [(fake_code_base, 0x10_0000)];

    let found = find_new_ctx_code_cb(ctx_addr, mask, &ranges);
    assert_eq!(
        found,
        Some((ctx_addr + 18 * std::mem::size_of::<usize>(), fake_cb))
    );

    // Non-code pointer should not match.
    ctx_mem[18] = 0x9999;
    assert_eq!(
        find_new_ctx_code_cb(ctx_mem.as_ptr() as usize, mask, &ranges),
        None
    );
}

#[test]
fn connect_guard_clears_and_restores_app_verify_and_handles_reentrancy() {
    let mut slot: usize = 0xDEAD_BEEF;
    let slot_addr = (&raw mut slot) as usize;

    // Non-PeerParty connection must not clear slot.
    {
        let _g = ConnectGuard::enter(false, 0x1234, Some((slot_addr, 0xDEAD_BEEF)));
        assert_eq!(slot, 0xDEAD_BEEF);
        assert_eq!(CONNECT_CTX.get(), (false, 0x1234));
    }
    assert_eq!(slot, 0xDEAD_BEEF);
    assert_eq!(CONNECT_CTX.get(), (false, 0));

    // PeerParty connection clears slot, nested re-entrant call leaves it 0 and
    // does not restore early, outer drop restores original callback.
    {
        let _outer = ConnectGuard::enter(true, 0x5678, Some((slot_addr, 0xDEAD_BEEF)));
        assert_eq!(slot, 0);
        assert_eq!(CONNECT_CTX.get(), (true, 0x5678));
        {
            let _inner = ConnectGuard::enter(true, 0x5678, Some((slot_addr, 0xDEAD_BEEF)));
            assert_eq!(slot, 0);
        }
        assert_eq!(slot, 0, "inner drop must not prematurely restore slot");
    }
    assert_eq!(slot, 0xDEAD_BEEF, "outer drop must restore callback");
    assert_eq!(CONNECT_CTX.get(), (false, 0));
}

#[test]
fn connect_guard_skips_unwritable_and_invalid_slots() {
    // Code page is aligned and readable, but not writable; clearing it would AV.
    static READONLY_SLOT: usize = 0xCAFE_BABE;
    let ro_addr = (&raw const READONLY_SLOT) as usize;
    let code_addr = find_all_bytes as *const () as usize;
    let aligned_code_addr = code_addr & !(std::mem::align_of::<usize>() - 1);
    assert!(crate::sys::read::readable(
        aligned_code_addr,
        std::mem::size_of::<usize>()
    ));
    assert!(!crate::sys::win::writable(
        aligned_code_addr,
        std::mem::size_of::<usize>()
    ));
    // SAFETY: `aligned_code_addr` was just verified readable for `size_of::<usize>()` bytes.
    let code_word = unsafe { (aligned_code_addr as *const usize).read() };
    let expected = if code_word == 0 { 1 } else { code_word };
    {
        let g = ConnectGuard::enter(true, 0x9999, Some((aligned_code_addr, expected)));
        assert_eq!(g.cleared_app_verify, None);
    }
    assert_eq!(CONNECT_CTX.get(), (false, 0));

    // Null and unaligned addresses must also be skipped safely.
    {
        let g_null = ConnectGuard::enter(true, 0x1, Some((0, 0xDEAD_BEEF)));
        assert_eq!(g_null.cleared_app_verify, None);
        let g_unaligned = ConnectGuard::enter(true, 0x2, Some((ro_addr + 1, 0xDEAD_BEEF)));
        assert_eq!(g_unaligned.cleared_app_verify, None);
    }
    assert_eq!(CONNECT_CTX.get(), (false, 0));
}

#[test]
fn tracked_clears_peerparty_ssl_on_sni_reset_and_terminal_connect_only() {
    let mut t = Tracked::default();
    let ssl = 0x1000usize;
    let slot = (0x2000usize, 0x3000usize);

    // Non-blocking retry (rc < 0) keeps peerparty_ssls and ssl_app_verify.
    t.insert_peerparty_ssl(ssl);
    t.ssl_app_verify.insert(ssl, slot);
    t.finish_ssl_connect(ssl, -1);
    assert!(t.peerparty_ssls.contains(&ssl));
    assert_eq!(t.ssl_app_verify.get(&ssl), Some(&slot));

    // Terminal failure (rc == 0) clears both peerparty_ssls and ssl_app_verify.
    t.finish_ssl_connect(ssl, 0);
    assert!(!t.peerparty_ssls.contains(&ssl));
    assert!(!t.peerparty_ssls_order.contains(&ssl));
    assert!(!t.ssl_app_verify.contains_key(&ssl));

    // Terminal success (rc == 1) also clears both.
    t.insert_peerparty_ssl(ssl);
    t.ssl_app_verify.insert(ssl, slot);
    t.finish_ssl_connect(ssl, 1);
    assert!(!t.peerparty_ssls.contains(&ssl));
    assert!(!t.ssl_app_verify.contains_key(&ssl));

    // Non-PeerParty SNI update clears peerparty_ssls and order while preserving ssl_app_verify
    // so external SSL_connect calls still hold the shared callback slot.
    t.insert_peerparty_ssl(ssl);
    t.ssl_app_verify.insert(ssl, slot);
    t.clear_peerparty_ssl(ssl);
    assert!(!t.peerparty_ssls.contains(&ssl));
    assert!(!t.peerparty_ssls_order.contains(&ssl));
    assert_eq!(t.ssl_app_verify.get(&ssl), Some(&slot));
}
