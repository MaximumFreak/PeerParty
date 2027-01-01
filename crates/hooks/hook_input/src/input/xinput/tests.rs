use super::*;

#[test]
fn note_own_hid_read_does_not_overwrite_slot_zero_when_full() {
    let _turn = crate::overlay::test_turn();
    let saved: Vec<u64> = STATE
        .own_hid_read
        .iter()
        .map(|s| s.swap(0, Ordering::Relaxed))
        .collect();
    let cap = STATE.own_hid_read.len();
    for i in 1..=cap {
        note_own_hid_read(i as u64);
    }
    assert_eq!(primary_own_hid_read(), 1);
    for i in 1..=cap {
        assert!(own_hid_read(i as u64));
    }

    // Duplicate key is ignored; overflow key must not clobber slot 0 or any existing slot.
    note_own_hid_read(1);
    note_own_hid_read((cap + 1) as u64);
    assert_eq!(primary_own_hid_read(), 1);
    assert!(!own_hid_read((cap + 1) as u64));
    for i in 1..=cap {
        assert!(own_hid_read(i as u64));
    }

    for (slot, val) in STATE.own_hid_read.iter().zip(saved) {
        slot.store(val, Ordering::Relaxed);
    }
}
