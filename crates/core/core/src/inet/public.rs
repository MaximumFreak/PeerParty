//! Public sessions: playing with anyone online who runs the same game through PeerParty,
//! no room code needed (opt-in, `PEERPARTY_PUBLIC=1`).
//!
//! They ride the same tunnel as rooms, in a "room" whose secret everyone knows
//! (`RoomCode::public`), so the room keys keep nobody out. What a public session adds:
//!
//! - Each player has a long-term Ed25519 key (one per identity slot, kept next to the
//!   PeerId). The handshake's CONFIRM carries the player's details, its public key and a
//!   signature over both sides' fresh ephemeral keys and nonces plus those details
//!   (SIGMA-style). So a CONFIRM can't be replayed into another session or altered, and
//!   the details provably come from the key's owner; the session keys still come from
//!   the ephemeral X25519 exchange only (forward secrecy).
//! - A key is pinned to the PeerId it first came with (trust on first use): a different
//!   key claiming a known id is refused.
//! - A local block list of key fingerprints, kept in a text file. A key is free to make,
//!   so a blocked player can come back with a new one: for `NEW_KEY_COOLDOWN` after a
//!   block, keys we've never seen are refused from that player's internet address
//!   (keys we already know, and friends, still get in).
//! - Friends-only (`PEERPARTY_PUBLIC_FRIENDS_ONLY=1`): only keys on the friends list
//!   (`public-friends.txt`, `peerparty --friend FP`) connect.
//! - Rate limits and caps against floods (`RateLimit`, and the caps in `mod.rs`).
//! - Names are cleaned up (`sanitize_name`), and never the Windows user name.

use crate::sync::Mutex;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ed25519_dalek::{Signature, VerifyingKey};

use crate::id::PeerId;
use crate::{hex, unhex};

pub use crate::identity_key::{
    IdentityKey, KEY_LEN, SIG_LEN, fingerprint, hello_proves, normalize_fingerprint, relay_proves,
    ticket_proves, verify_bytes,
};

const CONFIRM_CONTEXT: &[u8] = b"peerparty public v1 confirm";
/// Longest name shown for a public player, in characters.
pub const MAX_NAME: usize = 32;
const MAX_BLOCKED: usize = 10_000;
const MAX_PINS: usize = 4096;
/// Keys remembered in memory for this session once the file is full.
const MAX_SESSION_PINS: usize = 65536;
const TRANSCRIPT_STACK_CAP: usize = 512;

fn with_transcript<R>(
    room_id: &[u8; 8],
    sender: &[u8; 48],
    receiver: &[u8; 48],
    info: &[u8],
    f: impl FnOnce(&[u8]) -> R,
) -> R {
    let len_bytes = (info.len() as u32).to_le_bytes();
    let total = CONFIRM_CONTEXT.len() + 8 + 96 + 4 + info.len();
    let mut stack = [0u8; TRANSCRIPT_STACK_CAP];
    if total <= stack.len() {
        let mut pos = 0usize;
        let mut ok = true;
        for part in [
            CONFIRM_CONTEXT,
            room_id.as_slice(),
            sender.as_slice(),
            receiver.as_slice(),
            len_bytes.as_slice(),
            info,
        ] {
            let end = pos.saturating_add(part.len());
            if let Some(dst) = stack.get_mut(pos..end) {
                dst.copy_from_slice(part);
                pos = end;
            } else {
                ok = false;
                break;
            }
        }
        if ok && let Some(slice) = stack.get(..pos) {
            return f(slice);
        }
    }
    let mut t = Vec::with_capacity(total);
    t.extend_from_slice(CONFIRM_CONTEXT);
    t.extend_from_slice(room_id);
    t.extend_from_slice(sender);
    t.extend_from_slice(receiver);
    t.extend_from_slice(&len_bytes);
    t.extend_from_slice(info);
    f(&t)
}

