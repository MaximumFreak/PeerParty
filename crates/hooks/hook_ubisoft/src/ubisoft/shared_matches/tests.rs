use super::*;

#[test]
fn a_player_on_another_pc_has_its_virtual_address_on_the_virtual_lan() {
    let peer = PeerId([7; 16]);
    let stand_in = Ipv4Addr::new(198, 18, 62, 238);
    assert_eq!(shown_ip(peer, stand_in, false), stand_in);
    let on = shown_ip(peer, stand_in, true);
    assert!(peerparty_core::fwd::is_vlan_ip(on), "{on}");
    assert_eq!(on, peerparty_core::redact::vlan_ip(&peer.0));
}
