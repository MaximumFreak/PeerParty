//! XMPP stanza handlers, MUC presence/message bridging, and LAN peer presence sync.

use std::collections::HashSet;
use std::fmt::Write;

use peerparty_core::PeerId;

use crate::log;

use super::xml::{
    MAX_STANZA_LEN, extract_attr, extract_element_text, is_valid_single_stanza,
    parse_sasl_plain_user, rewrite_from_and_to, root_tag_name, sanitize_jid_node,
    sanitize_jid_resource, stamp_from, xml_escape,
};
use super::{
    MAX_ROOMS, SessionState, Stage, XMPP_DOMAIN, XMPP_HANGOUTS_DOMAIN, XMPP_SOCKET, account,
    peer_bare_jid, peer_full_jid,
};

pub(super) enum Action {
    Reply(String),
    StartTls,
    Close,
}

pub(super) fn handle_stanza(state: &mut SessionState, xml: &str) -> Action {
    let tag = root_tag_name(xml);
    match tag {
        "starttls" => Action::StartTls,
        "auth" => {
            if let Some(user) = parse_sasl_plain_user(xml)
                && !user.is_empty()
                && user.len() <= 128
            {
                let sanitized = sanitize_jid_node(&user);
                if !sanitized.is_empty() {
                    state.authed_user = sanitized;
                    state.bare_jid = format!("{}@{XMPP_DOMAIN}", state.authed_user);
                    state.full_jid = format!("{}/peerparty", state.bare_jid);
                }
            }
            state.stage = Stage::Authed;
            log!(
                "shift xmpp: SASL PLAIN authenticated user={}",
                state.authed_user
            );
            Action::Reply("<success xmlns='urn:ietf:params:xml:ns:xmpp-sasl'/>".into())
        }
        "iq" => Action::Reply(handle_iq(state, xml)),
        "presence" => Action::Reply(handle_presence(state, xml)),
        "message" => Action::Reply(handle_message(state, xml)),
        "close" => Action::Close,
        _ => Action::Reply(String::new()),
    }
}

fn has_bind_ns(xml: &str) -> bool {
    let mut rest = xml;
    while let Some(idx) = rest.find("<bind") {
        let Some(after) = rest.get(idx + 5..) else {
            break;
        };
        let next = after.as_bytes().first().copied();
        if matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')) {
            let end = after.find('>').unwrap_or(after.len());
            let tag = after.get(..end).unwrap_or(after);
            if tag.contains("xmlns='urn:ietf:params:xml:ns:xmpp-bind'")
                || tag.contains("xmlns=\"urn:ietf:params:xml:ns:xmpp-bind\"")
            {
                return true;
            }
        }
        rest = after;
    }
    false
}

fn handle_iq(state: &mut SessionState, xml: &str) -> String {
    let id = xml_escape(&extract_attr(xml, "id").unwrap_or_else(|| "pp-iq".into()));
    let iq_type = extract_attr(xml, "type").unwrap_or_default();

    if iq_type.eq_ignore_ascii_case("result") || iq_type.eq_ignore_ascii_case("error") {
        return String::new();
    }

    if has_bind_ns(xml) {
        let resource = extract_element_text(xml, "resource")
            .map(|r| sanitize_jid_resource(&r))
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "peerparty".into());
        state.full_jid = format!("{}/{resource}", state.bare_jid);
        state.stage = Stage::Bound;
        log!("shift xmpp: bound jid={}", state.full_jid);
        return format!(
            "<iq type='result' id='{id}'>\
             <bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'>\
             <jid>{}</jid>\
             </bind></iq>",
            xml_escape(&state.full_jid)
        );
    }

    if xml.contains("urn:ietf:params:xml:ns:xmpp-session") {
        return format!("<iq type='result' id='{id}'/>");
    }

    if xml.contains("urn:xmpp:ping") {
        return format!(
            "<iq type='result' id='{id}' from='{XMPP_DOMAIN}' to='{}'/>",
            xml_escape(&state.full_jid)
        );
    }

    if xml.contains("jabber:iq:roster") {
        let mut items = String::new();
        if let Some(lan) = crate::host::net::lan() {
            for (peer, name) in lan.peers().into_iter().take(64) {
                if !lan.knows(peer) {
                    continue;
                }
                let jid = peer_bare_jid(peer);
                push_roster_item(&mut items, &jid, &name);
            }
        }
        return format!(
            "<iq type='result' id='{id}' to='{}'>\
             <query xmlns='jabber:iq:roster'>{items}</query></iq>",
            xml_escape(&state.full_jid)
        );
    }

    // Acknowledge MUC owner / disco / pubsub / custom IQ queries so the client never stalls.
    let from_attr = extract_attr(xml, "to")
        .map(|t| format!(" from='{}'", xml_escape(&t)))
        .unwrap_or_else(|| format!(" from='{XMPP_DOMAIN}'"));
    format!(
        "<iq type='result' id='{id}'{from_attr} to='{}'/>",
        xml_escape(&state.full_jid)
    )
}