/// What a public player seals into its CONFIRM: its details (`info`), its public key, and
/// its signature binding them to this session's two ephemeral blobs (`mine`, then
/// `theirs`).
pub fn advert(
    key: &IdentityKey,
    room_id: &[u8; 8],
    mine: &[u8; 48],
    theirs: &[u8; 48],
    info: &[u8],
) -> Vec<u8> {
    let info = info
        .get(..info.len().min(u16::MAX as usize))
        .unwrap_or(info);
    let sig = with_transcript(room_id, mine, theirs, info, |t| key.sign(t));
    let mut out = Vec::with_capacity(2 + info.len() + KEY_LEN + SIG_LEN);
    out.extend_from_slice(&(info.len() as u16).to_le_bytes());
    out.extend_from_slice(info);
    out.extend_from_slice(&key.public());
    out.extend_from_slice(&sig);
    out
}

/// Checks an `advert` from `sender` to `receiver`: its details and public key, or `None`
/// for anything malformed, altered, or signed for another session.
pub fn open_advert<'a>(
    plain: &'a [u8],
    room_id: &[u8; 8],
    sender: &[u8; 48],
    receiver: &[u8; 48],
) -> Option<(&'a [u8], [u8; KEY_LEN])> {
    let len = u16::from_le_bytes(plain.get(..2)?.try_into().ok()?) as usize;
    if plain.len() != 2 + len + KEY_LEN + SIG_LEN {
        return None;
    }
    let info = plain.get(2..2 + len)?;
    let key: [u8; KEY_LEN] = plain.get(2 + len..2 + len + KEY_LEN)?.try_into().ok()?;
    let sig: [u8; SIG_LEN] = plain.get(2 + len + KEY_LEN..)?.try_into().ok()?;
    let vk = VerifyingKey::from_bytes(&key).ok()?;
    with_transcript(room_id, sender, receiver, info, |t| {
        vk.verify_strict(t, &Signature::from_bytes(&sig))
    })
    .ok()?;
    Some((info, key))
}

fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}' | '\u{180E}'
            | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{FFA0}' | '\u{FFF0}'..='\u{FFFB}' | '\u{E0000}'..='\u{E0FFF}')
}

