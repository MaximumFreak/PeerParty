use super::*;
use crate::gfwl::state::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_FILES, HRESULT_INSUFFICIENT_BUFFER,
};

#[test]
fn xhv_engine_vtable_and_refcount() {
    assert_eq!(
        std::mem::size_of::<XhvEngineVtbl>(),
        20 * std::mem::size_of::<usize>()
    );
    assert_eq!(
        // SAFETY: Null `engine` pointer is rejected immediately.
        unsafe { xhv_create_engine(std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut()) },
        0x8007_0057u32 as i32
    );

    let mut thread = 0xDEADusize;
    let mut raw: *mut c_void = std::ptr::null_mut();
    assert_eq!(
        // SAFETY: `thread` and `raw` are valid writable stack locals.
        unsafe { xhv_create_engine(std::ptr::null(), &mut thread, &mut raw) },
        0
    );
    assert_eq!(thread, 0);
    assert!(!raw.is_null());

    let eng = raw.cast::<XhvEngine>();
    // SAFETY: `eng` was returned by `xhv_create_engine` with refcount 1 and stays live until the second `release`.
    unsafe {
        let vtbl = &*(*eng).vtbl;
        assert_eq!((vtbl.add_ref)(eng), 2);
        assert_eq!((vtbl.register_local_talker)(eng, 0), 0);
        assert_eq!((vtbl.is_local_talking)(eng, 0), 0);
        assert_eq!((vtbl.is_headset_present)(eng, 0), 0);
        assert_eq!((vtbl.get_data_ready_flags)(eng), 0);
        let mut count = 7u32;
        assert_eq!(
            (vtbl.get_remote_talkers)(eng, &mut count, std::ptr::null_mut()),
            0
        );
        assert_eq!(count, 0);
        let (mut sz, mut pkts) = (16u32, 3u32);
        assert_eq!(
            (vtbl.get_local_chat_data)(eng, 0, std::ptr::null_mut(), &mut sz, &mut pkts),
            0
        );
        assert_eq!((sz, pkts), (0, 0));
        assert_eq!((vtbl.release)(eng), 1);
        assert_eq!((vtbl.release)(eng), 0);
    }
}

