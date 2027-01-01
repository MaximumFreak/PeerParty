use super::*;
use std::sync::atomic::AtomicU64;

static LAST_LOBBY_ID: AtomicU64 = AtomicU64::new(0);
static LAST_RESULT_ERR: AtomicU64 = AtomicU64::new(u64::MAX);

unsafe extern "C" fn capture_result_u64(
    result: *mut Discord_ClientResult,
    val: u64,
    _ud: *mut c_void,
) {
    LAST_LOBBY_ID.store(val, Ordering::SeqCst);
    let err = if result.is_null() {
        u64::MAX
    } else {
        // SAFETY: `result` was constructed by `call_result_u64_cb`.
        unsafe {
            let ptr = (*result).opaque;
            if ptr.is_null() {
                u64::MAX
            } else {
                let err = (*ptr.cast::<ClientResultData>()).error_type as u64;
                super::super::handles::drop_opaque::<ClientResultData>(&raw mut (*result).opaque);
                err
            }
        }
    };
    LAST_RESULT_ERR.store(err, Ordering::SeqCst);
}

#[test]
fn early_search_done_replays_on_register_pending_search() {
    LAST_LOBBY_ID.store(0, Ordering::SeqCst);
    LAST_RESULT_ERR.store(u64::MAX, Ordering::SeqCst);

    let mut st = SocialState::new();
    let search_id = 12345;
    let lid = social_lobby_id("early-secret");
    let mut evicted = Vec::new();

    // Simulate free-threaded pump draining Event::SearchDone before register.
    handle_search_done(&mut st, search_id, Vec::new(), &mut evicted);
    assert!(st.early_search_results.contains_key(&search_id));

    let op = PendingLobbyOp {
        secret: "early-secret".into(),
        lobby_id: lid,
        lobby_metadata: BTreeMap::new(),
        member_metadata: BTreeMap::new(),
        callback: CallbackBox::new(Some(capture_result_u64), None, std::ptr::null_mut()),
    };
    register_pending_search(&mut st, search_id, op, &mut evicted);

    assert!(!st.early_search_results.contains_key(&search_id));
    assert!(!st.pending_lobby_searches.contains_key(&search_id));
    assert!(st.lobbies.contains_key(&lid));
    assert_eq!(st.queue.len(), 1);
    for cb in std::mem::take(&mut st.queue) {
        cb();
    }
    assert_eq!(LAST_LOBBY_ID.load(Ordering::SeqCst), lid);
    assert_eq!(
        LAST_RESULT_ERR.load(Ordering::SeqCst),
        CLIENT_ERROR_NONE as u64
    );
}

#[test]
fn early_search_done_buffer_is_bounded_fifo() {
    let mut st = SocialState::new();
    let mut evicted = Vec::new();
    let total = super::super::state::MAX_SOCIAL_EARLY_SEARCH_RESULTS + 5;
    for sid in 1..=(total as u64) {
        handle_search_done(&mut st, sid, Vec::new(), &mut evicted);
    }
    assert_eq!(
        st.early_search_results.len(),
        super::super::state::MAX_SOCIAL_EARLY_SEARCH_RESULTS
    );
    assert_eq!(
        st.order.early_search_results.len(),
        super::super::state::MAX_SOCIAL_EARLY_SEARCH_RESULTS
    );
    assert!(!st.early_search_results.contains_key(&1));
    assert!(st.early_search_results.contains_key(&(total as u64)));
}
