use std::collections::VecDeque;

use super::*;

#[test]
fn wait_search_result_wakes_immediately_on_completion() {
    let test_hub = Arc::new(BlazeHub::new());
    let h = Arc::clone(&test_hub);
    let producer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5));
        h.searches.complete(77, vec![Lobby::new(NS)]);
    });
    let start = Instant::now();
    let got = test_hub
        .searches
        .wait_timeout(77, Duration::from_millis(400));
    let elapsed = start.elapsed();
    let _ = producer.join();

    assert_eq!(got.map(|v| v.len()), Some(1));
    assert!(
        elapsed < Duration::from_millis(100),
        "expected immediate search wakeup, took {elapsed:?}"
    );
}

#[test]
fn wait_search_result_handles_precompleted_without_lost_wakeup() {
    let test_hub = BlazeHub::new();
    test_hub.searches.complete(88, vec![Lobby::new(NS)]);
    let start = Instant::now();
    let got = test_hub
        .searches
        .wait_timeout(88, Duration::from_millis(400));
    let elapsed = start.elapsed();

    assert_eq!(got.map(|v| v.len()), Some(1));
    assert!(
        elapsed < Duration::from_millis(50),
        "expected instant return for precompleted search, took {elapsed:?}"
    );
}

#[test]
fn wait_search_result_times_out_when_no_completion() {
    let test_hub = BlazeHub::new();
    let start = Instant::now();
    let got = test_hub
        .searches
        .wait_timeout(99, Duration::from_millis(30));
    let elapsed = start.elapsed();

    assert!(got.is_none());
    assert!(
        elapsed >= Duration::from_millis(20),
        "expected timeout wait, returned early in {elapsed:?}"
    );
}

#[test]
fn wait_join_result_wakes_immediately_and_avoids_lost_wakeup() {
    let test_hub = Arc::new(BlazeHub::new());
    let h = Arc::clone(&test_hub);
    let producer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5));
        h.complete_join("blaze-42".to_string(), JoinResult::Ok);
    });
    let start = Instant::now();
    let got = test_hub.wait_join_result("blaze-42", Duration::from_millis(500), || false);
    let elapsed = start.elapsed();
    let _ = producer.join();

    assert_eq!(got, Some(JoinResult::Ok));
    assert!(
        elapsed < Duration::from_millis(100),
        "expected immediate join wakeup, took {elapsed:?}"
    );

    // Pre-completed result returns immediately without waiting.
    test_hub.complete_join("blaze-43".to_string(), JoinResult::Full);
    let start = Instant::now();
    let pre = test_hub.wait_join_result("blaze-43", Duration::from_millis(500), || false);
    let pre_elapsed = start.elapsed();
    assert_eq!(pre, Some(JoinResult::Full));
    assert!(
        pre_elapsed < Duration::from_millis(50),
        "expected instant return for precompleted join, took {pre_elapsed:?}"
    );
}

#[test]
fn wait_join_result_wakes_promptly_when_already_joined_after_notify() {
    let test_hub = Arc::new(BlazeHub::new());
    let joined = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let h = Arc::clone(&test_hub);
    let j = Arc::clone(&joined);
    let producer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5));
        j.store(true, Ordering::Release);
        h.notify_join_waiters();
    });
    let start = Instant::now();
    let got = test_hub.wait_join_result("blaze-99", Duration::from_millis(500), || {
        joined.load(Ordering::Acquire)
    });
    let elapsed = start.elapsed();
    let _ = producer.join();

    assert_eq!(got, Some(JoinResult::Ok));
    assert!(
        elapsed < Duration::from_millis(100),
        "expected immediate early-exit wakeup, took {elapsed:?}"
    );
}

#[test]
fn bounded_results_empty_and_clear_reset_next_expire() {
    let mut results: BoundedResults<u64, u64> = BoundedResults::new();
    let base = Instant::now();
    assert_eq!(results.len(), 0);
    assert_eq!(results.next_expire, None);
    assert_eq!(results.remove(&1), None);

    results.insert(1, 10, base);
    assert_eq!(results.len(), 1);
    assert_eq!(results.next_expire, base.checked_add(STALE_RESULT_AGE));

    // Removing the last entry resets next_expire to None.
    assert_eq!(results.remove(&1), Some(10));
    assert_eq!(results.len(), 0);
    assert_eq!(results.next_expire, None);

    // Clear also resets next_expire to None.
    results.insert(2, 20, base);
    results.clear();
    assert_eq!(results.len(), 0);
    assert_eq!(results.next_expire, None);
}

