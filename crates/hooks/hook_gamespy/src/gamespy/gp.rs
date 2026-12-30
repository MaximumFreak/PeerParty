//! GameSpy Presence & Messaging (`gpcm` TCP 29900), Profile Search (`gpsp` TCP 29901),
//! and GameStats (`gstats` TCP 29920) local LAN stand-ins.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::time::Duration;

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use super::crypto::{self, KvBuilder};

/// Standard GameSpy Presence & Messaging (`gpcm`) TCP port.
pub(crate) const GPCM_PORT_DEFAULT: u16 = 29900;
/// Standard GameSpy Profile Search (`gpsp`) TCP port.
pub(crate) const GPSP_PORT_DEFAULT: u16 = 29901;
/// Standard GameSpy GameStats (`gstats`) TCP port.
pub(crate) const GSTATS_PORT_DEFAULT: u16 = 29920;

const MAX_BUF_LEN: usize = 16 * 1024;
const MAX_PROFILES: usize = 256;
const MAX_STATS_ENTRIES: usize = 256;
const MAX_BUDDY_INBOX: usize = 64;
const MAX_BUDDY_MSG_LEN: usize = 4096;

static GPCM_PORT: AtomicU16 = AtomicU16::new(GPCM_PORT_DEFAULT);
static GPSP_PORT: AtomicU16 = AtomicU16::new(GPSP_PORT_DEFAULT);
static GSTATS_PORT: AtomicU16 = AtomicU16::new(GSTATS_PORT_DEFAULT);
static NEXT_SESSKEY: AtomicU32 = AtomicU32::new(100_000_000);

#[derive(Clone, Debug)]
pub(crate) struct ProfileRecord {
    pub userid: u32,
    pub profileid: u32,
    pub nick: String,
    pub uniquenick: String,
    pub email: String,
    pub password: String,
    pub firstname: String,
    pub lastname: String,
    pub zipcode: String,
    pub countrycode: String,
    pub status: u32,
    pub statstring: String,
    pub locstring: String,
}

impl ProfileRecord {
    fn for_nick(nick: &str, userid: u32, profileid: u32) -> Self {
        let clean = if nick.trim().is_empty() {
            format!("Player{profileid}")
        } else {
            nick.trim().to_string()
        };
        Self {
            userid,
            profileid,
            email: format!("{clean}@lan.peerparty"),
            uniquenick: clean.clone(),
            nick: clean,
            password: String::new(),
            firstname: String::new(),
            lastname: String::new(),
            zipcode: String::new(),
            countrycode: "US".to_string(),
            status: 1,
            statstring: "Online".to_string(),
            locstring: String::new(),
        }
    }
}

struct GpStore {
    profiles: HashMap<u32, ProfileRecord>,
    profile_order: VecDeque<u32>,
    by_nick: HashMap<String, u32>,
    buddies: HashMap<u32, Vec<u32>>,
    /// In-memory GameStats persistent profile data keyed by `(profileid, lid)`.
    stats_pd: HashMap<(u32, u32), Vec<u8>>,
    stats_pd_order: VecDeque<(u32, u32)>,
    buddy_seq: u64,
    buddy_inbox: VecDeque<(u64, u32, String)>,
}

use peerparty_hook_rt::util::baas::contains_ascii_ci;

impl GpStore {
    fn new() -> Self {
        Self {
            profiles: HashMap::new(),
            profile_order: VecDeque::new(),
            by_nick: HashMap::new(),
            buddies: HashMap::new(),
            stats_pd: HashMap::new(),
            stats_pd_order: VecDeque::new(),
            buddy_seq: 0,
            buddy_inbox: VecDeque::new(),
        }
    }

