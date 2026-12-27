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
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    let first = n[0].to_ascii_lowercase();
    let end = h.len() - n.len();
    for i in 0..=end {
        if h[i].to_ascii_lowercase() == first && h[i + 1..i + n.len()].eq_ignore_ascii_case(&n[1..])
        {
            return true;
        }
    }
    false
}

impl GpStore {
    fn new() -> Self {
        Self {
            profiles: HashMap::new(),
            profile_order: VecDeque::new(),
            by_nick: HashMap::new(),
            buddies: HashMap::new(),
            stats_pd: HashMap::new(),
            stats_pd_order: VecDeque::new(),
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
            self.by_nick.remove(&old.uniquenick);
            self.buddies.remove(&evict_id);
        }
        if is_new {
            self.profile_order.push_back(rec.profileid);
        }
        if let Some(existing) = self.profiles.get(&rec.profileid)
            && rec.password.is_empty()
            && !existing.password.is_empty()
        {
            rec.password = existing.password.clone();
        }
        self.by_nick
            .insert(rec.uniquenick.to_ascii_lowercase(), rec.profileid);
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

fn now_unix_secs() -> u64 {
    peerparty_hook_rt::util::time::unix_u64()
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
        }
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

        match cmd.to_ascii_lowercase().as_str() {
            "login" => (self.handle_login(msg, id), false),
            "newuser" => (self.handle_newuser(msg, id), false),
            "ka" => {
                let mut kv = KvBuilder::new();
                kv.flag("ka");
                (vec![kv.finish()], false)
            }
            "getprofile" => (self.handle_getprofile(msg, id), false),
            "status" => {
                self.handle_status(msg);
                (Vec::new(), false)
            }
            "updatepro" => {
                self.handle_updatepro(msg);
                (Vec::new(), false)
            }
            "addbuddy" | "authadd" => {
                self.handle_addbuddy(msg);
                (Vec::new(), false)
            }
            "delbuddy" => {
                self.handle_delbuddy(msg);
                (Vec::new(), false)
            }
            "bm" => {
                self.handle_bm(msg);
                (Vec::new(), false)
            }
            "logout" => (Vec::new(), true),
            _ => (Vec::new(), false),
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
    match cmd.to_ascii_lowercase().as_str() {
        "search" | "searchunique" => {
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
        }
        "nicks" => {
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
        }
        "valid" => {
            let mut kv = KvBuilder::new();
            kv.pair("vr", "1");
            kv.finish()
        }
        "check" => {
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
        }
        "newuser" => {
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
        }
        "others" | "otherslist" => {
            let mut kv = KvBuilder::new();
            kv.flag("odone");
            kv.finish()
        }
        "pmatch" => {
            let mut kv = KvBuilder::new();
            kv.flag("psrdone");
            kv.finish()
        }
        _ => {
            let mut kv = KvBuilder::new();
            kv.flag("bsrdone");
            kv.finish()
        }
    }
}

/// Handles a single GameStats (TCP 29920) message (already un-XORed).
pub fn handle_gstats_message(msg: &[(String, String)], sesskey: u32) -> Vec<u8> {
    let Some((cmd, _)) = msg.first() else {
        return Vec::new();
    };
    let id = crypto::kv_get(msg, "id").unwrap_or("1");
    match cmd.to_ascii_lowercase().as_str() {
        "auth" | "authp" => {
            let mut kv = KvBuilder::new();
            kv.pair("lc", "2")
                .pair("sesskey", &sesskey.to_string())
                .pair("proof", "0")
                .pair("id", id);
            kv.finish()
        }
        "getpd" => {
            let pid = crypto::kv_get(msg, "pid")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or_else(local_profile_id);
            let lid = crypto::kv_get(msg, "lid")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0);
            let lid_str = lid.to_string();
            let pid_str = pid.to_string();
            let mod_str = now_unix_secs().to_string();
            let mut kv = KvBuilder::new();
            let s = store().lock();
            let data = s.stats_pd.get(&(pid, lid)).map_or(&[][..], Vec::as_slice);
            let data_str = String::from_utf8_lossy(data);
            kv.pair("getpdr", "1")
                .pair("lid", &lid_str)
                .pair("pid", &pid_str)
                .pair("mod", &mod_str)
                .pair("length", &data.len().to_string())
                .pair("data", &data_str);
            kv.finish()
        }
        "setpd" => {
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
                .pair("mod", &now_unix_secs().to_string());
            kv.finish()
        }
        "ka" => {
            let mut kv = KvBuilder::new();
            kv.flag("ka");
            kv.finish()
        }
        _ => Vec::new(),
    }
}

fn serve_gpcm_conn(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut sess = GpcmSession::new();
    if stream.write_all(&sess.greeting()).is_err() {
        return;
    }
    let _ = stream.flush();

    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 2048];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() + n > MAX_BUF_LEN {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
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
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                let mut ka = KvBuilder::new();
                ka.flag("ka");
                if stream.write_all(&ka.finish()).is_err() {
                    break;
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
                buf.extend_from_slice(&tmp[..n]);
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
        crypto::gstats_xor(&mut hello[..body_len]);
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
                buf.extend_from_slice(&tmp[..n]);
                let mut cursor = 0usize;
                const FINAL: &[u8] = b"\\final\\";
                while cursor < buf.len() {
                    let rest = &buf[cursor..];
                    let Some(pos) = rest.windows(FINAL.len()).position(|w| w == FINAL) else {
                        break;
                    };
                    let mut raw = rest[..pos].to_vec();
                    let was_xor = !raw.starts_with(b"\\");
                    if was_xor {
                        crypto::gstats_xor(&mut raw);
                    }
                    let pairs = crypto::parse_kv_pairs(&raw);
                    let mut reply = handle_gstats_message(&pairs, sesskey);
                    if !reply.is_empty() {
                        if was_xor && reply.len() > 7 {
                            let blen = reply.len() - 7;
                            crypto::gstats_xor(&mut reply[..blen]);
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
mod tests {
    use super::*;

    #[test]
    fn contains_ascii_ci_matches_to_ascii_lowercase_contains() {
        let cases = [
            ("", "", true),
            ("Alice", "", true),
            ("", "a", false),
            ("Alice_01", "aLiCe", true),
            ("Alice_01", "01", true),
            ("Alice_01", "alice_01_extra", false),
            ("Alice_01", "bob", false),
            ("Cafe_Éclair", "écl", false),
            ("Cafe_Éclair", "ÉCL", true),
            ("über-Player", "ÜBER", false),
            ("über-Player", "über-p", true),
            ("日本語Tag", "tag", true),
            ("日本語Tag", "語t", true),
        ];
        for (haystack, needle, expected) in cases {
            assert_eq!(
                contains_ascii_ci(haystack, needle),
                expected,
                "haystack={haystack:?} needle={needle:?}"
            );
            let ref_match = haystack
                .to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase());
            assert_eq!(
                contains_ascii_ci(haystack, needle),
                ref_match,
                "parity mismatch for haystack={haystack:?} needle={needle:?}"
            );
        }
    }

    #[test]
    fn gp_store_search_matches_ascii_ci_across_fields() {
        let mut s = GpStore::new();
        let mut alice = ProfileRecord::for_nick("Alice_One", 10_001, 10_001);
        alice.uniquenick = "UniqHero".to_string();
        alice.email = "Alice@Example.ORG".to_string();
        s.upsert_profile(alice);

        let mut bob = ProfileRecord::for_nick("CaféBob", 10_002, 10_002);
        bob.uniquenick = "Unique_Café".to_string();
        bob.email = "bob@lan.peerparty".to_string();
        s.upsert_profile(bob);

        assert_eq!(s.search("", "", "").len(), 2);
        assert_eq!(s.search("aLiCe", "", "").len(), 1);
        assert_eq!(s.search("ALICE", "hero", "example.org").len(), 1);
        assert_eq!(s.search("alice", "café", "").len(), 0);
        assert_eq!(s.search("caféb", "unique_café", "PEERPARTY").len(), 1);
        assert_eq!(s.search("CAFÉ", "", "").len(), 0);
        assert_eq!(s.search("zzz", "", "").len(), 0);
    }
}
