use std::sync::atomic::{AtomicU32, Ordering};

use peerparty_base::com::{ComIid, ComPtr, Guid as BaseGuid};

use super::com_slot_ext;

const S_OK: i32 = 0;
const E_FAIL: i32 = -2147467259; // 0x80004005
const E_INVALIDARG: i32 = -2147024809; // 0x80070057

const TEST_IID: BaseGuid = BaseGuid(
    0x11223344,
    0x5566,
    0x7788,
    [0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x00],
);

com_interfaces! {
    struct IFakeCom = TEST_IID;
}

com_slot_ext!(trait FakeSlotExt for IFakeCom {
    add_pair_slot => 3,
    set_tag_slot => 4,
});

#[repr(C)]
struct FakeVtbl {
    query_interface: unsafe extern "system" fn(usize, *const BaseGuid, *mut usize) -> i32,
    add_ref: unsafe extern "system" fn(usize) -> u32,
    release: unsafe extern "system" fn(usize) -> u32,
    add_pair: unsafe extern "system" fn(usize, u32, u32) -> u32,
    set_tag: unsafe extern "system" fn(usize, u32),
    get_child: unsafe extern "system" fn(usize, i32, *mut usize) -> i32,
    get_pair: unsafe extern "system" fn(usize, u32, *mut [u32; 2]) -> i32,
    get_sret: unsafe extern "system" fn(usize, *mut [u32; 2]) -> *mut [u32; 2],
}

#[repr(C)]
struct FakeObj {
    vtbl: *const FakeVtbl,
    refs: AtomicU32,
    tag: AtomicU32,
}

unsafe extern "system" fn fake_qi(_this: usize, _iid: *const BaseGuid, out: *mut usize) -> i32 {
    if !out.is_null() {
        // SAFETY: `out` is checked non-null.
        unsafe { *out = 0 };
    }
    E_FAIL
}

