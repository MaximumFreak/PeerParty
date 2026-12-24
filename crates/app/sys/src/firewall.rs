//! Windows Firewall: whether its rules keep other players from reaching a game, and the
//! fix, when the player asks for it.
//!
//! Windows asks the first time a program listens for connections. "Cancel" there (or a
//! standard user without an administrator's password) leaves inbound Block rules for
//! that exe, and a Block rule beats any Allow rule, so other players' connections to
//! this PC are dropped from then on (they time out; ours to them still work). PeerParty's
//! sockets live in the game's process (the hook), so the rules that matter are the
//! game exe's.
//!
//! Reading needs no administrator: the rules come from the firewall's own store in the
//! registry (local rules and Group Policy ones) and are matched here, as plain code with
//! tests. Only which network profile is in use (and whether the firewall is on for it)
//! comes from `INetFwPolicy2`. Rules for other programs, and ones narrowed to some
//! ports, addresses, interfaces, a service or an app package, are left out: they may
//! not touch the game's connections, and a warning that may be wrong is worse than none.
//!
//! Fixing never happens without the player's click: `peerparty --fix-firewall <exe>
//! [--public]`, started elevated (Windows' administrator prompt), turns off the exe's
//! inbound Block rules and adds an inbound Allow rule for it on private and domain
//! networks (public ones too only with `--public`). If the prompt is declined or the
//! fix fails, the firewall's own settings open instead, for the player to do it there.
//!
//! Other systems have no Windows Firewall: there the rules read as none, the firewall
//! as off for every network (nothing blocks), and asking for the fix says so. Only the
//! rule matching, which has tests, is built there.

// The rules' matching is built everywhere; only Windows reads and changes them.

use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod win;

#[cfg(windows)]
pub use win::{fix, fix_elevated, fix_or_open, open_settings, profiles, remove_all, report, rules};

/// Domain network profile bit flag.
pub const DOMAIN: u32 = 1;
/// Private network profile bit flag.
pub const PRIVATE: u32 = 2;
/// Public network profile bit flag.
pub const PUBLIC: u32 = 4;
const ALL: u32 = DOMAIN | PRIVATE | PUBLIC;

/// What the Allow rules we add are called, so another fix replaces them.
const OURS: &str = "peerparty: ";

/// PowerShell's lines to load Windows' own NetSecurity module, by its path: a module of
/// that name in the user's Documents would otherwise be found first, by a prompt running
/// as administrator.
const IMPORT: &str = r"$ErrorActionPreference='Stop'; $m = Join-Path $PSHOME 'Modules\NetSecurity\NetSecurity.psd1'; if (Test-Path -LiteralPath $m) { Import-Module $m } else { Import-Module NetSecurity }; ";

/// One firewall rule, as far as it matters here.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Rule {
    /// The rule's id: its registry value name (`Get-NetFirewallRule -Name`).
    pub id: String,
    /// Display name stored on the firewall rule.
    pub name: String,
    /// The program, expanded and lowercased (`None`: every program).
    pub app: Option<String>,
    /// True for Allow (or Bypass) rules; false for Block rules.
    pub allow: bool,
    /// True for inbound rules; false for outbound rules.
    pub inbound: bool,
    /// Whether the rule is currently enabled.
    pub active: bool,
    /// IP protocol number (`None`: any).
    pub protocol: Option<u8>,
    /// DOMAIN | PRIVATE | PUBLIC.
    pub profiles: u32,
    /// Limited to some ports, addresses, interfaces, a service or an app package.
    pub narrowed: bool,
    /// From Group Policy: only whoever runs the policy can change it.
    pub policy: bool,
}

/// Parses one rule from the store (`v2.10|Action=Block|Active=TRUE|Dir=In|...|`).
/// `expand` fills in `%SystemRoot%` and the like.
pub fn parse(id: &str, text: &str, policy: bool, expand: &dyn Fn(&str) -> String) -> Option<Rule> {
    let mut fields = text.split('|');
    if !fields.next()?.starts_with("v2.") {
        return None;
    }
    let mut r = Rule {
        id: id.into(),
        policy,
        active: true,
        ..Default::default()
    };
    let (mut action, mut dir, mut profiles) = (None, None, 0);
    for f in fields {
        let Some((k, v)) = f.split_once('=') else {
            continue;
        };
        match k {
            // "ByPass" (allow if secure) counts as an allow.
            "Action" => action = Some(!v.eq_ignore_ascii_case("Block")),
            "Active" => r.active = v.eq_ignore_ascii_case("TRUE"),
            "Dir" => dir = Some(v.eq_ignore_ascii_case("In")),
            "Protocol" => r.protocol = v.parse::<u16>().ok().filter(|p| *p < 256).map(|p| p as u8),
            "Profile" => {
                profiles |= match v {
                    "Domain" => DOMAIN,
                    "Private" => PRIVATE,
                    "Public" => PUBLIC,
                    _ => 0,
                }
            }
            "App" => r.app = Some(normalize(&expand(v))),
            "Name" => r.name = v.into(),
            "IF" | "IFType" | "Svc" | "PFN" | "AppPkgId" | "LUAuth" | "RUAuth" | "RMauth"
            | "LUOwn" => r.narrowed = true,
            k if k.starts_with("LPort")
                || k.starts_with("RPort")
                || k.starts_with("LA")
                || k.starts_with("RA")
                || k.starts_with("Security") =>
            {
                r.narrowed = true
            }
            _ => {}
        }
    }
    r.allow = action?;
    r.inbound = dir?;
    r.profiles = if profiles == 0 { ALL } else { profiles };
    Some(r)
}