#[test]
fn bounded_results_unexpired_fast_path_preserves_entries_and_min_expire() {
    let mut results: BoundedResults<u64, u64> = BoundedResults::new();
    let base = Instant::now();
    results.insert(1, 100, base);
    let first_exp = base.checked_add(STALE_RESULT_AGE);
    assert_eq!(results.next_expire, first_exp);

    // Insert slightly before expiry: fast path skips sweep and keeps oldest next_expire.
    let before = base + STALE_RESULT_AGE - Duration::from_millis(1);
    results.insert(2, 200, before);
    assert_eq!(results.len(), 2);
    assert!(results.contains_key(&1));
    assert!(results.contains_key(&2));
    assert_eq!(results.next_expire, first_exp);
}

#[test]
fn bounded_results_exact_boundary_expiry_sweeps_at_deadline() {
    let mut results: BoundedResults<u64, u64> = BoundedResults::new();
    let base = Instant::now();
    results.insert(1, 100, base);

    // At exactly ts + STALE_RESULT_AGE, entry 1 MUST expire and be evicted.
    let exact = base + STALE_RESULT_AGE;
    results.insert(2, 200, exact);

    assert_eq!(results.len(), 1);
    assert!(
        !results.contains_key(&1),
        "entry must expire at exact STALE_RESULT_AGE boundary"
    );
    assert!(results.contains_key(&2));
    assert_eq!(results.next_expire, exact.checked_add(STALE_RESULT_AGE));
}

#[test]
fn bounded_results_partial_expiry_advances_next_expire() {
    let mut results: BoundedResults<u64, u64> = BoundedResults::new();
    let base = Instant::now();
    let t1 = base;
    let t2 = base + Duration::from_secs(4);
    let t3 = base + Duration::from_secs(8);
    results.insert(1, 1, t1);
    results.insert(2, 2, t2);
    results.insert(3, 3, t3);
    assert_eq!(results.next_expire, t1.checked_add(STALE_RESULT_AGE));

    // At t1 + STALE_RESULT_AGE: only entry 1 expires; next_expire advances to t2 + STALE_RESULT_AGE.
    let at_t1_exp = t1 + STALE_RESULT_AGE;
    results.insert(4, 4, at_t1_exp);
    assert!(!results.contains_key(&1));
    assert!(results.contains_key(&2));
    assert!(results.contains_key(&3));
    assert!(results.contains_key(&4));
    assert_eq!(results.next_expire, t2.checked_add(STALE_RESULT_AGE));

    // Just before t2 + STALE_RESULT_AGE: entry 2 stays.
    let before_t2_exp = t2 + STALE_RESULT_AGE - Duration::from_millis(1);
    results.insert(5, 5, before_t2_exp);
    assert!(results.contains_key(&2));
    assert_eq!(results.next_expire, t2.checked_add(STALE_RESULT_AGE));

    // At t2 + STALE_RESULT_AGE: only entry 2 expires; next_expire advances to t3 + STALE_RESULT_AGE.
    let at_t2_exp = t2 + STALE_RESULT_AGE;
    results.insert(6, 6, at_t2_exp);
    assert!(!results.contains_key(&2));
    assert!(results.contains_key(&3));
    assert!(results.contains_key(&4));
    assert!(results.contains_key(&5));
    assert!(results.contains_key(&6));
    assert_eq!(results.next_expire, t3.checked_add(STALE_RESULT_AGE));
}

#[test]
fn insert_bounded_evicts_single_oldest_entry_preserving_newer_entries() {
    let mut results: BoundedResults<u64, u64> = BoundedResults::new();
    let base = Instant::now();
    for i in 0..MAX_PENDING_RESULTS as u64 {
        let ts = base + Duration::from_millis(i);
        results.insert(i, i, ts);
    }
    assert_eq!(results.len(), MAX_PENDING_RESULTS);

    // Inserting one more must evict only key 0 (oldest) and keep keys 1..MAX_PENDING_RESULTS.
    let newest_key = MAX_PENDING_RESULTS as u64;
    let newest_ts = base + Duration::from_millis(newest_key);
    results.insert(newest_key, newest_key, newest_ts);

    assert_eq!(results.len(), MAX_PENDING_RESULTS);
    assert!(!results.contains_key(&0), "oldest entry should be evicted");
    assert!(results.contains_key(&1), "second-oldest entry must remain");
    assert!(
        results.contains_key(&newest_key),
        "newest entry must be inserted"
    );
}

enum ReadStep {
    Data(VecDeque<u8>),
    WouldBlock,
}

struct ScriptedReader {
    steps: VecDeque<ReadStep>,
    max_chunk: usize,
}