/// A public player's name as we show it (and hand to games): no control or invisible
/// characters (no bidi tricks), whitespace collapsed, at most `MAX_NAME` characters,
/// and "Player" for nothing left or for anything that holds an IP address.
pub fn sanitize_name(s: &str) -> String {
    let mut out = String::new();
    let (mut n, mut space) = (0, true);
    for c in s.chars() {
        if invisible(c) && !c.is_whitespace() {
            continue;
        }
        if c.is_whitespace() {
            if !space {
                out.push(' ');
                space = true;
                n += 1;
            }
        } else {
            out.push(c);
            space = false;
            n += 1;
        }
        if n >= MAX_NAME {
            break;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    if out.is_empty() || super::redact::has_address(&out) {
        "Player".into()
    } else {
        out
    }
}

/// The name public players see for us: the one chosen (`PublicCfg::name`, which
/// `Config::public_from_env` fills from `PEERPARTY_PUBLIC_NAME`, else the name chosen in
/// Settings, `PEERPARTY_NAME`), else "Player-" and the start of our key's fingerprint.
/// Never the Windows user name.
pub fn our_name(chosen: Option<&str>, fp: &str) -> String {
    match chosen.filter(|v| !v.trim().is_empty()) {
        Some(n) => sanitize_name(n),
        None => format!("Player-{}", fp.chars().take(4).collect::<String>()),
    }
}

#[derive(Default)]
struct FilePoll {
    stamp: Option<SystemTime>,
    checked: Option<Instant>,
}

impl FilePoll {
    fn due(&mut self) -> bool {
        if self
            .checked
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return false;
        }
        self.checked = Some(Instant::now());
        true
    }

    fn changed(&self, p: &Path) -> bool {
        mtime(p) != self.stamp
    }
}

fn ensure_parent_dir(p: &Path) -> io::Result<()> {
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(())
}

#[derive(Default)]
struct BlockState {
    /// Fingerprint -> a note (the name it had when blocked).
    set: HashMap<String, String>,
    poll: FilePoll,
}

/// Players we never connect to in public sessions, by key fingerprint. Kept in a text
/// file (`%LOCALAPPDATA%\peerparty\blocked-players.txt`, one fingerprint per line, `#`
/// starts a note) that every running copy re-reads when it changes.
pub struct Blocklist {
    path: Option<PathBuf>,
    st: Mutex<BlockState>,
    /// The file's first line (block list or friends list).
    header: &'static str,
}

impl fmt::Debug for Blocklist {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Blocklist({} blocked)", self.list().len())
    }
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

impl Blocklist {
    /// Default on-disk path for the public-session block list.
    pub fn default_path() -> Option<PathBuf> {
        crate::sys::data_dir().map(|d| d.join("blocked-players.txt"))
    }

    /// Opens a block list backed by `path` (or in-memory when `None`).
    pub fn open(path: Option<PathBuf>) -> Blocklist {
        Blocklist::open_with(
            path,
            "# peerparty: players blocked in public sessions, one key fingerprint per line",
        )
    }

    fn open_with(path: Option<PathBuf>, header: &'static str) -> Blocklist {
        let b = Blocklist {
            path,
            st: Mutex::new(BlockState::default()),
            header,
        };
        b.reload(&mut b.st.lock());
        b
    }

    /// The friends list: the same kind of file (`public-friends.txt`), for friends-only
    /// public sessions.
    pub fn friends(path: Option<PathBuf>) -> Blocklist {
        Blocklist::open_with(
            path,
            "# peerparty: friends for friends-only public sessions, one key fingerprint per line",
        )
    }

    /// Default on-disk path for the friends-only allow list.
    pub fn friends_path() -> Option<PathBuf> {
        crate::sys::data_dir().map(|d| d.join("public-friends.txt"))
    }

    /// Creates an empty in-memory block list not backed by disk.
    pub fn in_memory() -> Blocklist {
        Blocklist::open(None)
    }

    /// Reads the file again. One that's there but can't be read just now (another copy
    /// or an editor holding it) keeps the list as it was, and is tried again next time.
    fn reload(&self, st: &mut BlockState) {
        let Some(p) = &self.path else { return };
        let stamp = mtime(p);
        let text = match std::fs::read_to_string(p) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(_) => return,
        };
        st.poll.stamp = stamp;
        st.set.clear();
        for line in text.lines() {
            let (fp, note) = line.split_once('#').unwrap_or((line, ""));
            if let Some(fp) = normalize_fingerprint(fp)
                && st.set.len() < MAX_BLOCKED
            {
                st.set.insert(fp, note.trim().to_string());
            }
        }
    }

    /// Re-reads the file if it changed (looked at every 2 s at most). True when it did.
    pub fn refresh(&self) -> bool {
        let Some(p) = &self.path else { return false };
        let mut st = self.st.lock();
        if !st.poll.due() || !st.poll.changed(p) {
            return false;
        }
        self.reload(&mut st);
        true
    }

    /// Returns `true` if the normalized fingerprint `fp` is present in the list.
    pub fn is_blocked(&self, fp: &str) -> bool {
        self.st.lock().set.contains_key(fp)
    }

    fn save(&self, st: &mut BlockState) -> io::Result<()> {
        let Some(p) = &self.path else { return Ok(()) };
        let mut text = format!("{}\n", self.header);
        let mut all: Vec<_> = st.set.iter().collect();
        all.sort();
        for (fp, note) in all {
            text.push_str(fp);
            let mut wrote_sep = false;
            for c in note.chars().filter(|c| !c.is_control()) {
                if !wrote_sep {
                    text.push_str("  # ");
                    wrote_sep = true;
                }
                text.push(c);
            }
            text.push('\n');
        }
        ensure_parent_dir(p)?;
        super::write_file_atomic(p, text.as_bytes())?;
        st.poll.stamp = mtime(p);
        Ok(())
    }

    /// Blocks a fingerprint (`note`: who it was). False if it already was.
    pub fn add(&self, fp: &str, note: &str) -> io::Result<bool> {
        let fp = normalize_fingerprint(fp).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "not a player fingerprint")
        })?;
        let mut st = self.st.lock();
        if self.path.is_some() {
            self.reload(&mut st);
        }
        if st.set.contains_key(&fp) {
            return Ok(false);
        }
        if st.set.len() >= MAX_BLOCKED {
            return Err(io::Error::other("the block list is full"));
        }
        st.set.insert(fp.clone(), sanitize_name(note));
        if let Err(e) = self.save(&mut st) {
            st.set.remove(&fp);
            return Err(e);
        }
        Ok(true)
    }

    /// Removes a fingerprint from the list, returning `true` if it was present.
    pub fn remove(&self, fp: &str) -> io::Result<bool> {
        let Some(fp) = normalize_fingerprint(fp) else {
            return Ok(false);
        };
        let mut st = self.st.lock();
        if self.path.is_some() {
            self.reload(&mut st);
        }
        let Some(prev) = st.set.remove(&fp) else {
            return Ok(false);
        };
        if let Err(e) = self.save(&mut st) {
            st.set.insert(fp, prev);
            return Err(e);
        }
        Ok(true)
    }

    /// Returns the number of fingerprints currently in the list.
    pub fn len(&self) -> usize {
        self.st.lock().set.len()
    }

    /// Returns `true` if the list contains no fingerprints.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every blocked fingerprint with its note, sorted.
    pub fn list(&self) -> Vec<(String, String)> {
        let mut v: Vec<_> = self
            .st
            .lock()
            .set
            .iter()
            .map(|(a, b)| (a.clone(), b.clone()))
            .collect();
        v.sort();
        v
    }

    /// Removes every entry in a single disk write, returning the sorted entries that were
    /// removed. If writing fails, restores the in-memory set so it stays in sync with disk.
    pub fn clear(&self) -> io::Result<Vec<(String, String)>> {
        let mut st = self.st.lock();
        if self.path.is_some() {
            self.reload(&mut st);
        }
        if st.set.is_empty() {
            return Ok(Vec::new());
        }
        let prev = std::mem::take(&mut st.set);
        if let Err(e) = self.save(&mut st) {
            st.set = prev;
            return Err(e);
        }
        let mut removed: Vec<_> = prev.into_iter().collect();
        removed.sort();
        Ok(removed)
    }

    /// Blocks multiple fingerprints in a single disk write, returning entries that could not
    /// be added (invalid fingerprint or list full). If writing fails, restores prior state.
    pub fn add_many(&self, entries: &[(String, String)]) -> io::Result<Vec<(String, String)>> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let mut st = self.st.lock();
        if self.path.is_some() {
            self.reload(&mut st);
        }
        let mut prev = None;
        let mut skipped = Vec::new();
        for (fp, note) in entries {
            let Some(norm) = normalize_fingerprint(fp) else {
                skipped.push((fp.clone(), note.clone()));
                continue;
            };
            if st.set.contains_key(&norm) {
                continue;
            }
            if st.set.len() >= MAX_BLOCKED {
                skipped.push((fp.clone(), note.clone()));
                continue;
            }
            if prev.is_none() {
                prev = Some(st.set.clone());
            }
            st.set.insert(norm, sanitize_name(note));
        }
        if let Some(prev_set) = prev
            && let Err(e) = self.save(&mut st)
        {
            st.set = prev_set;
            return Err(e);
        }
        Ok(skipped)
    }
}