#[test]
fn xstorage_enumerate_takes_cb_results_by_value() {
    let mut buf = [0xAAu8; 16];
    // SAFETY: `buf` holds 16 writable bytes and `ov` is null.
    let rc = unsafe {
        xstorage_enumerate(
            0,
            std::ptr::null(),
            0,
            10,
            buf.len() as u32,
            buf.as_mut_ptr().cast(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, ERROR_NO_MORE_FILES);
    assert_eq!(&buf[..12], &[0u8; 12]);
    assert_eq!(&buf[12..], &[0xAAu8; 4]);
}

#[test]
fn ethernet_link_input_unprotect_and_string_verify_abi() {
    // ACTIVE | 100MBPS | FULL_DUPLEX (not 10MBPS).
    assert_eq!(
        // SAFETY: `xnet_get_ethernet_link_status` takes no pointers.
        unsafe { xnet_get_ethernet_link_status() },
        0x0001 | 0x0002 | 0x0008
    );

    // XLiveInput rejects null with E_POINTER and clears fHandled (+20).
    assert_eq!(
        // SAFETY: Null pointer is rejected immediately.
        unsafe { xlive_input(std::ptr::null_mut()) },
        0x8000_4003u32 as i32
    );
    let mut input = [0x1122_3344u32; 7];
    // SAFETY: `input` is 28 writable bytes, covering `fHandled` at +20.
    assert_eq!(unsafe { xlive_input(input.as_mut_ptr().cast()) }, 0);
    assert_eq!(input[4], 0x1122_3344);
    assert_eq!(input[5], 0);
    assert_eq!(input[6], 0x1122_3344);

    // XLiveUnprotectData writes context handle on success, 0 on insufficient buffer.
    let src = *b"abcd";
    let mut dst = [0u8; 4];
    let mut out_len = 0u32;
    let mut ctx = 0xDEADusize;
    assert_eq!(
        // SAFETY: All pointers reference valid stack arrays/locals.
        unsafe {
            xlive_unprotect_data(
                src.as_ptr(),
                src.len() as u32,
                dst.as_mut_ptr(),
                &mut out_len,
                &mut ctx,
            )
        },
        HRESULT_INSUFFICIENT_BUFFER as i32
    );
    assert_eq!(ctx, 0);
    assert_eq!(out_len, 4);
    assert_eq!(
        // SAFETY: `dst` has 4 writable bytes matching `out_len`.
        unsafe {
            xlive_unprotect_data(
                src.as_ptr(),
                src.len() as u32,
                dst.as_mut_ptr(),
                &mut out_len,
                &mut ctx,
            )
        },
        0
    );
    assert_eq!(ctx, 0x4746_9001);
    assert_eq!(&dst, b"abcd");

    // XStringVerify uses packed 6-byte STRING_VERIFY_RESPONSE + count * 4 HRESULTs.
    let mut small = [0u8; 10];
    assert_eq!(
        // SAFETY: `small` has 10 bytes; insufficient buffer is returned before writing.
        unsafe {
            xstring_verify(
                0,
                std::ptr::null(),
                2,
                std::ptr::null(),
                small.len() as u32,
                small.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        },
        ERROR_INSUFFICIENT_BUFFER
    );
    let mut buf = [0xCCu8; 18];
    assert_eq!(
        // SAFETY: `buf` has 18 writable bytes (exceeding the 14-byte response).
        unsafe {
            xstring_verify(
                0,
                std::ptr::null(),
                2,
                std::ptr::null(),
                14,
                buf.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        },
        ERROR_SUCCESS
    );
    assert_eq!(u16::from_le_bytes([buf[0], buf[1]]), 2);
    let ptr_field = u32::from_le_bytes([buf[2], buf[3], buf[4], buf[5]]);
    // SAFETY: Offset 6 is within the 18-byte `buf` array.
    assert_eq!(ptr_field, (unsafe { buf.as_ptr().add(6) }) as usize as u32);
    assert_eq!(&buf[6..14], &[0u8; 8]);
    assert_eq!(&buf[14..18], &[0xCC; 4]);
}

#[test]
fn xuser_get_property_uses_pointer_layout_for_short_unicode_and_binary() {
    // Short (<= 8 bytes) UNICODE property must use { cbData, pwszData } layout, not inline.
    let unicode_id: u32 = 0x4000_7701;
    let utf16_hi: [u8; 6] = [b'H', 0, b'i', 0, 0, 0];
    // SAFETY: `utf16_hi` holds 6 readable bytes.
    unsafe {
        xuser_set_property(
            0,
            unicode_id,
            utf16_hi.len() as u32,
            utf16_hi.as_ptr().cast(),
        );
    };

    let mut buf = [0u8; 32];
    buf[..4].copy_from_slice(&unicode_id.to_le_bytes());
    let mut cb = 24u32;
    assert_eq!(
        // SAFETY: `buf` has 32 writable bytes and `cb` is a valid `u32`.
        unsafe { xuser_get_property(0, &mut cb, buf.as_mut_ptr(), std::ptr::null_mut()) },
        ERROR_INSUFFICIENT_BUFFER
    );
    assert_eq!(cb, 30);

    cb = buf.len() as u32;
    assert_eq!(
        // SAFETY: `buf` has 32 writable bytes and `cb` is a valid `u32`.
        unsafe { xuser_get_property(0, &mut cb, buf.as_mut_ptr(), std::ptr::null_mut()) },
        ERROR_SUCCESS
    );
    assert_eq!(cb, 30);
    assert_eq!(buf[8], 4);
    assert_eq!(u32::from_le_bytes(buf[16..20].try_into().unwrap()), 6);
    assert_eq!(
        u32::from_le_bytes(buf[20..24].try_into().unwrap()),
        // SAFETY: Offset 24 is within the 32-byte `buf` array.
        (unsafe { buf.as_ptr().add(24) }) as usize as u32
    );
    assert_eq!(&buf[24..30], &utf16_hi);

    // Short (<= 8 bytes) BINARY property also uses { cbData, pbData }.
    let bin_id: u32 = 0x6000_7702;
    let blob: [u8; 4] = [0xDE, 0xAD, 0xBE, 0xEF];
    // SAFETY: `blob` holds 4 readable bytes.
    unsafe { xuser_set_property(0, bin_id, blob.len() as u32, blob.as_ptr().cast()) };
    let mut bbuf = [0u8; 32];
    bbuf[..4].copy_from_slice(&bin_id.to_le_bytes());
    let mut bcb = bbuf.len() as u32;
    assert_eq!(
        // SAFETY: `bbuf` has 32 writable bytes and `bcb` is a valid `u32`.
        unsafe { xuser_get_property(0, &mut bcb, bbuf.as_mut_ptr(), std::ptr::null_mut()) },
        ERROR_SUCCESS
    );
    assert_eq!(bcb, 28);
    assert_eq!(bbuf[8], 6);
    assert_eq!(u32::from_le_bytes(bbuf[16..20].try_into().unwrap()), 4);
    assert_eq!(
        u32::from_le_bytes(bbuf[20..24].try_into().unwrap()),
        // SAFETY: Offset 24 is within the 32-byte `bbuf` array.
        (unsafe { bbuf.as_ptr().add(24) }) as usize as u32
    );
    assert_eq!(&bbuf[24..28], &blob);

    // Unset/empty UNICODE property reports cbData=0, pwszData=0, needed=24.
    let empty_id: u32 = 0x4000_7703;
    let mut ebuf = [0xFFu8; 24];
    ebuf[..4].copy_from_slice(&empty_id.to_le_bytes());
    let mut ecb = ebuf.len() as u32;
    assert_eq!(
        // SAFETY: `ebuf` has 24 writable bytes and `ecb` is a valid `u32`.
        unsafe { xuser_get_property(0, &mut ecb, ebuf.as_mut_ptr(), std::ptr::null_mut()) },
        ERROR_SUCCESS
    );
    assert_eq!(ecb, 24);
    assert_eq!(ebuf[8], 4);
    assert_eq!(u32::from_le_bytes(ebuf[16..20].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(ebuf[20..24].try_into().unwrap()), 0);

    // Scalar INT32 property remains inline at +16.
    let int_id: u32 = 0x1000_7704;
    let val = 42i32.to_le_bytes();
    // SAFETY: `val` holds 4 readable bytes.
    unsafe { xuser_set_property(0, int_id, val.len() as u32, val.as_ptr().cast()) };
    let mut ibuf = [0u8; 24];
    ibuf[..4].copy_from_slice(&int_id.to_le_bytes());
    let mut icb = ibuf.len() as u32;
    assert_eq!(
        // SAFETY: `ibuf` has 24 writable bytes and `icb` is a valid `u32`.
        unsafe { xuser_get_property(0, &mut icb, ibuf.as_mut_ptr(), std::ptr::null_mut()) },
        ERROR_SUCCESS
    );
    assert_eq!(icb, 24);
    assert_eq!(ibuf[8], 1);
    assert_eq!(i32::from_le_bytes(ibuf[16..20].try_into().unwrap()), 42);
}

#[test]
fn gfwl_export_table_unique_and_consistent() {
    let mut seen_ords = HashSet::new();
    let mut seen_names = HashSet::new();
    for &(ord, name) in ALL_EXPORTS {
        assert!(seen_ords.insert(ord), "duplicate GFWL ordinal #{ord}");
        assert!(seen_names.insert(name), "duplicate GFWL export name {name}");
        let by_ord = resolve_ordinal(ord).expect("ordinal should resolve");
        let by_name = resolve_name(name).expect("name should resolve");
        assert_ne!(by_ord, 0);
        assert_eq!(by_ord, by_name, "mismatch for #{ord} ({name})");
    }
}

#[test]
fn xnet_inaddr_to_string_formats_and_truncates() {
    let fmt = |oct: [u8; 4], cap: usize| {
        let mut buf = vec![0xAAu8; cap];
        // SAFETY: `buf` is valid for writes of `cap` bytes.
        unsafe { xnet_inaddr_to_string(u32::from_ne_bytes(oct), buf.as_mut_ptr(), cap as i32) };
        let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..nul]).into_owned()
    };
    assert_eq!(fmt([127, 0, 0, 1], 16), "127.0.0.1");
    assert_eq!(fmt([255, 255, 255, 255], 16), "255.255.255.255");
    assert_eq!(fmt([255, 255, 255, 255], 8), "255.255");
    assert_eq!(fmt([10, 0, 0, 2], 1), "");
}
