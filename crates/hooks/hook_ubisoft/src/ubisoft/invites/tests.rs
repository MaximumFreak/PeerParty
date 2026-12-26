use super::*;

const MATCH: [u8; 8] = [0xfa, 0xd3, 0xf6, 0x07, 0x52, 0xc5, 0x21, 0x8f];

/// Leaves a message for the game, as an invite does.
pub(in super::super) fn leave(sender: u32) {
    WAITING.lock().push_back(write(sender, "Someone", MATCH));
}

/// The game's own invite is 103 bytes when it does not name the sender: the layout is its.
#[test]
fn a_message_is_laid_out_as_the_game_lays_it_out() {
    let sent = write(1234, "", MATCH);
    assert_eq!(sent.len(), 103);
    assert_eq!(read(&sent), Some((local_pid(), MATCH)));
    let mut r = DdlReader::new(&sent);
    r.read_string();
    assert_eq!(r.read_u32(), Some(sent.len() as u32 - 14 - 4));
    assert_eq!(r.read_u32(), Some(sent.len() as u32 - 14 - 8));
}

#[test]
fn other_messages_are_not_invites() {
    let sent = write(1234, "Someone", MATCH);
    for cut in 0..sent.len() {
        assert_eq!(read(&sent[..cut]), None, "cut at {cut}");
    }
    let mut w = DdlWriter::new();
    w.write_string("BinaryMessage");
    let mut other = w.into_bytes();
    other.extend(&sent[14..]);
    assert_eq!(read(&other), None);
}