impl Read for ScriptedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(front) = self.steps.front_mut() else {
            return Ok(0);
        };
        match front {
            ReadStep::WouldBlock => {
                self.steps.pop_front();
                Err(io::Error::from(io::ErrorKind::WouldBlock))
            }
            ReadStep::Data(bytes) => {
                let take = buf.len().min(self.max_chunk).min(bytes.len());
                for slot in buf.iter_mut().take(take) {
                    if let Some(b) = bytes.pop_front() {
                        *slot = b;
                    }
                }
                if bytes.is_empty() {
                    self.steps.pop_front();
                }
                Ok(take)
            }
        }
    }
}

fn test_frame(seq: u16, payload: Vec<u8>) -> FireFrame {
    FireFrame {
        component: COMP_UTIL,
        command: CMD_UTIL_PING,
        error: 0,
        msg_type: MsgType::Request,
        seq,
        payload,
    }
}

#[test]
fn buf_read_write_handles_back_to_back_and_jumbo_frames_to_eof() {
    let f1 = test_frame(1, b"hello".to_vec());
    let f2 = test_frame(2, vec![0xAB; u16::MAX as usize + 17]);
    let mut wire = f1.encode();
    wire.extend_from_slice(&f2.encode());
    let mut reader = BufReadWrite::new(ScriptedReader {
        steps: VecDeque::from([ReadStep::Data(wire.into())]),
        max_chunk: usize::MAX,
    });

    let got1 = FireFrame::read_from(&mut reader);
    let got2 = FireFrame::read_from(&mut reader);
    let eof = FireFrame::read_from(&mut reader);

    assert!(matches!(got1, Ok(Some(ref f)) if f == &f1));
    assert!(matches!(got2, Ok(Some(ref f)) if f == &f2));
    assert!(matches!(eof, Ok(None)));
}

#[test]
fn buf_read_write_handles_one_byte_chunks_and_would_block_between_frames() {
    let f1 = test_frame(10, b"first".to_vec());
    let f2 = test_frame(11, b"second".to_vec());
    let mut reader = BufReadWrite::new(ScriptedReader {
        steps: VecDeque::from([
            ReadStep::Data(f1.encode().into()),
            ReadStep::WouldBlock,
            ReadStep::Data(f2.encode().into()),
        ]),
        max_chunk: 1,
    });

    let got1 = FireFrame::read_from(&mut reader);
    let blocked = FireFrame::read_from(&mut reader);
    let got2 = FireFrame::read_from(&mut reader);
    let eof = FireFrame::read_from(&mut reader);

    assert!(matches!(got1, Ok(Some(ref f)) if f == &f1));
    assert!(matches!(
        blocked,
        Err(ref e) if e.kind() == io::ErrorKind::WouldBlock
    ));
    assert!(matches!(got2, Ok(Some(ref f)) if f == &f2));
    assert!(matches!(eof, Ok(None)));
}

#[test]
fn apply_host_promotion_updates_host_uid_and_net_info() {
    let gid = 777_777i64;
    let initial_net = state::NetInfo {
        ext_ip: 0x0A00_0001,
        ext_port: 3659,
        int_ip: 0x0A00_0001,
        int_port: 3659,
    };
    let promoted_net = state::NetInfo {
        ext_ip: 0x0A00_0002,
        ext_port: 4000,
        int_ip: 0x0A00_0002,
        int_port: 4000,
    };
    {
        let mut games = hub().games.lock();
        games.insert(
            gid,
            state::LocalGame {
                gid,
                lobby_id: format!("blaze-{gid}"),
                name: "promo-test".to_string(),
                state: state::GAME_STATE_PRE_GAME,
                settings: 0,
                max_players: 4,
                attrs: std::collections::BTreeMap::new(),
                host_uid: 100,
                host_net: initial_net,
            },
        );
    }

    struct GameCleanup(i64);
    impl Drop for GameCleanup {
        fn drop(&mut self) {
            hub().games.lock().remove(&self.0);
        }
    }
    let _cleanup = GameCleanup(gid);

    assert!(apply_host_promotion(gid, 200, promoted_net.clone()));
    assert!(!apply_host_promotion(777_778, 200, promoted_net.clone()));

    let updated = hub().games.lock().remove(&gid).expect("game present");
    assert_eq!(updated.host_uid, 200);
    assert_eq!(updated.host_net.ext_ip, promoted_net.ext_ip);
    assert_eq!(updated.host_net.ext_port, promoted_net.ext_port);
    assert_eq!(updated.host_net.int_ip, promoted_net.int_ip);
    assert_eq!(updated.host_net.int_port, promoted_net.int_port);
}