/// The keys of public players met before, to tell a returning player from a key made
/// a minute ago (a blocked player coming back as someone new is held off for a while,
/// see `Shared::new_keys_cooling`). `%LOCALAPPDATA%\peerparty\public-keys.txt`.
///
/// It was once what tied an id to its key (the first key seen for an id kept it). An id
/// is its key's hash now, which nobody has to remember, and which a stranger can't get
/// to first.
pub struct Pins {
    path: Option<PathBuf>,
    /// Read from the file once, when opened, and again when it changes (`refresh`, never
    /// under the sessions' lock): what a handshake asks (`knows_key`) is answered from
    /// memory, and what it learns (`remember`) is written once that lock is let go.
    st: Mutex<PinState>,
}

#[derive(Default)]
struct PinState {
    /// The file's pins (its first `MAX_PINS` lines) and this session's.
    map: HashMap<PeerId, [u8; KEY_LEN]>,
    keys: HashSet<[u8; KEY_LEN]>,
    /// Pins the file holds, as far as we know: what it had when read, and what we added.
    in_file: usize,
    poll: FilePoll,
}

impl PinState {
    fn add(&mut self, id: PeerId, key: [u8; KEY_LEN]) -> bool {
        if self.map.contains_key(&id) || self.map.len() >= MAX_SESSION_PINS {
            return false;
        }
        self.map.insert(id, key);
        self.keys.insert(key);
        true
    }
}

