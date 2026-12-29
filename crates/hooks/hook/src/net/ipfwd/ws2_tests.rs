use super::{fanout_sync_result, fanout_wsa_result, require_external_payload};

#[test]
fn external_payload_sets_wsaemsgsize_when_none() {
    use windows_sys::Win32::Networking::WinSock::WSAEMSGSIZE;
    let mut err = None;
    assert_eq!(require_external_payload(None, |e| err = Some(e)), None);
    assert_eq!(err, Some(WSAEMSGSIZE));

    let mut err = None;
    assert_eq!(
        require_external_payload(Some(vec![1, 2, 3]), |e| err = Some(e)),
        Some(vec![1, 2, 3])
    );
    assert_eq!(err, None);
}

#[test]
fn fanout_sync_returns_error_when_all_sends_fail() {
    assert_eq!(fanout_sync_result(0, 42, []), 42);
    assert_eq!(fanout_sync_result(2, 42, [-1, -1]), -1);
    assert_eq!(fanout_sync_result(2, 42, [-1, 17]), 17);
    assert_eq!(fanout_sync_result(2, 42, [19, -1]), 19);
}

#[test]
fn fanout_wsa_preserves_overlapped_and_pending_final_result() {
    use windows_sys::Win32::Networking::WinSock::{WSA_IO_PENDING as P, WSAECONNRESET as R};
    let f = fanout_wsa_result;
    assert_eq!(f(true, true, -1, P, -1, P), (-1, Some(P)));
    assert_eq!(f(true, true, -1, R, -1, R), (-1, Some(R)));
    assert_eq!(f(true, true, 0, 0, -1, R), (0, None));
    assert_eq!(f(false, true, -1, P, -1, P), (-1, Some(P)));
    assert_eq!(f(false, true, -1, R, -1, R), (0, None));
    assert_eq!(f(false, false, -1, R, -1, R), (-1, Some(R)));
}
