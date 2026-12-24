use super::*;

#[test]
fn a_player_added_to_a_match_is_told_three_times() {
    let mut t = Telling::default();
    let start = Instant::now();
    let after = |ms| start + Duration::from_millis(ms);
    assert_eq!(t.due(start), None);
    t.see(start, &BTreeMap::from([(42, 1234)]));
    assert_eq!(t.due(start), Some((42, 1234)));
    assert_eq!(t.due(after(300)), None);
    t.see(after(300), &BTreeMap::from([(42, 1234)]));
    assert_eq!(t.due(after(400)), Some((42, 1234)));
    assert_eq!(t.due(after(1500)), Some((42, 1234)));
    assert_eq!(t.due(after(60_000)), None, "no more");

    // Out of it, then added again.
    t.see(after(60_000), &BTreeMap::new());
    t.see(after(61_000), &BTreeMap::from([(42, 1234)]));
    assert_eq!(t.due(after(61_000)), Some((42, 1234)));
}

/// The fields as the game reads them: four numbers, a text, a number.
#[test]
fn the_event_names_the_player_and_the_match() {
    let request = rmc::parse_rmc_request(&event(9, 1234, 5678, 42)).expect("a request");
    assert_eq!(
        (request.protocol_id, request.method_id, request.call_id),
        (0x0E, 1, 9)
    );
    let mut r = DdlReader::new(&request.params);
    let numbers = [r.read_u32(), r.read_u32(), r.read_u32(), r.read_u32()];
    assert_eq!(numbers, [1234, 7003, 5678, 42].map(Some));
    assert_eq!(
        (r.read_string(), r.read_u32()),
        (Some(String::new()), Some(0))
    );
}