unsafe extern "system" fn fake_add_ref(this: usize) -> u32 {
    // SAFETY: Caller passes a valid `FakeObj` pointer as `this`.
    let obj = unsafe { &*(this as *const FakeObj) };
    obj.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn fake_release(this: usize) -> u32 {
    // SAFETY: Caller passes a valid `FakeObj` pointer as `this`.
    let obj = unsafe { &*(this as *const FakeObj) };
    obj.refs.fetch_sub(1, Ordering::Relaxed).saturating_sub(1)
}

unsafe extern "system" fn fake_add_pair(this: usize, a: u32, b: u32) -> u32 {
    // SAFETY: Caller passes a valid `FakeObj` pointer as `this`.
    let obj = unsafe { &*(this as *const FakeObj) };
    a + b + obj.tag.load(Ordering::Relaxed)
}

unsafe extern "system" fn fake_set_tag(this: usize, tag: u32) {
    // SAFETY: Caller passes a valid `FakeObj` pointer as `this`.
    let obj = unsafe { &*(this as *const FakeObj) };
    obj.tag.store(tag, Ordering::Relaxed);
}

unsafe extern "system" fn fake_get_child(this: usize, mode: i32, out: *mut usize) -> i32 {
    match mode {
        0 => {
            // SAFETY: Caller passes a valid `FakeObj` pointer as `this`.
            unsafe { fake_add_ref(this) };
            // SAFETY: Test harness passes a valid non-null `out` pointer.
            unsafe { *out = this };
            S_OK
        }
        1 => {
            // SAFETY: Test harness passes a valid non-null `out` pointer.
            unsafe { *out = 0 };
            S_OK
        }
        _ => {
            // SAFETY: Test harness passes a valid non-null `out` pointer.
            unsafe { *out = this };
            E_FAIL
        }
    }
}

unsafe extern "system" fn fake_get_pair(this: usize, scale: u32, out: *mut [u32; 2]) -> i32 {
    if scale == 0 {
        return E_INVALIDARG;
    }
    // SAFETY: Caller passes a valid `FakeObj` pointer as `this`.
    let obj = unsafe { &*(this as *const FakeObj) };
    let tag = obj.tag.load(Ordering::Relaxed);
    // SAFETY: Test harness passes a valid non-null `out` pointer.
    unsafe { *out = [scale, scale * 2 + tag] };
    S_OK
}

unsafe extern "system" fn fake_get_sret(this: usize, out: *mut [u32; 2]) -> *mut [u32; 2] {
    // SAFETY: Caller passes a valid `FakeObj` pointer as `this`.
    let obj = unsafe { &*(this as *const FakeObj) };
    // SAFETY: Test harness passes a valid non-null `out` pointer.
    unsafe { *out = [0x1234, obj.tag.load(Ordering::Relaxed)] };
    out
}

static FAKE_VTBL: FakeVtbl = FakeVtbl {
    query_interface: fake_qi,
    add_ref: fake_add_ref,
    release: fake_release,
    add_pair: fake_add_pair,
    set_tag: fake_set_tag,
    get_child: fake_get_child,
    get_pair: fake_get_pair,
    get_sret: fake_get_sret,
};

fn make_fake() -> Box<FakeObj> {
    Box::new(FakeObj {
        vtbl: &FAKE_VTBL,
        refs: AtomicU32::new(1),
        tag: AtomicU32::new(0),
    })
}

#[test]
fn com_interfaces_and_slot_ext_bind_iid_and_slots() {
    assert_eq!(IFakeCom::IID, TEST_IID);
    let obj = make_fake();
    let raw = (&*obj as *const FakeObj) as usize;
    // SAFETY: `obj` is a valid heap-allocated `FakeObj` implementing `IFakeCom` for this test.
    let ptr = unsafe { ComPtr::<IFakeCom>::from_borrowed(raw) }.unwrap();
    assert_eq!(ptr.add_pair_slot(), fake_add_pair as *const () as usize);
    assert_eq!(ptr.set_tag_slot(), fake_set_tag as *const () as usize);
    drop(ptr);
    assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
}

#[test]
fn com_call_dispatches_value_and_void_slots() {
    let obj = make_fake();
    let raw = (&*obj as *const FakeObj) as usize;
    assert_eq!(com_call!(raw, 3, (10 => u32, 20 => u32) -> u32), 30);
    com_call!(raw, 4, (7 => u32));
    assert_eq!(com_call!(raw, 3, (10 => u32, 20 => u32) -> u32), 37);
}

#[test]
fn com_call_ptr_opt_and_res_handle_ok_null_and_err() {
    let obj = make_fake();
    let raw = (&*obj as *const FakeObj) as usize;

    // S_OK with non-null out pointer returns ComPtr and releases on drop.
    let child_opt: Option<ComPtr<IFakeCom>> = com_call_ptr_opt!(raw, 5, (0 => i32));
    let child_opt = child_opt.expect("S_OK with non-null pointer");
    assert_eq!(child_opt.as_raw(), raw);
    assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
    drop(child_opt);
    assert_eq!(obj.refs.load(Ordering::Relaxed), 1);

    let child_res: Result<ComPtr<IFakeCom>, i32> = com_call_ptr_res!(raw, 5, (0 => i32));
    let child_res = child_res.expect("S_OK with non-null pointer");
    assert_eq!(obj.refs.load(Ordering::Relaxed), 2);
    drop(child_res);
    assert_eq!(obj.refs.load(Ordering::Relaxed), 1);

    // S_OK with null out pointer yields None / Err(S_OK).
    let null_opt: Option<ComPtr<IFakeCom>> = com_call_ptr_opt!(raw, 5, (1 => i32));
    assert!(null_opt.is_none());
    let null_res: Result<ComPtr<IFakeCom>, i32> = com_call_ptr_res!(raw, 5, (1 => i32));
    assert!(matches!(null_res, Err(S_OK)));

    // Negative HRESULT ignores out pointer and yields None / Err(E_FAIL) without releasing.
    let err_opt: Option<ComPtr<IFakeCom>> = com_call_ptr_opt!(raw, 5, (-1 => i32));
    assert!(err_opt.is_none());
    let err_res: Result<ComPtr<IFakeCom>, i32> = com_call_ptr_res!(raw, 5, (-1 => i32));
    assert!(matches!(err_res, Err(E_FAIL)));
    assert_eq!(obj.refs.load(Ordering::Relaxed), 1);
}

#[test]
fn com_call_out_and_sret_populate_outputs_and_propagate_hr() {
    let obj = make_fake();
    let raw = (&*obj as *const FakeObj) as usize;
    com_call!(raw, 4, (5 => u32));

    assert_eq!(
        com_call_out_res!(raw, 6, (3 => u32) => [u32; 2]),
        Ok([3, 11])
    );
    assert_eq!(
        com_call_out_res!(raw, 6, (0 => u32) => [u32; 2]),
        Err(E_INVALIDARG)
    );
    assert_eq!(
        com_call_out_opt!(raw, 6, (4 => u32) => [u32; 2]),
        Some([4, 13])
    );
    assert_eq!(com_call_out_opt!(raw, 6, (0 => u32) => [u32; 2]), None);
    assert_eq!(com_call_sret!(raw, 7 => [u32; 2]), [0x1234, 5]);
}

#[test]
fn iid_unwrapped_object_matches_reshade_guid() {
    let g = super::IID_UNWRAPPED_OBJECT;
    assert_eq!(
        (g.0, g.1, g.2, g.3),
        (
            0x7F2C9A11,
            0x3B4E,
            0x4D6A,
            [0x81, 0x2F, 0x5E, 0x9C, 0xD3, 0x7A, 0x1B, 0x42],
        )
    );
}

#[test]
fn unwrap_reshade_handles_null_proxy_and_non_proxy() {
    const E_NOINTERFACE: i32 = -2147467262; // 0x80004002

    #[repr(C)]
    struct ProxyVtbl {
        query_interface: unsafe extern "system" fn(usize, *const super::Guid, *mut usize) -> i32,
        add_ref: unsafe extern "system" fn(usize) -> u32,
        release: unsafe extern "system" fn(usize) -> u32,
    }

    #[repr(C)]
    struct ProxyObj {
        vtbl: *const ProxyVtbl,
        refs: AtomicU32,
        inner: usize,
    }

    unsafe extern "system" fn proxy_qi(
        this: usize,
        iid: *const super::Guid,
        out: *mut usize,
    ) -> i32 {
        // SAFETY: Caller passes a valid `ProxyObj` pointer as `this`.
        let proxy = unsafe { &*(this as *const ProxyObj) };
        // SAFETY: `unwrap_reshade` passes a valid reference to `IID_UNWRAPPED_OBJECT`.
        let got = unsafe { &*iid };
        let want = super::IID_UNWRAPPED_OBJECT;
        if (got.0, got.1, got.2, got.3) == (want.0, want.1, want.2, want.3) {
            // SAFETY: `proxy.inner` is a live `FakeObj` pointer owned by the test.
            unsafe { fake_add_ref(proxy.inner) };
            // SAFETY: `unwrap_reshade` passes a valid non-null `out` pointer.
            unsafe { *out = proxy.inner };
            S_OK
        } else {
            if !out.is_null() {
                // SAFETY: `out` is checked non-null.
                unsafe { *out = 0 };
            }
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn proxy_add_ref(this: usize) -> u32 {
        // SAFETY: Caller passes a valid `ProxyObj` pointer as `this`.
        let proxy = unsafe { &*(this as *const ProxyObj) };
        proxy.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn proxy_release(this: usize) -> u32 {
        // SAFETY: Caller passes a valid `ProxyObj` pointer as `this`.
        let proxy = unsafe { &*(this as *const ProxyObj) };
        proxy.refs.fetch_sub(1, Ordering::Relaxed).saturating_sub(1)
    }

    static PROXY_VTBL: ProxyVtbl = ProxyVtbl {
        query_interface: proxy_qi,
        add_ref: proxy_add_ref,
        release: proxy_release,
    };

    // Null pointer returns None without dereferencing.
    // SAFETY: `unwrap_reshade` explicitly handles 0 safely.
    assert!(unsafe { super::unwrap_reshade::<IFakeCom>(0) }.is_none());

    // Non-proxy object (QI fails) returns None without altering refcount.
    let inner = make_fake();
    let inner_raw = (&*inner as *const FakeObj) as usize;
    // SAFETY: `inner_raw` is a live `FakeObj` implementing `IUnknown`.
    assert!(unsafe { super::unwrap_reshade::<IFakeCom>(inner_raw) }.is_none());
    assert_eq!(inner.refs.load(Ordering::Relaxed), 1);

    // ReShade proxy returns AddRef'd inner pointer and releases it on drop.
    let proxy = Box::new(ProxyObj {
        vtbl: &PROXY_VTBL,
        refs: AtomicU32::new(1),
        inner: inner_raw,
    });
    let proxy_raw = (&*proxy as *const ProxyObj) as usize;
    // SAFETY: `proxy_raw` is a live `ProxyObj` returning `inner_raw` for `IID_UNWRAPPED_OBJECT`.
    let unwrapped = unsafe { super::unwrap_reshade::<IFakeCom>(proxy_raw) }
        .expect("proxy unwraps to inner COM object");
    assert_eq!(unwrapped.as_raw(), inner_raw);
    assert_eq!(inner.refs.load(Ordering::Relaxed), 2);
    assert_eq!(proxy.refs.load(Ordering::Relaxed), 1);
    drop(unwrapped);
    assert_eq!(inner.refs.load(Ordering::Relaxed), 1);
    assert_eq!(proxy.refs.load(Ordering::Relaxed), 1);
}