pub(super) fn push_roster_item(items: &mut String, jid: &str, name: &str) {
    let ejid = xml_escape(jid);
    let ename = xml_escape(name);
    items.reserve(41 + ejid.len() + ename.len());
    items.push_str("<item jid='");
    items.push_str(&ejid);
    items.push_str("' name='");
    items.push_str(&ename);
    items.push_str("' subscription='both'/>");
}

pub(super) fn is_hangouts_jid(to: &str) -> bool {
    const NEEDLE_LEN: usize = 1 + XMPP_HANGOUTS_DOMAIN.len();
    let domain = XMPP_HANGOUTS_DOMAIN.as_bytes();
    to.as_bytes()
        .windows(NEEDLE_LEN)
        .any(|w| matches!(w.split_first(), Some((b'@', rest)) if rest.eq_ignore_ascii_case(domain)))
}

fn handle_presence(state: &mut SessionState, xml: &str) -> String {
    let to = extract_attr(xml, "to").unwrap_or_default();
    let ptype = extract_attr(xml, "type").unwrap_or_default();

    // MUC / hangout room presence (`room@hangouts.chat.services.gearboxsoftware.com/nick`).
    if is_hangouts_jid(&to) {
        return handle_muc_presence(state, &to, &ptype, xml);
    }

    // General user presence update.
    if ptype.eq_ignore_ascii_case("probe") {
        // Answer presence probes for known LAN peers immediately.
        if let Some(peer) = resolve_peer_by_jid(&to) {
            return format!(
                "<presence from='{}' to='{}'/>",
                xml_escape(&peer_full_jid(peer)),
                xml_escape(&state.full_jid)
            );
        }
        return String::new();
    }

    // Relay our presence stanza to all known LAN peers and remember it for peers who join later.
    let outgoing = stamp_from(xml, &state.full_jid);
    if ptype.eq_ignore_ascii_case("unavailable") {
        state.last_presence = None;
    } else {
        state.last_presence = Some(outgoing.clone());
    }
    broadcast_to_lan(outgoing.as_bytes());

    // Echo available presence back to the sender preserving `id="..."` and stamping the
    // bare JID in `from` so Bifrost's presence-response matcher recognises the ACK and
    // marks messaging as initialized.
    let mut reply = String::new();
    if !ptype.eq_ignore_ascii_case("unavailable") {
        reply.push_str(&rewrite_from_and_to(xml, &state.bare_jid, &state.full_jid));
    }
    if !state.initial_presence_sent {
        state.initial_presence_sent = true;
        if let Some(lan) = crate::host::net::lan() {
            reply.push_str(&sync_peer_presence(state, lan));
        }
    }
    reply
}