    fn upsert_profile(&mut self, mut rec: ProfileRecord) -> ProfileRecord {
        let is_new = !self.profiles.contains_key(&rec.profileid);
        if self.profiles.len() >= MAX_PROFILES
            && is_new
            && let Some(evict_id) = self.profile_order.pop_front()
            && let Some(mut old) = self.profiles.remove(&evict_id)
        {
            old.uniquenick.make_ascii_lowercase();
            if self.by_nick.get(&old.uniquenick).copied() == Some(evict_id) {
                self.by_nick.remove(&old.uniquenick);
            }
            self.buddies.remove(&evict_id);
        }
        if is_new {
            self.profile_order.push_back(rec.profileid);
        }
        let new_key = rec.uniquenick.to_ascii_lowercase();
        if let Some(existing) = self.profiles.get(&rec.profileid) {
            let old_key = existing.uniquenick.to_ascii_lowercase();
            if old_key != new_key && self.by_nick.get(&old_key).copied() == Some(rec.profileid) {
                self.by_nick.remove(&old_key);
            }
            if rec.password.is_empty() && !existing.password.is_empty() {
                rec.password = existing.password.clone();
            }
        }
        self.by_nick.insert(new_key, rec.profileid);
        self.profiles.insert(rec.profileid, rec.clone());
        rec
    }

    fn get_or_create_for_nick(&mut self, nick: &str) -> ProfileRecord {
        let key = nick.trim().to_ascii_lowercase();
        if let Some(&pid) = self.by_nick.get(&key)
            && let Some(rec) = self.profiles.get(&pid)
        {
            return rec.clone();
        }
        let pid = if key.is_empty() {
            local_profile_id()
        } else {
            profile_id_from_str(&key)
        };
        let rec = ProfileRecord::for_nick(nick, pid, pid);
        self.upsert_profile(rec)
    }

    fn find_by_id(&self, pid: u32) -> Option<ProfileRecord> {
        self.profiles.get(&pid).cloned()
    }

    fn search(&self, nick: &str, uniquenick: &str, email: &str) -> Vec<ProfileRecord> {
        let mut out = Vec::new();
        for rec in self.profiles.values() {
            if contains_ascii_ci(&rec.nick, nick)
                && contains_ascii_ci(&rec.uniquenick, uniquenick)
                && contains_ascii_ci(&rec.email, email)
            {
                out.push(rec.clone());
                if out.len() >= 32 {
                    break;
                }
            }
        }
        out
    }
}

fn store() -> &'static Mutex<GpStore> {
    static STORE: OnceLock<Mutex<GpStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new("gamespy.gp.store", GpStore::new()))
}

/// Derives a stable positive 31-bit GameSpy profile/user ID from a PeerParty `PeerId`.
pub(crate) fn profile_id_from_peer(peer: PeerId) -> u32 {
    let raw = u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]);
    (raw & 0x3FFF_FFFF).max(10_000)
}

/// Derives a deterministic 31-bit profile ID from a nickname string.
pub(crate) fn profile_id_from_str(s: &str) -> u32 {
    let digest = crypto::md5(s.as_bytes());
    let raw = u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]);
    (raw & 0x3FFF_FFFF).max(10_000)
}

/// Returns the local player's stable GameSpy profile ID.
pub(crate) fn local_profile_id() -> u32 {
    crate::net::lan_if_started()
        .map(|lan| profile_id_from_peer(lan.me()))
        .unwrap_or(10_001)
}