impl fmt::Debug for Pins {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Pins")
    }
}

/// A pins file's entries, from its first `MAX_PINS` lines.
fn read_pins(p: &Path) -> Vec<(PeerId, [u8; KEY_LEN])> {
    let Ok(text) = std::fs::read_to_string(p) else {
        return Vec::new();
    };
    text.lines()
        .take(MAX_PINS)
        .filter_map(|l| {
            let (i, k) = l.trim().split_once(' ')?;
            Some((PeerId::from_hex(i)?, unhex::<KEY_LEN>(k)?))
        })
        .collect()
}

impl Pins {
    /// Default on-disk path for remembered public-session peer keys.
    pub fn default_path() -> Option<PathBuf> {
        crate::sys::data_dir().map(|d| d.join("public-keys.txt"))
    }

    /// Opens a key pin store backed by `path` (or in-memory when `None`).
    pub fn open(path: Option<PathBuf>) -> Pins {
        let pins = Pins {
            path,
            st: Mutex::new(PinState::default()),
        };
        pins.reload();
        pins
    }

    /// Creates an empty in-memory pin store not backed by disk.
    pub fn in_memory() -> Pins {
        Pins::open(None)
    }

    /// Takes in what the file holds now (another copy of the game adds to it too),
    /// read with no lock held. Pins only ever join: none is forgotten.
    fn reload(&self) {
        let Some(p) = &self.path else { return };
        let stamp = mtime(p);
        let read = read_pins(p);
        let mut st = self.st.lock();
        st.poll.stamp = stamp;
        st.in_file = st.in_file.max(read.len());
        for (id, key) in read {
            st.add(id, key);
        }
    }

    /// Re-reads the file if it changed (looked at every 2 s at most). True when it did.
    /// It touches the disk: never under the sessions' lock.
    pub fn refresh(&self) -> bool {
        let Some(p) = &self.path else { return false };
        if !self.st.lock().poll.due() {
            return false;
        }
        let stamp = mtime(p);
        if stamp == self.st.lock().poll.stamp {
            return false;
        }
        self.reload();
        true
    }

    /// Whether we've seen `key` before (pinned for some id). From memory, so it may be
    /// asked under the sessions' lock.
    pub fn knows_key(&self, key: &[u8; KEY_LEN]) -> bool {
        self.st.lock().keys.contains(key)
    }

    /// Remembers `key` (in the file for the first `MAX_PINS`, then in memory for this
    /// session, then not at all: a list that is full never keeps a player out). It
    /// writes the file: never under the sessions' lock (see `Act::RememberPin`).
    pub fn remember(&self, id: PeerId, key: &[u8; KEY_LEN]) {
        let (p, line) = {
            let mut st = self.st.lock();
            if !st.add(id, *key) {
                return;
            }
            let Some(p) = &self.path else { return };
            if st.in_file >= MAX_PINS {
                return;
            }
            st.in_file += 1;
            (p, format!("{} {}", id.hex(), hex(key)))
        };
        use std::io::Write;
        let _ = ensure_parent_dir(p);
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .and_then(|mut f| writeln!(f, "{line}"))
            .is_ok();
        if !written {
            let mut st = self.st.lock();
            st.in_file = st.in_file.saturating_sub(1);
        }
    }
}