fn handle_muc_presence(state: &mut SessionState, to: &str, ptype: &str, xml: &str) -> String {
    let (room_jid, nick) = match to.split_once('/') {
        Some((r, n)) if !n.is_empty() => (r.to_string(), n.to_string()),
        _ => (to.to_string(), state.authed_user.clone()),
    };
    let room_key = room_jid.to_ascii_lowercase();

    if ptype.eq_ignore_ascii_case("unavailable") {
        state.rooms.remove(&room_key);
        let leave = format!(
            "<presence type='unavailable' from='{}/{}' to='{}'>\
             <x xmlns='http://jabber.org/protocol/muc#user'>\
             <item affiliation='none' role='none' jid='{}'/>\
             <status code='110'/>\
             </x></presence>",
            xml_escape(&room_jid),
            xml_escape(&nick),
            xml_escape(&state.full_jid),
            xml_escape(&state.full_jid)
        );
        broadcast_to_lan(stamp_from(xml, &state.full_jid).as_bytes());
        return leave;
    }

    if state.rooms.len() < MAX_ROOMS || state.rooms.contains_key(&room_key) {
        state.rooms.insert(room_key, nick.clone());
    }

    // Notify peers over LAN about our room join.
    broadcast_to_lan(stamp_from(xml, &state.full_jid).as_bytes());

    // Build occupant list (peers in matching LAN lobby if any, plus self with status 110).
    let mut out = String::new();
    let room_node = room_jid.split('@').next().unwrap_or_default();
    if let Some(lan) = crate::host::net::lan()
        && let Some(lobby) = lan.lobby(room_node)
    {
        for m in lobby.members.iter().take(16) {
            if m.id == lan.me() {
                continue;
            }
            let peer_nick = format!("shift_{}", account::shift_id_str(m.id));
            let pjid = peer_full_jid(m.id);
            let _ = write!(
                out,
                "<presence from='{}/{}' to='{}'>\
                 <x xmlns='http://jabber.org/protocol/muc#user'>\
                 <item affiliation='member' role='participant' jid='{}'/>\
                 </x></presence>",
                xml_escape(&room_jid),
                xml_escape(&peer_nick),
                xml_escape(&state.full_jid),
                xml_escape(&pjid)
            );
        }
    }
    let _ = write!(
        out,
        "<presence from='{}/{}' to='{}'>\
         <x xmlns='http://jabber.org/protocol/muc#user'>\
         <item affiliation='owner' role='moderator' jid='{}'/>\
         <status code='110'/>\
         </x></presence>",
        xml_escape(&room_jid),
        xml_escape(&nick),
        xml_escape(&state.full_jid),
        xml_escape(&state.full_jid)
    );
    out
}

fn handle_message(state: &mut SessionState, xml: &str) -> String {
    let to = extract_attr(xml, "to").unwrap_or_default();
    let mtype = extract_attr(xml, "type").unwrap_or_default();
    let outgoing = stamp_from(xml, &state.full_jid);

    // MUC room groupchat message -> broadcast to LAN peers and echo back to sender.
    if is_hangouts_jid(&to) {
        broadcast_to_lan(outgoing.as_bytes());
        if mtype.eq_ignore_ascii_case("groupchat") {
            let room_bare = to.split('/').next().unwrap_or(&to);
            let room_key = room_bare.to_ascii_lowercase();
            let nick = state
                .rooms
                .get(&room_key)
                .map(String::as_str)
                .unwrap_or(&state.authed_user);
            let from_room = format!("{room_bare}/{nick}");
            return rewrite_from_and_to(xml, &from_room, &state.full_jid);
        }
        return String::new();
    }

    // Direct message / invite / WebRTC ICE signaling (`icedata`, `p2pevent`) to a peer JID.
    if let Some(peer) = resolve_peer_by_jid(&to) {
        if let Some(lan) = crate::host::net::lan() {
            lan.accept(peer, XMPP_SOCKET);
            let _ = lan.send(
                peer,
                XMPP_SOCKET,
                0,
                outgoing.as_bytes(),
                peerparty_core::SendOpts::RELIABLE,
            );
        }
    } else if !to.is_empty() {
        log!("shift xmpp: dropping direct message to unresolved peer jid");
    }
    String::new()
}

fn broadcast_to_lan(payload: &[u8]) {
    if payload.len() > MAX_STANZA_LEN {
        return;
    }
    let Some(lan) = crate::host::net::lan() else {
        return;
    };
    for (peer, _) in lan.peers().into_iter().take(64) {
        if lan.knows(peer) {
            lan.accept(peer, XMPP_SOCKET);
            let _ = lan.send(
                peer,
                XMPP_SOCKET,
                0,
                payload,
                peerparty_core::SendOpts::RELIABLE,
            );
        }
    }
}

