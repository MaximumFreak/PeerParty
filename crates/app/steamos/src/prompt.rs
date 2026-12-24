//! Build version stamping and SteamOS Gaming Mode setup prompt gating.

use std::sync::OnceLock;

/// Filename written inside `~/.local/share/peerparty` to record the installed build version.
pub const VERSION_FILE: &str = ".version";

static BUILD_ID: OnceLock<String> = OnceLock::new();

/// Registers the running binary's build version tag (called at app startup).
pub fn set_current_build_id(tag: String) {
    let _ = BUILD_ID.set(tag);
}

/// Build version identifier for the currently running PeerParty binary.
pub fn current_build_id() -> String {
    BUILD_ID
        .get()
        .cloned()
        .unwrap_or_else(|| format!("v{}", env!("CARGO_PKG_VERSION")))
}

/// Returns true when the SteamOS prompt dismissal applies to the currently running build.
/// Dismissals from a different (or legacy unstamped) build reset so launching a newly
/// downloaded AppImage while unregistered offers Gaming Mode setup again.
pub fn is_prompt_dismissed(
    dismissed: bool,
    dismissed_version: Option<&str>,
    current_build: &str,
) -> bool {
    dismissed && dismissed_version.is_some_and(|v| v == current_build)
}

/// Whether the SteamOS Gaming Mode setup prompt should be shown in the PeerParty UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptDecision {
    /// Show the setup prompt.
    Show,
    /// Hide because the host is not running SteamOS.
    HiddenNotSteamOs,
    /// Hide because PeerParty is already registered in Steam shortcuts.
    HiddenAlreadyRegistered,
    /// Hide because the user dismissed the prompt for this build.
    HiddenDismissed,
}

/// Pure decision function for showing the SteamOS setup prompt.
pub fn prompt_decision(on_steamos: bool, registered: bool, dismissed: bool) -> PromptDecision {
    if !on_steamos {
        PromptDecision::HiddenNotSteamOs
    } else if registered {
        PromptDecision::HiddenAlreadyRegistered
    } else if dismissed {
        PromptDecision::HiddenDismissed
    } else {
        PromptDecision::Show
    }
}