/// A path as the store keeps it: lowercase, backslashes, no quotes or `\\?\`.
pub fn normalize(p: &str) -> String {
    let p = p.trim().trim_matches('"');
    let p = p.strip_prefix(r"\\?\").unwrap_or(p);
    p.replace('/', "\\").to_lowercase()
}

/// `%NAME%` from the environment (left as it is when unset).
pub fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) => {
                let name = &after[..j];
                match std::env::var(name) {
                    Ok(v) if !name.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[j + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The firewall's state for each network profile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profiles {
    /// The profiles of the networks this PC is on.
    pub current: u32,
    /// The profiles the firewall is on for.
    pub enabled: u32,
    /// "Block all incoming connections, including those in the list of allowed apps".
    pub block_all: u32,
    /// The profiles whose default for inbound connections is Block (the usual).
    pub default_block: u32,
}

/// What the firewall does to a game's inbound connections.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Verdict {
    /// The exe's file name.
    pub exe: String,
    /// Block rules for it on a network profile in use.
    pub blocks: Vec<Rule>,
    /// The profile in use blocks every incoming connection.
    pub block_all: bool,
    /// Allowed in for TCP and UDP (or the firewall lets everything in).
    pub allowed: bool,
    /// The network in use is a public one (the fix covers those only when asked).
    pub public: bool,
}

impl Verdict {
    /// Other players can't connect to the game.
    pub fn blocked(&self) -> bool {
        !self.blocks.is_empty() || self.block_all
    }

    /// The warning to show, if any.
    pub fn warning(&self) -> Option<String> {
        if self.block_all {
            return Some(peerparty_rt::t!("firewall.blocks_all").into());
        }
        if self.blocks.is_empty() {
            return None;
        }
        Some(if self.blocks.iter().all(|r| r.policy) {
            peerparty_rt::t!("firewall.blocks_policy", exe = self.exe)
        } else {
            peerparty_rt::t!("firewall.blocks", exe = self.exe)
        })
    }

    /// A gentler note: nothing blocks it, but Windows hasn't been told to let it in yet
    /// (it asks when the game first goes online).
    pub fn note(&self) -> Option<String> {
        (!self.blocked() && !self.allowed)
            .then(|| peerparty_rt::t!("firewall.not_allowed", exe = self.exe))
    }
}

/// Matches the rules against a game's exe.
pub fn assess(rules: &[Rule], exe: &Path, p: Profiles) -> Verdict {
    let name = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| exe.display().to_string());
    let on = p.current & p.enabled;
    if on == 0 {
        return Verdict {
            exe: name,
            allowed: true,
            ..Default::default()
        };
    }
    let target = normalize(&exe.to_string_lossy());
    let ours = |r: &&Rule| {
        r.inbound
            && r.active
            && !r.narrowed
            && r.profiles & on != 0
            && r.app.as_deref() == Some(target.as_str())
            && r.protocol.is_none_or(|x| x == 6 || x == 17)
    };
    let blocks: Vec<Rule> = rules
        .iter()
        .filter(ours)
        .filter(|r| !r.allow)
        .cloned()
        .collect();
    // Every profile in use that drops what isn't allowed needs its own allow rules, for
    // TCP and UDP: one for Private alone leaves the game deaf on a Public network.
    let need = on & p.default_block;
    let covered = |proto: u8| {
        rules
            .iter()
            .filter(ours)
            .filter(|r| r.allow && r.protocol.is_none_or(|x| x == proto))
            .fold(0, |m, r| m | r.profiles)
    };
    Verdict {
        exe: name,
        blocks,
        block_all: p.block_all & on != 0,
        allowed: need & covered(6) == need && need & covered(17) == need,
        public: on & PUBLIC != 0,
    }
}

