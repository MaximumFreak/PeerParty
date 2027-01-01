//! SDK and system-DLL attach dispatchers for module watch.

use crate::log;
use crate::sys::pe;

use super::{Mod, noteworthy, sdk};

pub(super) fn notify_disabled_sdk_layer(kind: sdk::Sdk) {
    if !crate::net::enabled() {
        return;
    }
    // A service the player turned off: the overlay says what that costs.
    let layer = match kind {
        sdk::Sdk::SteamApi => Some("steam"),
        sdk::Sdk::Eos => Some("eos"),
        sdk::Sdk::Party | sdk::Sdk::PartyXbl => Some("party"),
        sdk::Sdk::PlayFabCore => Some("playfab"),
        sdk::Sdk::PlayFabMultiplayer => Some("pfmp"),
        sdk::Sdk::Galaxy => Some("galaxy"),
        sdk::Sdk::Vivox => Some("vivox"),
        sdk::Sdk::Odin => Some("odin"),
        sdk::Sdk::Agora => Some("agora"),
        sdk::Sdk::Shift => Some("shift"),
        sdk::Sdk::Discord | sdk::Sdk::DiscordSocial => Some("discord"),
        sdk::Sdk::SteamClient => None,
    };
    if let Some(layer) = layer {
        crate::net::needed_but_off(layer);
    }
}