/// Returns the local player's display name.
pub(crate) fn local_player_name() -> String {
    crate::net::lan_if_started()
        .map(|lan| lan.name().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Player".to_string())
}

/// Records or updates a LAN peer's GameSpy profile in the local store.
pub(crate) fn note_lan_peer(peer: PeerId, name: &str) {
    let pid = profile_id_from_peer(peer);
    let rec = ProfileRecord::for_nick(name, pid, pid);
    let mut s = store().lock();
    s.upsert_profile(rec);
}

/// Sanitizes an incoming buddy message body by stripping `\` and `\0` and capping byte length.
fn sanitize_buddy_body(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(text.len().min(MAX_BUDDY_MSG_LEN));
    for ch in text.chars() {
        if ch == '\\' || ch == '\0' {
            continue;
        }
        if out.len() + ch.len_utf8() > MAX_BUDDY_MSG_LEN {
            break;
        }
        out.push(ch);
    }
    out
}

/// Formats an incoming buddy message as a GPCM `\bm\1\` frame.
pub(crate) fn format_buddy_message(from_pid: u32, body: &str) -> Vec<u8> {
    let mut bm = KvBuilder::new();
    bm.pair("bm", "1")
        .pair("f", &from_pid.to_string())
        .pair("msg", body);
    bm.finish()
}

/// Enqueues a LAN buddy message into the bounded inbox for delivery to active GPCM sessions.
pub(crate) fn deliver_buddy_message(peer: PeerId, raw: &[u8]) {
    let from_pid = profile_id_from_peer(peer);
    let body = sanitize_buddy_body(raw);
    let mut s = store().lock();
    s.buddy_seq = s.buddy_seq.wrapping_add(1);
    let seq = s.buddy_seq;
    s.buddy_inbox.push_back((seq, from_pid, body));
    while s.buddy_inbox.len() > MAX_BUDDY_INBOX {
        s.buddy_inbox.pop_front();
    }
}

fn next_sesskey() -> u32 {
    NEXT_SESSKEY.fetch_add(1, Ordering::Relaxed)
}

fn make_login_ticket(pid: u32, sesskey: u32) -> String {
    let hex = crypto::md5_hex(format!("pp-gs-lt-{pid}-{sesskey}").as_bytes());
    format!("{}__", &hex[..22])
}

/// Per-connection GPCM session state.
pub struct GpcmSession {
    server_challenge: String,
    sesskey: u32,
    profile: Option<ProfileRecord>,
    buddy_cursor: u64,
}

impl GpcmSession {
    /// Creates a new GPCM session with a freshly generated server challenge and session key.
    pub fn new() -> Self {
        let sk = next_sesskey();
        let hex = crypto::md5_hex(format!("pp-gpcm-chal-{sk}").as_bytes());
        let server_challenge = hex[..10].to_ascii_uppercase();
        Self {
            server_challenge,
            sesskey: sk,
            profile: None,
            buddy_cursor: 0,
        }
    }

    /// Drains unseen LAN buddy messages as GPCM `\bm\1\` frames once logged in.
    pub(crate) fn drain_buddy_messages(&mut self) -> Vec<Vec<u8>> {
        if self.profile.is_none() {
            return Vec::new();
        }
        let s = store().lock();
        let mut out = Vec::new();
        for (seq, from_pid, body) in &s.buddy_inbox {
            if *seq > self.buddy_cursor {
                self.buddy_cursor = *seq;
                out.push(format_buddy_message(*from_pid, body));
            }
        }
        out
    }

    /// Initial server greeting (`\lc\1\challenge\...\id\1\final\`).
    pub(crate) fn greeting(&self) -> Vec<u8> {
        let mut kv = KvBuilder::new();
        kv.pair("lc", "1")
            .pair("challenge", &self.server_challenge)
            .pair("id", "1");
        kv.finish()
    }

    /// Processes a single parsed GPCM KV message and returns zero or more reply frames.
    /// Returns `(replies, should_close)`.
    pub fn handle_message(&mut self, msg: &[(String, String)]) -> (Vec<Vec<u8>>, bool) {
        let Some((cmd, _)) = msg.first() else {
            return (Vec::new(), false);
        };
        let id = crypto::kv_get(msg, "id").unwrap_or("1");

        if cmd.eq_ignore_ascii_case("login") {
            (self.handle_login(msg, id), false)
        } else if cmd.eq_ignore_ascii_case("newuser") {
            (self.handle_newuser(msg, id), false)
        } else if cmd.eq_ignore_ascii_case("ka") {
            let mut kv = KvBuilder::new();
            kv.flag("ka");
            (vec![kv.finish()], false)
        } else if cmd.eq_ignore_ascii_case("getprofile") {
            (self.handle_getprofile(msg, id), false)
        } else if cmd.eq_ignore_ascii_case("status") {
            self.handle_status(msg);
            (Vec::new(), false)
        } else if cmd.eq_ignore_ascii_case("updatepro") {
            self.handle_updatepro(msg);
            (Vec::new(), false)
        } else if cmd.eq_ignore_ascii_case("addbuddy") || cmd.eq_ignore_ascii_case("authadd") {
            self.handle_addbuddy(msg);
            (Vec::new(), false)
        } else if cmd.eq_ignore_ascii_case("delbuddy") {
            self.handle_delbuddy(msg);
            (Vec::new(), false)
        } else if cmd.eq_ignore_ascii_case("bm") {
            self.handle_bm(msg);
            (Vec::new(), false)
        } else if cmd.eq_ignore_ascii_case("logout") {
            (Vec::new(), true)
        } else {
            (Vec::new(), false)
        }
    }

    fn handle_login(&mut self, msg: &[(String, String)], id: &str) -> Vec<Vec<u8>> {
        let user_raw = crypto::kv_get(msg, "uniquenick")
            .or_else(|| crypto::kv_get(msg, "user"))
            .unwrap_or("");
        let nick = if user_raw.is_empty() {
            local_player_name()
        } else {
            user_raw.split('@').next().unwrap_or(user_raw).to_string()
        };
        let client_challenge = crypto::kv_get(msg, "challenge").unwrap_or("");
        let user_for_proof = if user_raw.is_empty() {
            nick.as_str()
        } else {
            user_raw
        };

        let (rec, buddies) = {
            let mut s = store().lock();
            let rec = s.get_or_create_for_nick(&nick);
            let mut buddy_ids: Vec<u32> =
                s.buddies.get(&rec.profileid).cloned().unwrap_or_default();
            let mut seen: HashSet<u32> = buddy_ids.iter().copied().collect();
            // Include other known LAN peer profiles as buddies so friends lists populate.
            for &other_pid in s.profiles.keys() {
                if other_pid != rec.profileid && seen.insert(other_pid) {
                    buddy_ids.push(other_pid);
                }
            }
            (rec, buddy_ids)
        };

        let proof = crypto::gpcm_proof(
            &rec.password,
            user_for_proof,
            &self.server_challenge,
            client_challenge,
        );
        let lt = make_login_ticket(rec.profileid, self.sesskey);
        self.profile = Some(rec.clone());

        let mut replies = Vec::with_capacity(4);
        let mut blk = KvBuilder::new();
        blk.pair("blk", "0").pair("list", "");
        replies.push(blk.finish());

        let buddy_list = format_buddy_list(&buddies);
        let mut bdy = KvBuilder::new();
        bdy.pair("bdy", &buddies.len().to_string())
            .pair("list", &buddy_list);
        replies.push(bdy.finish());

        let mut lc2 = KvBuilder::new();
        lc2.pair("lc", "2")
            .pair("sesskey", &self.sesskey.to_string())
            .pair("proof", &proof)
            .pair("userid", &rec.userid.to_string())
            .pair("profileid", &rec.profileid.to_string())
            .pair("uniquenick", &rec.uniquenick)
            .pair("lt", &lt)
            .pair("id", id);
        replies.push(lc2.finish());

        for bpid in buddies.into_iter().take(16) {
            let mut bm = KvBuilder::new();
            bm.pair("bm", "100")
                .pair("f", &bpid.to_string())
                .pair("msg", "|s|1|ss|Online|ls||ip|0|p|0|qm|0");
            replies.push(bm.finish());
        }

        replies
    }

    fn handle_newuser(&mut self, msg: &[(String, String)], id: &str) -> Vec<Vec<u8>> {
        let nick = crypto::kv_get(msg, "uniquenick")
            .or_else(|| crypto::kv_get(msg, "nick"))
            .unwrap_or("");
        let email = crypto::kv_get(msg, "email").unwrap_or("");
        let password = crypto::kv_get(msg, "passwordenc")
            .and_then(crypto::decode_gs_password)
            .or_else(|| crypto::kv_get(msg, "password").map(String::from))
            .unwrap_or_default();

        let rec = {
            let mut s = store().lock();
            let mut r = s.get_or_create_for_nick(nick);
            if !email.is_empty() {
                r.email = email.to_string();
            }
            if !password.is_empty() {
                r.password = password;
            }
            s.upsert_profile(r)
        };
        self.profile = Some(rec.clone());

        let mut kv = KvBuilder::new();
        kv.flag("nur")
            .pair("userid", &rec.userid.to_string())
            .pair("profileid", &rec.profileid.to_string())
            .pair("id", id);
        vec![kv.finish()]
    }

    fn handle_getprofile(&self, msg: &[(String, String)], id: &str) -> Vec<Vec<u8>> {
        let req_pid = crypto::kv_get(msg, "profileid")
            .and_then(|v| v.parse::<u32>().ok())
            .or_else(|| self.profile.as_ref().map(|p| p.profileid))
            .unwrap_or_else(local_profile_id);

        let rec = {
            let s = store().lock();
            s.find_by_id(req_pid)
                .or_else(|| self.profile.clone())
                .unwrap_or_else(|| ProfileRecord::for_nick(&local_player_name(), req_pid, req_pid))
        };

        let sig = crypto::md5_hex(format!("pp-gs-sig-{}", rec.profileid).as_bytes());
        let mut kv = KvBuilder::new();
        kv.flag("pi")
            .pair("profileid", &rec.profileid.to_string())
            .pair("nick", &rec.nick)
            .pair("userid", &rec.userid.to_string())
            .pair("email", &rec.email)
            .pair("sig", &sig)
            .pair("uniquenick", &rec.uniquenick)
            .pair("pid", "0")
            .pair("firstname", &rec.firstname)
            .pair("lastname", &rec.lastname)
            .pair("zipcode", &rec.zipcode)
            .pair("countrycode", &rec.countrycode)
            .pair("lon", "0.000000")
            .pair("lat", "0.000000")
            .pair("loc", &rec.locstring)
            .pair("id", id);
        vec![kv.finish()]
    }

    fn handle_status(&mut self, msg: &[(String, String)]) {
        let status = crypto::kv_get(msg, "status")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(1);
        let statstring = crypto::kv_get(msg, "statstring").unwrap_or("Online");
        let locstring = crypto::kv_get(msg, "locstring").unwrap_or("");
        if let Some(ref mut p) = self.profile {
            p.status = status;
            p.statstring = statstring.to_string();
            p.locstring = locstring.to_string();
            let mut s = store().lock();
            s.upsert_profile(p.clone());
        }
    }

    fn handle_updatepro(&mut self, msg: &[(String, String)]) {
        let Some(ref mut p) = self.profile else {
            return;
        };
        if let Some(v) = crypto::kv_get(msg, "nick")
            && !v.is_empty()
        {
            p.nick = v.to_string();
        }
        if let Some(v) = crypto::kv_get(msg, "firstname") {
            p.firstname = v.to_string();
        }
        if let Some(v) = crypto::kv_get(msg, "lastname") {
            p.lastname = v.to_string();
        }
        if let Some(v) = crypto::kv_get(msg, "zipcode") {
            p.zipcode = v.to_string();
        }
        if let Some(v) = crypto::kv_get(msg, "countrycode") {
            p.countrycode = v.to_string();
        }
        let mut s = store().lock();
        s.upsert_profile(p.clone());
    }

    fn handle_addbuddy(&self, msg: &[(String, String)]) {
        let Some(ref p) = self.profile else {
            return;
        };
        let Some(target) = crypto::kv_get(msg, "newprofileid")
            .or_else(|| crypto::kv_get(msg, "fromprofileid"))
            .and_then(|v| v.parse::<u32>().ok())
        else {
            return;
        };
        let mut s = store().lock();
        let list = s.buddies.entry(p.profileid).or_default();
        if !list.contains(&target) && list.len() < 128 {
            list.push(target);
        }
    }

    fn handle_delbuddy(&self, msg: &[(String, String)]) {
        let Some(ref p) = self.profile else {
            return;
        };
        let Some(target) = crypto::kv_get(msg, "delprofileid").and_then(|v| v.parse::<u32>().ok())
        else {
            return;
        };
        let mut s = store().lock();
        if let Some(list) = s.buddies.get_mut(&p.profileid) {
            list.retain(|&id| id != target);
        }
    }

    fn handle_bm(&self, msg: &[(String, String)]) {
        // Relay buddy message / game invite to matching LAN peer via PeerParty P2P channel.
        let Some(to_pid) = crypto::kv_get(msg, "t").and_then(|v| v.parse::<u32>().ok()) else {
            return;
        };
        let Some(body) = crypto::kv_get(msg, "msg") else {
            return;
        };
        let Some(lan) = crate::net::lan_if_started() else {
            return;
        };
        for (peer_id, _) in lan.peers() {
            if profile_id_from_peer(peer_id) == to_pid {
                let _ = lan.send(
                    peer_id,
                    super::BUDDY_SOCK,
                    0,
                    body.as_bytes(),
                    peerparty_core::SendOpts::RELIABLE,
                );
                break;
            }
        }
    }
}

impl Default for GpcmSession {
    fn default() -> Self {
        Self::new()
    }
}

/// Handles a single GPSP (TCP 29901) search / validation query message.
pub fn handle_gpsp_message(msg: &[(String, String)]) -> Vec<u8> {
    let Some((cmd, _)) = msg.first() else {
        return Vec::new();
    };
    if cmd.eq_ignore_ascii_case("search") || cmd.eq_ignore_ascii_case("searchunique") {
        let nick = crypto::kv_get(msg, "nick").unwrap_or("");
        let uniquenick = crypto::kv_get(msg, "uniquenick").unwrap_or("");
        let email = crypto::kv_get(msg, "email").unwrap_or("");
        let matches = {
            let s = store().lock();
            s.search(nick, uniquenick, email)
        };
        let mut kv = KvBuilder::new();
        for rec in matches {
            kv.pair("bsr", &rec.profileid.to_string())
                .pair("nick", &rec.nick)
                .pair("uniquenick", &rec.uniquenick)
                .pair("email", &rec.email)
                .pair("firstname", &rec.firstname)
                .pair("lastname", &rec.lastname);
        }
        kv.flag("bsrdone").pair("more", "0");
        kv.finish()
    } else if cmd.eq_ignore_ascii_case("nicks") {
        let email = crypto::kv_get(msg, "email").unwrap_or("");
        let matches = {
            let mut s = store().lock();
            let found = s.search("", "", email);
            if found.is_empty() {
                vec![s.get_or_create_for_nick(&local_player_name())]
            } else {
                found
            }
        };
        let mut kv = KvBuilder::new();
        kv.pair("nr", &matches.len().to_string());
        for rec in matches {
            kv.pair("nick", &rec.nick)
                .pair("uniquenick", &rec.uniquenick);
        }
        kv.flag("ndone");
        kv.finish()
    } else if cmd.eq_ignore_ascii_case("valid") {
        let mut kv = KvBuilder::new();
        kv.pair("vr", "1");
        kv.finish()
    } else if cmd.eq_ignore_ascii_case("check") {
        let nick = crypto::kv_get(msg, "nick")
            .or_else(|| crypto::kv_get(msg, "uniquenick"))
            .unwrap_or("");
        let rec = {
            let mut s = store().lock();
            s.get_or_create_for_nick(nick)
        };
        let mut kv = KvBuilder::new();
        kv.pair("cur", "0").pair("pid", &rec.profileid.to_string());
        kv.finish()
    } else if cmd.eq_ignore_ascii_case("newuser") {
        let nick = crypto::kv_get(msg, "nick")
            .or_else(|| crypto::kv_get(msg, "uniquenick"))
            .unwrap_or("");
        let rec = {
            let mut s = store().lock();
            s.get_or_create_for_nick(nick)
        };
        let mut kv = KvBuilder::new();
        kv.flag("nur")
            .pair("userid", &rec.userid.to_string())
            .pair("profileid", &rec.profileid.to_string());
        kv.finish()
    } else if cmd.eq_ignore_ascii_case("others") || cmd.eq_ignore_ascii_case("otherslist") {
        let mut kv = KvBuilder::new();
        kv.flag("odone");
        kv.finish()
    } else if cmd.eq_ignore_ascii_case("pmatch") {
        let mut kv = KvBuilder::new();
        kv.flag("psrdone");
        kv.finish()
    } else {
        let mut kv = KvBuilder::new();
        kv.flag("bsrdone");
        kv.finish()
    }
}

/// Handles a single GameStats (TCP 29920) message (already un-XORed).
pub fn handle_gstats_message(msg: &[(String, String)], sesskey: u32) -> Vec<u8> {
    let Some((cmd, _)) = msg.first() else {
        return Vec::new();
    };
    let id = crypto::kv_get(msg, "id").unwrap_or("1");
    if cmd.eq_ignore_ascii_case("auth") || cmd.eq_ignore_ascii_case("authp") {
        let mut kv = KvBuilder::new();
        kv.pair("lc", "2")
            .pair("sesskey", &sesskey.to_string())
            .pair("proof", "0")
            .pair("id", id);
        kv.finish()
    } else if cmd.eq_ignore_ascii_case("getpd") {
        let pid = crypto::kv_get(msg, "pid")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or_else(local_profile_id);
        let lid = crypto::kv_get(msg, "lid")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0);
        let lid_str = lid.to_string();
        let pid_str = pid.to_string();
        let mod_str = peerparty_hook_rt::util::time::unix_u64().to_string();
        let mut kv = KvBuilder::new();
        let s = store().lock();
        let data = s.stats_pd.get(&(pid, lid)).map_or(&[][..], Vec::as_slice);
        let data_str = String::from_utf8_lossy(data);
        let sanitized: String = data_str
            .chars()
            .filter(|&ch| ch != '\\' && ch != '\0')
            .collect();
        kv.pair("getpdr", "1")
            .pair("lid", &lid_str)
            .pair("pid", &pid_str)
            .pair("mod", &mod_str)
            .pair("length", &sanitized.len().to_string())
            .pair("data", &sanitized);
        kv.finish()
    } else if cmd.eq_ignore_ascii_case("setpd") {
        let pid = crypto::kv_get(msg, "pid")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or_else(local_profile_id);
        let lid = crypto::kv_get(msg, "lid")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0);
        let data = crypto::kv_get(msg, "data")
            .unwrap_or("")
            .as_bytes()
            .to_vec();
        if data.len() <= 4096 {
            let mut s = store().lock();
            let is_new = !s.stats_pd.contains_key(&(pid, lid));
            if s.stats_pd.len() >= MAX_STATS_ENTRIES
                && is_new
                && let Some(evict) = s.stats_pd_order.pop_front()
            {
                s.stats_pd.remove(&evict);
            }
            if is_new {
                s.stats_pd_order.push_back((pid, lid));
            }
            s.stats_pd.insert((pid, lid), data);
        }
        let mut kv = KvBuilder::new();
        kv.pair("setpdr", "1")
            .pair("lid", &lid.to_string())
            .pair("pid", &pid.to_string())
            .pair(
                "mod",
                &peerparty_hook_rt::util::time::unix_u64().to_string(),
            );
        kv.finish()
    } else if cmd.eq_ignore_ascii_case("ka") {
        let mut kv = KvBuilder::new();
        kv.flag("ka");
        kv.finish()
    } else {
        Vec::new()
    }
}