/// Windows calls a network in use public (and the firewall is on for it).
pub fn on_public_network() -> bool {
    let p = profiles();
    p.current & p.enabled & PUBLIC != 0
}

#[derive(Default)]
enum RefreshState {
    #[default]
    Idle,
    InFlight(std::sync::mpsc::Receiver<(Vec<Rule>, Profiles)>),
    Cooldown(Instant),
}

/// Checks a game: reads the rules (at most every few seconds; they're shared between
/// games) and matches them.
#[derive(Default)]
pub struct Checker {
    seen: Option<(Instant, Vec<Rule>, Profiles)>,
    refresh: RefreshState,
}

impl Checker {
    const FRESH: Duration = Duration::from_secs(10);

    /// Returns the cached or freshly queried firewall verdict for `exe`.
    pub fn verdict(&mut self, exe: &Path) -> Verdict {
        if self
            .seen
            .as_ref()
            .is_none_or(|(at, _, _)| at.elapsed() >= Self::FRESH)
        {
            self.seen = None;
            self.refresh = RefreshState::Idle;
        }
        let (_, rules, p) = self
            .seen
            .get_or_insert_with(|| (Instant::now(), rules(), profiles()));
        assess(rules, exe, *p)
    }

    /// Matches the rules against `exe` without blocking the UI thread: refreshes the
    /// firewall rules and profiles on a background thread when missing or stale, calling
    /// `wake` when fresh data arrives. Returns `None` only while the first read is in flight.
    pub fn verdict_nonblocking(
        &mut self,
        exe: &Path,
        wake: impl FnOnce() + Send + 'static,
    ) -> Option<Verdict> {
        if let RefreshState::InFlight(rx) = &self.refresh {
            match rx.try_recv() {
                Ok((r, p)) => {
                    self.seen = Some((Instant::now(), r, p));
                    self.refresh = RefreshState::Idle;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.refresh = RefreshState::Cooldown(Instant::now());
                }
            }
        }
        let ready = match &self.refresh {
            RefreshState::Idle => true,
            RefreshState::Cooldown(at) => at.elapsed() >= Self::FRESH,
            RefreshState::InFlight(_) => false,
        };
        if ready
            && self
                .seen
                .as_ref()
                .is_none_or(|(at, _, _)| at.elapsed() >= Self::FRESH)
        {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send((rules(), profiles()));
                wake();
            });
            self.refresh = RefreshState::InFlight(rx);
        }
        self.seen
            .as_ref()
            .map(|(_, rules, p)| assess(rules, exe, *p))
    }

    /// A checker that sees every game let in (no firewall on the network in use): for
    /// pictures of the window, which mustn't show this PC's own firewall or network.
    /// Test helper: a checker that always reports no firewall blocks.
    pub fn letting_everything_in() -> Checker {
        let open = Profiles {
            current: 0,
            enabled: 0,
            block_all: 0,
            default_block: 0,
        };
        Checker {
            seen: Some((Instant::now() + Duration::from_secs(3600), Vec::new(), open)),
            refresh: RefreshState::Idle,
        }
    }

    /// Reads them again next time (after a fix).
    pub fn forget(&mut self) {
        self.seen = None;
        self.refresh = RefreshState::Idle;
    }
}

/// `s` as a PowerShell single-quoted string. PowerShell ends such a string at any of five
/// characters: the plain apostrophe and the four typographic single quotes (U+2018 to
/// U+201B; a folder named with a curly apostrophe has one), each written twice to stand
/// for itself. The fix runs as administrator, with a path and rule names that come from
/// the PC's folders and registry: one such quote left single would end the string and
/// run whatever followed it.
pub fn ps_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// A rule's name for `-Name`, which takes wildcards: `[`, `]`, `*`, `?` and the backtick
/// that escapes them are escaped, so the name means itself. Windows names the rules its
/// own prompt leaves after the program's path, and game folders have brackets
/// (`Some Game [v1.2]`): unescaped, such a name matches no rule and the fix fails.
pub fn ps_literal_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '`' | '[' | ']' | '*' | '?') {
            out.push('`');
        }
        out.push(c);
    }
    ps_quote(&out)
}