/// A token bucket per source address, for the handshakes that cost us work. Holds at
/// most `MAX_TRACKED` addresses: in a flood from more than that, new ones wait.
pub struct RateLimit {
    map: HashMap<IpAddr, (f32, Instant)>,
    burst: f32,
    per_sec: f32,
}

const MAX_TRACKED: usize = 4096;

/// What limits and cooldowns count an address as: an IPv6 one by its /64 (one home or
/// one host gets a /64, and picks any address in it at will), an IPv4 one (mapped into
/// IPv6 or not) as itself.
pub fn limit_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let s = v6.segments();
                IpAddr::V6(std::net::Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
            }
        },
        v4 => v4,
    }
}

impl RateLimit {
    /// Creates a per-IP token bucket with the given `burst` capacity and refill rate (`per_sec`).
    pub fn new(burst: f32, per_sec: f32) -> RateLimit {
        RateLimit {
            map: HashMap::new(),
            burst,
            per_sec,
        }
    }

    /// Consumes one token for `ip` at `now`, returning `false` if rate-limited.
    pub fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        let ip = limit_key(ip);
        if !self.map.contains_key(&ip) && self.map.len() >= MAX_TRACKED {
            // Forget addresses whose bucket has refilled anyway.
            let full = Duration::from_secs_f32(self.burst / self.per_sec);
            self.map.retain(|_, (_, t)| now.duration_since(*t) < full);
            if self.map.len() >= MAX_TRACKED {
                return false;
            }
        }
        let (burst, rate) = (self.burst, self.per_sec);
        let e = self.map.entry(ip).or_insert((burst, now));
        e.0 = (e.0 + now.duration_since(e.1).as_secs_f32() * rate).min(burst);
        e.1 = now;
        if e.0 >= 1.0 {
            e.0 -= 1.0;
            true
        } else {
            false
        }
    }

    /// Returns the number of source addresses currently tracked by the limiter.
    pub fn tracked(&self) -> usize {
        self.map.len()
    }
}

/// Public sessions' settings: our key (from the identity slot when `None`), the block
/// list, the key pins and the name to show (`None`: see `our_name`).
#[derive(Clone)]
pub struct PublicCfg {
    /// Long-term identity signing key (`None`: loaded from the identity slot or generated).
    pub key: Option<Arc<IdentityKey>>,
    /// Block list of rejected peer key fingerprints.
    pub blocked: Arc<Blocklist>,
    /// Store of previously seen peer identity keys.
    pub pins: Arc<Pins>,
    /// Optional display name shown to public peers.
    pub name: Option<String>,
    /// Fingerprints let in when `friends_only` (and never held back by a block cooldown).
    pub friends: Arc<Blocklist>,
    /// When `true`, only keys listed in `friends` may connect.
    pub friends_only: bool,
}

impl fmt::Debug for PublicCfg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PublicCfg")
            .field("key", &self.key)
            .field("blocked", &self.blocked)
            .finish()
    }
}

impl PublicCfg {
    /// The files under `%LOCALAPPDATA%\peerparty`.
    pub fn standard() -> PublicCfg {
        PublicCfg {
            key: None,
            blocked: Arc::new(Blocklist::open(Blocklist::default_path())),
            pins: Arc::new(Pins::open(Pins::default_path())),
            name: None,
            friends: Arc::new(Blocklist::friends(Blocklist::friends_path())),
            // `Config::public_from_env` turns it on (PEERPARTY_PUBLIC_FRIENDS_ONLY).
            friends_only: false,
        }
    }

    /// Nothing on disk: a fresh key, an empty block list (tests).
    pub fn ephemeral(name: &str) -> PublicCfg {
        PublicCfg {
            key: Some(Arc::new(IdentityKey::generate())),
            blocked: Arc::new(Blocklist::in_memory()),
            pins: Arc::new(Pins::in_memory()),
            name: Some(name.into()),
            friends: Arc::new(Blocklist::friends(None)),
            friends_only: false,
        }
    }
}

#[cfg(test)]
mod tests;