fn serve_gpcm_conn(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut sess = GpcmSession::new();
    if stream.write_all(&sess.greeting()).is_err() {
        return;
    }
    let _ = stream.flush();

    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    let mut last_ka = std::time::Instant::now();
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() + n > MAX_BUF_LEN {
                    break;
                }
                if let Some(chunk) = tmp.get(..n) {
                    buf.extend_from_slice(chunk);
                }
                let (msgs, consumed) = crypto::extract_kv_messages(&buf);
                if consumed == buf.len() {
                    buf.clear();
                } else if consumed > 0 {
                    buf.drain(..consumed);
                }
                for msg in msgs {
                    let (replies, close) = sess.handle_message(&msg);
                    for r in replies {
                        if stream.write_all(&r).is_err() {
                            return;
                        }
                    }
                    let _ = stream.flush();
                    if close {
                        return;
                    }
                }
                for bm in sess.drain_buddy_messages() {
                    if stream.write_all(&bm).is_err() {
                        return;
                    }
                }
                let _ = stream.flush();
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                let bms = sess.drain_buddy_messages();
                if !bms.is_empty() {
                    for bm in bms {
                        if stream.write_all(&bm).is_err() {
                            return;
                        }
                    }
                    let _ = stream.flush();
                }
                if last_ka.elapsed() >= Duration::from_secs(30) {
                    let mut ka = KvBuilder::new();
                    ka.flag("ka");
                    if stream.write_all(&ka.finish()).is_err() {
                        break;
                    }
                    let _ = stream.flush();
                    last_ka = std::time::Instant::now();
                }
            }
            Err(_) => break,
        }
    }
}