/// The PowerShell that fixes it: turns `disable` off, removes `remove` (our earlier
/// rules), and adds an Allow rule for `exe` on `profiles`.
pub fn fix_script(disable: &[&str], remove: &[&str], exe: &str, profiles: u32) -> String {
    let q = ps_quote;
    let list = |ids: &[&str]| {
        ids.iter()
            .map(|i| ps_literal_name(i))
            .collect::<Vec<_>>()
            .join(",")
    };
    // Windows' own NetSecurity module, by its path: a module of that name in the user's
    // Documents would otherwise be found first, by a prompt running as administrator.
    let mut s = String::from(IMPORT);
    if !disable.is_empty() {
        s.push_str(&format!(
            "Disable-NetFirewallRule -Name {}; ",
            list(disable)
        ));
    }
    if !remove.is_empty() {
        s.push_str(&format!("Remove-NetFirewallRule -Name {}; ", list(remove)));
    }
    let names: Vec<&str> = [(DOMAIN, "Domain"), (PRIVATE, "Private"), (PUBLIC, "Public")]
        .into_iter()
        .filter(|(b, _)| profiles & b != 0)
        .map(|(_, n)| n)
        .collect();
    let file = Path::new(exe)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| exe.to_string());
    // TCP and UDP only, what games and PeerParty use (not every protocol there is).
    for proto in ["TCP", "UDP"] {
        s.push_str(&format!(
            "New-NetFirewallRule -DisplayName {} -Description {} -Group 'peerparty' -Direction Inbound -Action Allow -Program {} -Protocol {proto} -Profile {} | Out-Null; ",
            q(&format!("{OURS}{file}")),
            q("Lets other players connect to this game. Added by peerparty when you asked it to fix the firewall; peerparty --remove-firewall takes it away."),
            q(exe),
            names.join(",")
        ));
    }
    s.truncate(s.trim_end_matches([';', ' ']).len());
    s
}

/// What `--fix-firewall` changes for an exe: the Block rules to turn off (local ones on
/// the profiles being opened), and our own earlier Allow rules to replace.
pub fn plan<'a>(
    rules: &'a [Rule],
    exe: &Path,
    profiles: u32,
) -> (Vec<&'a str>, Vec<&'a str>, usize) {
    let target = normalize(&exe.to_string_lossy());
    let for_exe = |r: &&Rule| r.inbound && r.app.as_deref() == Some(target.as_str());
    let disable = rules
        .iter()
        .filter(for_exe)
        .filter(|r| !r.allow && r.active && !r.policy && !r.narrowed && r.profiles & profiles != 0)
        .map(|r| r.id.as_str())
        .collect();
    let remove = rules
        .iter()
        .filter(for_exe)
        .filter(|r| r.allow && !r.policy && r.name.starts_with(OURS))
        .map(|r| r.id.as_str())
        .collect();
    let policy = rules
        .iter()
        .filter(for_exe)
        .filter(|r| !r.allow && r.active && r.policy)
        .count();
    (disable, remove, policy)
}

/// How asking for the fix went.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// The elevated fix completed successfully.
    Fixed,
    /// The administrator prompt was declined (or couldn't show).
    Declined,
    /// The fix failed with the included message.
    Failed(String),
}

/// Error returned when modifying Windows Firewall rules fails or is unsupported.
#[derive(Debug, thiserror::Error)]
pub enum FirewallError {
    /// Firewall management is unavailable on non-Windows platforms.
    #[error("Windows Firewall is Windows' own: there's nothing to change on this system")]
    UnsupportedPlatform,
    /// Spawning PowerShell failed.
    #[error("PowerShell: {0}")]
    Spawn(#[source] std::io::Error),
    /// PowerShell exited unsuccessfully with the captured message.
    #[error("{0}")]
    CommandFailed(String),
}

/// Off Windows: no rules, and a firewall that is off for every network.
#[cfg(not(windows))]
pub fn rules() -> Vec<Rule> {
    Vec::new()
}

/// Off Windows: returns all-zero firewall profile flags.
#[cfg(not(windows))]
pub fn profiles() -> Profiles {
    Profiles {
        current: 0,
        enabled: 0,
        block_all: 0,
        default_block: 0,
    }
}

#[cfg(not(windows))]
const NOT_HERE: &str = "Windows Firewall is Windows' own: there's nothing to change on this system";

/// Off Windows: always returns [`FirewallError::UnsupportedPlatform`].
#[cfg(not(windows))]
pub fn fix(_exe: &Path, _public: bool) -> Result<String, FirewallError> {
    Err(FirewallError::UnsupportedPlatform)
}

/// Off Windows: always returns [`FirewallError::UnsupportedPlatform`].
#[cfg(not(windows))]
pub fn remove_all() -> Result<String, FirewallError> {
    Err(FirewallError::UnsupportedPlatform)
}

/// Off Windows: always returns `false`.
#[cfg(not(windows))]
pub fn report(_pipe: &str, _why: &str) -> bool {
    false
}

/// Off Windows: reports that Windows Firewall is unsupported on this platform.
#[cfg(not(windows))]
pub fn fix_or_open(_peerparty: &Path, exe: &Path, _public: bool) -> (String, bool) {
    let name = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    (format!("{name}: {NOT_HERE}"), false)
}

#[cfg(test)]
mod tests;