pub(super) fn format_incoming_lan_stanza(
    state: &SessionState,
    sender: PeerId,
    data: &[u8],
) -> Option<String> {
    let text = std::str::from_utf8(data).ok()?.trim();
    let tag = root_tag_name(text);
    if tag != "message" && tag != "presence" {
        return None;
    }
    // Check that the stanza is structurally well-formed and bounded in depth.
    if !is_valid_single_stanza(text) {
        return None;
    }
    let sender_jid = peer_full_jid(sender);
    let to = extract_attr(text, "to").unwrap_or_default();

    // MUC presence/groupchat from a peer in a room we've joined: rewrite `from` to `room/peer_nick`.
    if is_hangouts_jid(&to) {
        let room_bare = to.split('/').next().unwrap_or(&to);
        if !state.rooms.contains_key(&room_bare.to_ascii_lowercase()) {
            return None;
        }
        let peer_nick = format!("shift_{}", account::shift_id_str(sender));
        let room_from = format!("{room_bare}/{peer_nick}");
        if tag == "presence" {
            let ptype = extract_attr(text, "type").unwrap_or_default();
            if ptype.eq_ignore_ascii_case("unavailable") {
                return Some(format!(
                    "<presence type='unavailable' from='{}' to='{}'>\
                     <x xmlns='http://jabber.org/protocol/muc#user'>\
                     <item affiliation='none' role='none' jid='{}'/>\
                     </x></presence>",
                    xml_escape(&room_from),
                    xml_escape(&state.full_jid),
                    xml_escape(&sender_jid)
                ));
            }
            return Some(format!(
                "<presence from='{}' to='{}'>\
                 <x xmlns='http://jabber.org/protocol/muc#user'>\
                 <item affiliation='member' role='participant' jid='{}'/>\
                 </x></presence>",
                xml_escape(&room_from),
                xml_escape(&state.full_jid),
                xml_escape(&sender_jid)
            ));
        }
        return Some(rewrite_from_and_to(text, &room_from, &state.full_jid));
    }

    // Direct stanza: deliver only if addressed to us (or general presence without `to`).
    if !to.is_empty() {
        let to_bare = to.split('/').next().unwrap_or(&to);
        if !to_bare.eq_ignore_ascii_case(&state.bare_jid) {
            return None;
        }
    }
    Some(rewrite_from_and_to(text, &sender_jid, &state.full_jid))
}

pub(super) fn sync_peer_presence(state: &mut SessionState, lan: &peerparty_core::Lan) -> String {
    let mut current = HashSet::new();
    for (peer, _) in lan.peers().into_iter().take(64) {
        if lan.knows(peer) {
            current.insert(peer);
        }
    }
    let mut out = String::new();
    for &peer in &current {
        if !state.known_online.contains(&peer) {
            // Open the `shift:xmpp` LAN channel proactively so incoming and outgoing
            // stanzas (presence, invites, MUC, ICE signaling) flow immediately.
            lan.accept(peer, XMPP_SOCKET);
            let _ = write!(
                out,
                "<presence from='{}' to='{}'/>",
                xml_escape(&peer_full_jid(peer)),
                xml_escape(&state.full_jid)
            );
            if let Some(ref own) = state.last_presence {
                let _ = lan.send(
                    peer,
                    XMPP_SOCKET,
                    0,
                    own.as_bytes(),
                    peerparty_core::SendOpts::RELIABLE,
                );
            }
        }
    }
    for &peer in &state.known_online {
        if !current.contains(&peer) {
            let _ = write!(
                out,
                "<presence type='unavailable' from='{}' to='{}'/>",
                xml_escape(&peer_full_jid(peer)),
                xml_escape(&state.full_jid)
            );
        }
    }
    state.known_online = current;
    out
}

fn resolve_peer_by_jid(jid: &str) -> Option<PeerId> {
    let node = jid.split('@').next()?.trim();
    let shift_id = node.strip_prefix("shift_").unwrap_or(node);
    let lan = crate::host::net::lan()?;
    lan.peers()
        .into_iter()
        .find(|(p, _)| lan.knows(*p) && account::shift_id_str(*p) == shift_id)
        .map(|(p, _)| p)
}
