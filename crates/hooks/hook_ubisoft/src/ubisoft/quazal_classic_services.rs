//! What the first Quazal games ask the Secure server once logged in: the player's account,
//! privileges, language and friends. A game that gets an error to these takes its servers for
//! unavailable. The later games ask other protocols for the same (`quazal_rmc.rs`).

use super::super::super::invites;
use super::*;

const PROTO_UBI_ACCOUNT_CLASSIC: u16 = 0x1D;
const PROTO_PRIVILEGES_CLASSIC: u16 = 0x23;
const PROTO_TRACKING_CLASSIC: u16 = 0x24;
const PROTO_LOCALIZATION: u16 = 0x27;
const PROTO_USER_STORAGE: u16 = 0x35;
const PROTO_UPLAY_WIN: u16 = 0x78;
/// A game's own, for its ladders.
const PROTO_LADDER: u16 = 0x6B;
/// Overlord's core: Ubisoft's own layer over Quazal, from 5000 up.
const PROTO_OVERLORD_CORE: u16 = 5003;
const PROTO_OVERLORD_NEWS: u16 = 5002;
const PROTO_OVERLORD_CHALLENGE: u16 = 5007;
/// What the servers say of themselves. A game that finds another stage than the live one logs
/// out and starts over; for any setting left out it keeps its own default.
const OVERLORD_SETTINGS: [(&str, u64); 1] = [("VER_SERVER_STAGE", 10)];
/// The byte that says a variant is a 64-bit integer, 1.
const VARIANT_INTEGER: bool = true;

/// The privilege to play online; the others are paid or earned content, never given.
const PLAY_ONLINE: u32 = 1;
/// The byte of a friend, 1.
const RELATION_FRIEND: bool = true;
/// 1 January 2000, as Quazal packs a date.
const BIRTH: u64 = (2000 << 26) | (1 << 22) | (1 << 17);

/// The result of a request these games make their own way; `None` for any other.
pub(super) fn answer(req: &RmcRequest) -> Option<Vec<u8>> {
    let mut w = DdlWriter::new();
    match (req.protocol_id, req.method_id) {
        // GetAccount: the account, then whether there is one.
        (PROTO_UBI_ACCOUNT_CLASSIC, 3) => {
            write_account(&mut w);
            w.write_bool(true);
        }
        // The servers' time, which a game that gets an error asks for again at once.
        (PROTO_LADDER, 1) if req.params.is_empty() => {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
            w.write_u32(now.as_secs() as u32);
        }
        // GetPrivileges: a map, by id.
        (PROTO_PRIVILEGES_CLASSIC, 1) => {
            w.write_u32(1);
            w.write_u32(PLAY_ONLINE);
            w.write_u32(PLAY_ONLINE);
            w.write_string("Allow to play online");
        }
        // SendTag, and SetLocaleCode: nothing to say.
        (PROTO_TRACKING_CLASSIC, 1) | (PROTO_LOCALIZATION, 2) => {}
        // GetConfiguration: the statistics to send, none. And Uplay's rewards and actions.
        (PROTO_TRACKING_CLASSIC, 4) | (PROTO_UPLAY_WIN, 5 | 7) => w.write_u32(0),
        // GetSettings: a map of text to variant.
        (PROTO_OVERLORD_CORE, 1) => {
            w.write_u32(OVERLORD_SETTINGS.len() as u32);
            for (name, value) in OVERLORD_SETTINGS {
                w.write_string(name);
                w.write_bool(VARIANT_INTEGER);
                w.write_u32(value as u32);
                w.write_u32((value >> 32) as u32);
            }
        }
        // SearchContents, the count of news and the challenges: lists, all empty. A game that
        // finds no newer data on the servers plays with its own; an error stops it.
        (PROTO_USER_STORAGE | PROTO_OVERLORD_NEWS | PROTO_OVERLORD_CHALLENGE, 1) => w.write_u32(0),
        // GetRelationships: how many in all, then the list.
        (PROTO_FRIENDS, 13) => {
            let peers = crate::net::lan_if_started()
                .map(|l| l.peers())
                .unwrap_or_default();
            w.write_u32(peers.len() as u32);
            w.write_u32(peers.len() as u32);
            for (peer, name) in peers {
                w.write_u32(pid_from_peer(peer));
                w.write_string(&name);
                w.write_bool(RELATION_FRIEND);
                w.write_u32(0); // details
                w.write_bool(true); // online
            }
        }
        // DeliverMessage: an invite.
        (invites::PROTO_MESSAGE_DELIVERY, invites::DELIVER_MESSAGE) => {
            invites::send(&req.params)?;
        }
        _ => return None,
    }
    Some(w.into_bytes())
}

fn write_account(w: &mut DdlWriter) {
    w.write_string(&local_profile_uuid());
    w.write_string(&local_player_name());
    w.write_string(""); // password
    w.write_u32(2); // status: active
    w.write_bool(false); // information missing
    w.write_bool(false); // recovering the password
    w.write_bool(false); // being closed
    w.write_string(""); // e-mail
    w.write_u32(BIRTH as u32);
    w.write_u32((BIRTH >> 32) as u32);
    w.write_u32(0); // gender
    w.write_string(""); // country
    w.write_bool(false); // e-mails from Ubisoft
    w.write_bool(false); // and from others
    w.write_string(""); // first name
    w.write_string(""); // last name
    w.write_string("en");
    w.write_u32(0); // the accounts linked to it
}