fn serve_gpsp_conn(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 2048];
    for _ in 0..16 {
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() + n > MAX_BUF_LEN {
                    break;
                }
                if let Some(chunk) = tmp.get(..n) {
                    buf.extend_from_slice(chunk);
                }
                let (msgs, consumed) = crypto::extract_kv_messages(&buf);
                if consumed == buf.len() {
                    buf.clear();
                } else if consumed > 0 {
                    buf.drain(..consumed);
                }
                for msg in msgs {
                    let reply = handle_gpsp_message(&msg);
                    if !reply.is_empty() && stream.write_all(&reply).is_err() {
                        return;
                    }
                    let _ = stream.flush();
                }
            }
        }
    }
}

fn serve_gstats_conn(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let sesskey = next_sesskey();
    let mut hello_kv = KvBuilder::new();
    hello_kv
        .pair("lc", "1")
        .pair("challenge", "ABCDEFGHIJ")
        .pair("id", "1");
    let mut hello = hello_kv.finish();
    // Standard GStats XORs the body before `\final\` with "GameSpy3D".
    if hello.len() > 7 {
        let body_len = hello.len() - 7;
        if let Some(body) = hello.get_mut(..body_len) {
            crypto::gstats_xor(body);
        }
    }
    if stream.write_all(&hello).is_err() {
        return;
    }

    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    for _ in 0..64 {
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() + n > MAX_BUF_LEN {
                    break;
                }
                if let Some(chunk) = tmp.get(..n) {
                    buf.extend_from_slice(chunk);
                }
                let mut cursor = 0usize;
                const FINAL: &[u8] = b"\\final\\";
                while let Some(rest) = buf.get(cursor..) {
                    if rest.is_empty() {
                        break;
                    }
                    let Some(pos) = rest.windows(FINAL.len()).position(|w| w == FINAL) else {
                        break;
                    };
                    let Some(raw) = buf.get_mut(cursor..cursor + pos) else {
                        break;
                    };
                    let was_xor = !raw.starts_with(b"\\");
                    if was_xor {
                        crypto::gstats_xor(raw);
                    }
                    let pairs = crypto::parse_kv_pairs(raw);
                    let mut reply = handle_gstats_message(&pairs, sesskey);
                    if !reply.is_empty() {
                        if was_xor && reply.len() > 7 {
                            let blen = reply.len() - 7;
                            if let Some(body) = reply.get_mut(..blen) {
                                crypto::gstats_xor(body);
                            }
                        }
                        if stream.write_all(&reply).is_err() {
                            return;
                        }
                        let _ = stream.flush();
                    }
                    cursor += pos + FINAL.len();
                }
                if cursor > 0 {
                    buf.drain(..cursor);
                }
            }
        }
    }
}

