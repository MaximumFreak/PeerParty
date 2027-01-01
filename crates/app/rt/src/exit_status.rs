//! Process exit status and `peerparty-why:` formatting shared between `launch_types`
//! and `logging`.

/// How a game started through PeerParty ended: its exit code, when it could be read.
pub struct Exited(pub Option<u32>);

impl Exited {
    /// The code PeerParty exits with: the game's whole code (a crash's NTSTATUS too),
    /// 1 when it couldn't be read.
    pub fn code(&self) -> u32 {
        self.0.unwrap_or(1)
    }

    /// The reason for the `peerparty-why:` line, for a game that ended with an error.
    pub fn why(&self) -> Option<(&'static str, String)> {
        let c = self.0.filter(|&c| c != 0)?;
        Some((
            if c == 0xC000_0135 { "exit_dll" } else { "exit" },
            format!("{c:#010X}"),
        ))
    }
}

/// The `peerparty-why:` line for a reason.
pub fn why_line(reason: &str, value: &str) -> String {
    const PREFIX: &str = "peerparty-why: ";
    let mut out = String::with_capacity(PREFIX.len() + reason.len() + 1 + value.len());
    out.push_str(PREFIX);
    out.push_str(reason);
    out.push('\t');
    for ch in value.chars() {
        out.push(match ch {
            '\t' | '\r' | '\n' => ' ',
            other => other,
        });
    }
    out
}