pub(super) fn attach_sdk_layer(
    m: &Mod,
    kind: sdk::Sdk,
    exports: &[pe::Export],
    typed: &mut crate::steam::Typed,
) {
    match kind {
        sdk::Sdk::Eos => {
            if crate::net::enabled() {
                // In every mode: a game PeerParty started stays PeerParty's.
                typed.skip.extend(crate::eos::answer_restart_check(exports));
            }
            if crate::eos::enabled()
                && !crate::net::skip("eos")
                && !crate::config::modes::official_now("eos")
            {
                let mine = crate::eos::attach(m.base as usize, &m.name, exports);
                typed.hooked += mine.len();
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::Party => {
            if crate::net::enabled()
                && !crate::net::skip("party")
                && !crate::config::modes::official_now("playfab")
            {
                let mine = crate::playfab::party::attach(m.base as usize, &m.name, exports);
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::PartyXbl => {
            if crate::net::enabled()
                && !crate::net::skip("party")
                && !crate::config::modes::official_now("playfab")
            {
                let mine = crate::playfab::party::xbl::attach(m.base as usize, &m.name, exports);
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::PlayFabCore => {
            if crate::net::enabled()
                && !crate::net::skip("playfab")
                && !crate::config::modes::official_now("playfab")
            {
                crate::playfab::core_loaded(&m.name, exports);
            }
        }
        sdk::Sdk::PlayFabMultiplayer => {
            if crate::net::enabled()
                && !crate::net::skip("pfmp")
                && !crate::config::modes::official_now("playfab")
            {
                let mine = crate::playfab::mp::attach(m.base as usize, &m.name, exports);
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::Galaxy => {
            if crate::net::enabled()
                && !crate::net::skip("galaxy")
                && !crate::config::modes::official_now("galaxy")
            {
                let mine = crate::galaxy::attach(m.base as usize, &m.name, exports);
                typed.hooked += mine.len();
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::Discord => {
            if crate::net::enabled()
                && !crate::net::skip("discord")
                && !crate::config::modes::official_now("discord")
            {
                let mine = crate::discord::attach(m.base as usize, &m.name, exports);
                typed.hooked += mine.len();
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::DiscordSocial => {
            if crate::net::enabled()
                && !crate::net::skip("discord")
                && !crate::config::modes::official_now("discord")
            {
                let mine = crate::discord::attach_social(m.base as usize, &m.name, exports);
                typed.hooked += mine.len();
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::Vivox => {
            // Whether PeerParty answers is decided at the game's first Vivox call, not here
            // under the loader lock (it asks whether the game's Unity sign-in is ours).
            if crate::net::enabled() && !crate::net::skip("vivox") {
                typed.skip.extend(crate::voice::vivox::attach(
                    m.base as usize,
                    &m.name,
                    exports,
                ));
            }
        }
        sdk::Sdk::Odin => {
            if crate::net::enabled()
                && !crate::net::skip("odin")
                && crate::config::HookConfig::global().sdk.odin != Some(false)
            {
                typed.skip.extend(crate::voice::odin::attach(
                    m.base as usize,
                    &m.name,
                    exports,
                ));
            }
        }
        sdk::Sdk::Agora => {
            if crate::net::enabled()
                && !crate::net::skip("agora")
                && crate::config::HookConfig::global().sdk.agora != Some(false)
            {
                typed.skip.extend(crate::voice::agora::attach(
                    m.base as usize,
                    &m.name,
                    exports,
                ));
            }
        }
        sdk::Sdk::SteamApi => {
            if crate::net::enabled()
                && !crate::net::skip("steam")
                && !crate::config::modes::official_now("steam")
            {
                crate::steam::lan::attach(m.base as usize, &m.name, exports);
                let mine = crate::steam::obj::attach(m.base as usize, exports);
                typed.hooked += mine.len();
                typed.skip.extend(mine);
            }
        }
        sdk::Sdk::SteamClient | sdk::Sdk::Shift => {}
    }
}

pub(super) fn consider_non_sdk_module(
    m: &Mod,
    table: &pe::ExportTable,
    names: &[&str],
    listed: bool,
) {
    let vr_kinds = crate::vr::identify(names.iter().copied());
    if !vr_kinds.is_empty() {
        for vr in vr_kinds {
            crate::vr::attach(&m.full, vr, &table.code);
        }
    } else if crate::video::is_graphics_module(&m.name) {
        crate::video::module_loaded(&m.name, m.base);
    } else if is_input_module(&m.name) {
        crate::input::module_loaded(&m.name);
    } else if m.name.eq_ignore_ascii_case("mmdevapi.dll") {
        crate::input::audio_loaded();
    } else if m.name.eq_ignore_ascii_case("xgameruntime.dll") {
        attach_xgameruntime(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("ws2_32.dll") {
        attach_ws2_32(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("iphlpapi.dll") {
        attach_iphlpapi(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("kernelbase.dll") {
        attach_kernelbase(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("crypt32.dll") {
        attach_crypt32(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("sspicli.dll") {
        attach_sspicli(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("xcurl.dll") {
        attach_xcurl(m, &table.code);
    } else if !listed && table.code.iter().any(|e| e.name == "curl_easy_setopt") {
        // libcurl in a DLL of its own (any name): its TLS isn't crypt32's (curl/tls.rs).
        if crate::curl::enabled() {
            crate::curl::attach_library(&m.name, &table.code);
        }
    } else if !listed
        && table.code.iter().any(|e| e.name == "MatcherCreate")
        && table.code.iter().any(|e| e.name == "MatcherConnect")
    {
        crate::normcore::attach_native(&m.name, &table.code);
    } else if m.name.eq_ignore_ascii_case("winhttp.dll") {
        attach_winhttp(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("wininet.dll") {
        attach_wininet(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("user32.dll") {
        attach_user32(m, &table.code);
    } else if m.name.eq_ignore_ascii_case("dnsapi.dll") {
        attach_dnsapi(m, &table.code);
    } else if noteworthy(&m.name) {
        log!(
            "module {} (no sdk signature, {} exports)",
            m.full,
            table.code.len()
        );
    }
}

fn is_input_module(name: &str) -> bool {
    name.as_bytes()
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"xinput"))
        || name.eq_ignore_ascii_case("dinput8.dll")
        || name.eq_ignore_ascii_case("dinput.dll")
        || name.eq_ignore_ascii_case("winmm.dll")
        || name.eq_ignore_ascii_case("gameinput.dll")
        || name.eq_ignore_ascii_case("gameinputredist.dll")
        || name.eq_ignore_ascii_case("windows.gaming.input.dll")
        || name.eq_ignore_ascii_case("combase.dll")
}

fn attach_xgameruntime(m: &Mod, exports: &[pe::Export]) {
    if crate::net::enabled() && !crate::child::is_helper() {
        crate::net::needed_but_off("xgameui");
    }
    if crate::net::enabled() && !crate::net::skip("xgameui") && !crate::child::is_helper() {
        let n = crate::xboxlive::ui::attach(exports);
        log!("xgameui {} hooked {n}", m.full);
    }
}

fn attach_ws2_32(m: &Mod, exports: &[pe::Export]) {
    let net_on = crate::net::enabled();
    let vlan_on = crate::net::vlan::enabled();
    if !net_on && !vlan_on {
        return;
    }
    if vlan_on {
        crate::net::vlan::init();
    }
    let n = if (!net_on || crate::net::skip("dns")) && !vlan_on {
        0
    } else {
        crate::net::dns::attach_winsock(exports)
    };
    log!("dns {} hooked {n}", m.full);
    let n = crate::net::ipfwd::attach_winsock(exports);
    if n > 0 {
        log!("ipfwd {} hooked {n}", m.full);
    }
    if vlan_on {
        let vn = crate::net::vlan::attach_winsock(exports);
        if vn > 0 {
            log!("vlan {} hooked {vn}", m.full);
        }
    }
}

fn attach_iphlpapi(m: &Mod, exports: &[pe::Export]) {
    if crate::net::vlan::enabled() {
        let n = crate::net::vlan::attach_iphlpapi(exports);
        if n > 0 {
            log!("vlan {} hooked {n}", m.full);
        }
    }
}

fn attach_kernelbase(m: &Mod, exports: &[pe::Export]) {
    if crate::window::virtual_size().is_some() {
        let n = crate::screen_prefs::attach_kernelbase(exports);
        log!("screen {} hooked {n}", m.full);
    }
    let n = crate::instance::attach_kernelbase(exports);
    if crate::instance::enabled() {
        log!("instance {} hooked {n}", m.full);
    } else if n > 0 {
        log!("anticheat sync watch {} hooked {n}", m.full);
    }
    let saves = crate::saves::enabled() || crate::saves::own_saves() || crate::saves::watching();
    // A copy in a pane opens an Unreal game's settings file as saves/screen_ini.rs
    // says, from the game's first read of it; official Demonware sessions snapshot
    // finalized files from the game's LPC cache for later LAN runs.
    if saves
        || crate::window::virtual_size().is_some()
        || crate::demonware::storage::harvest_wanted()
    {
        let n = crate::saves::attach_kernelbase(exports);
        log!("saves {} file hooks {n}", m.full);
    }
    if saves {
        let n = crate::saves::registry::attach_kernelbase(exports);
        log!("saves {} registry hooks {n}", m.full);
    }
    let swaps = crate::net::enabled() && !crate::net::skip("swap");
    if swaps || crate::vr::needs_lookups() {
        let n = crate::sys::swap::attach_kernelbase(exports);
        if swaps {
            log!("swap ready for {} ({n})", m.full);
        } else {
            log!(
                "swap: GetProcAddress hooked for VR lookups only (split screen, the network layer {}) ({n})",
                if crate::net::enabled() {
                    "with swaps skipped"
                } else {
                    "off"
                }
            );
        }
    }
    if crate::net::enabled() && !crate::net::skip("invite") && !crate::child::is_helper() {
        crate::invite::start();
    }
    if crate::net::enabled() || crate::window::virtual_size().is_some() {
        crate::sys::exitlog::attach(exports);
    }
    // A split-screen copy's console programs are started without a console window
    // (child.rs `hidden_console`), whether or not they're followed.
    let split = crate::window::wants_hooks();
    if crate::child::enabled() || split {
        let n = crate::child::attach_kernelbase(exports);
        if crate::child::enabled() {
            log!("child: following the processes {} starts ({n})", m.full);
        } else {
            log!(
                "child: the processes {} starts are watched for console windows only (a split-screen copy) ({n})",
                m.full
            );
        }
    }
    if split {
        crate::child::note_own_console();
    }
}

fn attach_crypt32(m: &Mod, exports: &[pe::Export]) {
    // PeerParty's HTTPS server answers the services in `https::services()`: its
    // certificate check is needed unless every one of them is off for this game, its
    // layer turned off or its mode set to the official servers.
    let https = crate::https::services().iter().any(|s| {
        !crate::net::skip(s.name)
            && crate::config::modes::mode(s.name) != crate::config::modes::Mode::Official
    });
    if https && crate::https::attach_crypt32(exports) {
        log!(
            "tls {} certificate check noted (hooked only once PeerParty's HTTPS server starts)",
            m.full
        );
    }
}

fn attach_sspicli(m: &Mod, exports: &[pe::Export]) {
    if crate::https::schannel_services()
        .iter()
        .any(|s| (s.active_or_wanted)())
    {
        let n = crate::demonware::schannel::attach(exports);
        log!(
            "schannel {} hooked {n} (SChannel's certificate check, for PeerParty's own hosts only)",
            m.full
        );
    }
}

fn attach_xcurl(m: &Mod, exports: &[pe::Export]) {
    if crate::net::enabled() && !crate::net::skip("xboxlive") && crate::curl::trace() {
        crate::curl::attach_xcurl(&m.name, exports);
    }
}

fn attach_winhttp(m: &Mod, exports: &[pe::Export]) {
    if crate::net::enabled() && crate::curl::trace() {
        let n = crate::xboxlive::winhttp::attach(exports);
        log!(
            "winhttp {} hooked {n} (service HTTP calls are traced)",
            m.full
        );
    } else if crate::https::learn::wanted() {
        let n = crate::https::learn::attach_winhttp(exports);
        if n > 0 {
            log!(
                "https-learn {} hooked {n} (pre-DNS BaaS host auto-discovery)",
                m.full
            );
        }
    }
    if crate::net::enabled() {
        let _ = crate::net::winhttp_guard::attach(exports);
    }
}

fn attach_wininet(m: &Mod, exports: &[pe::Export]) {
    if crate::https::learn::wanted() {
        let n = crate::https::learn::attach_wininet(exports);
        if n > 0 {
            log!(
                "https-learn {} hooked {n} (pre-DNS BaaS host auto-discovery)",
                m.full
            );
        }
    }
}

fn attach_user32(m: &Mod, exports: &[pe::Export]) {
    if crate::instance::enabled() {
        let n = crate::instance::attach_user32(exports);
        log!("instance {} hooked {n}", m.full);
    }
    if crate::window::wants_hooks() {
        let n = crate::window::attach_user32(exports);
        log!("window {} hooked {n}", m.full);
    }
}

fn attach_dnsapi(m: &Mod, exports: &[pe::Export]) {
    if !crate::net::enabled() {
        return;
    }
    let n = if crate::net::skip("dns") {
        0
    } else {
        crate::net::dns::attach_dnsapi(exports)
    };
    log!("dns {} hooked {n}", m.full);
}

#[cfg(test)]
mod tests {
    use super::is_input_module;

    #[test]
    fn is_input_module_handles_case_short_and_utf8() {
        assert!(is_input_module("xinput1_4.dll"));
        assert!(is_input_module("XINPUT9_1_0.dll"));
        assert!(is_input_module("XiNpUt"));
        assert!(!is_input_module(""));
        assert!(!is_input_module("xinp"));
        assert!(!is_input_module("éxinput1_4.dll"));
        assert!(!is_input_module("d3d11.dll"));
    }
}
