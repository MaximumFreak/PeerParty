use super::*;

#[test]
fn sign_for_saturates_at_max_term_and_keeps_claim_valid() {
    let secret = crate::lobby::new_lobby_secret();
    let old_owner = PeerId([1; 16]);
    let new_owner = PeerId([2; 16]);
    let mut lobby = Lobby::new("test.lobby");
    lobby.id = "lobby-max-term".into();
    lobby.owner = old_owner;
    lobby.claim = crate::lobby::Claim::make(&secret, &lobby.id, old_owner, u64::MAX);

    let mut held = Held::new(lobby.clone(), Role::Joined);
    held.take_secret(&secret);
    assert!(held.secret.is_some());

    // Saturates instead of overflowing or wrapping to 0 on host migration.
    held.sign_for(new_owner);
    assert_eq!(held.lobby.claim.term, u64::MAX);
    assert!(held.lobby.claim.holds(&lobby.id, new_owner));

    // Another member still accepts the migrated owner's snapshot (`term >= have.term`).
    let peer_view = Held::new(lobby, Role::Joined);
    let mut migrated = held.lobby.clone();
    migrated.owner = new_owner;
    assert!(peer_view.speaks_for(&migrated));
}