pub(crate) fn format_buddy_list(buddies: &[u32]) -> String {
    let mut out = String::with_capacity(buddies.len().saturating_mul(11));
    for (i, id) in buddies.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{id}");
    }
    out
}

/// Starts GPCM (29900), GPSP (29901), and GameStats (29920) TCP servers on `ip`.
pub(crate) fn ensure_tcp_servers(ip: Ipv4Addr) {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        for (default_port, slot, accept_name, conn_name, handler) in [
            (
                GPCM_PORT_DEFAULT,
                &GPCM_PORT,
                "peerparty-gamespy-gpcm-accept",
                "peerparty-gamespy-gpcm-conn",
                serve_gpcm_conn as fn(TcpStream),
            ),
            (
                GPSP_PORT_DEFAULT,
                &GPSP_PORT,
                "peerparty-gamespy-gpsp-accept",
                "peerparty-gamespy-gpsp-conn",
                serve_gpsp_conn as fn(TcpStream),
            ),
            (
                GSTATS_PORT_DEFAULT,
                &GSTATS_PORT,
                "peerparty-gamespy-gstats-accept",
                "peerparty-gamespy-gstats-conn",
                serve_gstats_conn as fn(TcpStream),
            ),
        ] {
            if let Ok(listener) = TcpListener::bind(SocketAddrV4::new(ip, default_port))
                .or_else(|_| TcpListener::bind(SocketAddrV4::new(ip, 0)))
            {
                let port = listener.local_addr().map_or(default_port, |a| a.port());
                if crate::https::spawn_accept_loop(listener, accept_name, conn_name, handler) {
                    slot.store(port, Ordering::Relaxed);
                    peerparty_core::own::tcp(port).forever();
                    crate::log!("{accept_name} on {ip}:{port}");
                }
            }
        }
    });
}

#[cfg(test)]
#[path = "gp_tests.rs"]
mod tests;
