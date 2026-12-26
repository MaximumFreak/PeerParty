use super::*;

fn described(id: Id) -> Session {
    Session {
        address: [9; ADDRESS_LEN],
        id,
        key: [7; 16],
        rest: vec![Value::Number(7, 2)],
    }
}

/// What an invite carries: all but the host's addresses.
#[test]
fn an_invite_carries_the_match_without_its_addresses() {
    let given = create(&described([0; 8]).result()).expect("a match");
    let id: Id = given[0].blob().unwrap().try_into().unwrap();
    let text = share(id).expect("this copy's match");
    let from = PeerId([3; 16]);
    assert_eq!(keep(from, &text), Some(id));
    let kept = INVITED.lock().iter().find(|(_, s)| s.id == id).cloned();
    let (who, session) = kept.expect("kept");
    assert_eq!(who, from);
    assert_eq!(session.key[..], *given[1].blob().unwrap());
    assert_eq!(session.address[..4], [0; 4], "the host's address");
    delete(&given[..1]);
    assert_eq!(share(id), None, "a match that is over");
}

#[test]
fn only_a_match_is_kept_and_only_so_many() {
    let from = PeerId([4; 16]);
    for text in ["", "hello", "19=00", "19=zz 19=00 19=00"] {
        assert_eq!(keep(from, text), None, "{text}");
    }
    for n in 0..=MAX_KEPT as u8 + 4 {
        assert!(keep(from, &described([n; 8]).encode()).is_some());
    }
    assert!(INVITED.lock().len() <= MAX_KEPT);
}
