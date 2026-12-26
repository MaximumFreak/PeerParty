//! Where the SDK layers plug into the shared ones: static tables of what each layer
//! offers, so the shared code (DNS, the HTTPS server, invites, the overlay) loops over a
//! table instead of naming every SDK. Adding a layer means adding its entry here; the
//! entries themselves live with their layer.
//!
//! - `DNS` (net/dns.rs): whose hosts' lookups PeerParty answers, in the order tried.
//! - `HTTPS` (https/): the services on the local HTTPS server, in the order a request's
//!   Host is matched; the last takes what no other claims.
//! - `INVITES` (invite/): the SDKs whose lobbies and presence carry invites, in the
//!   order their presence is offered.
//! - `OTHER_LOBBIES` (invite/): lobbies that carry no invites but show where we are.
//! - `OVERLAY` (overlay.rs): who hears the overlay open and close.
//!
//! accounts.rs answers the one thing layers ask of each other: a player's ids on
//! another platform.

pub(crate) mod accounts;

use crate::https::{HttpsService, SchannelService};
use crate::invite::InviteCarrier;
use crate::net::dns::DnsService;
use crate::overlay::OverlayListener;

pub static DNS: &[&DnsService] = &[
    &crate::playfab::DNS,
    &crate::ugs::DNS,
    &crate::rallyhere::DNS,
    &crate::nakama::DNS,
    &crate::accelbyte::DNS,
    &crate::pros::DNS,
    &crate::coherence::DNS,
    &crate::lootlocker::DNS,
    &crate::beamable::DNS,
    &crate::normcore::DNS,
    &crate::colyseus::DNS,
    &crate::pragma::DNS,
    &crate::braincloud::DNS,
    &crate::hydra::DNS,
    &crate::bethesda::DNS,
    &crate::xboxlive::DNS,
    &crate::photon::DNS,
    &crate::demonware::DNS,
    &crate::shift::DNS,
    &crate::blaze::DNS,
    &crate::ubisoft::DNS,
    &crate::gamespy::DNS,
    &crate::steam::web::DNS,
];

pub static HTTPS: &[&HttpsService] = &[
    &crate::ugs::HTTPS,
    &crate::demonware::HTTPS,
    &crate::shift::HTTPS,
    &crate::blaze::HTTPS,
    &crate::ubisoft::HTTPS,
    &crate::gamespy::HTTPS,
    &crate::xboxlive::HTTPS,
    &crate::steam::web::HTTPS,
    &crate::photon::wss::HTTPS,
    &crate::rallyhere::HTTPS,
    &crate::nakama::HTTPS,
    &crate::accelbyte::HTTPS,
    &crate::pros::HTTPS,
    &crate::coherence::HTTPS,
    &crate::lootlocker::HTTPS,
    &crate::beamable::HTTPS,
    &crate::normcore::HTTPS,
    &crate::colyseus::HTTPS,
    &crate::pragma::HTTPS,
    &crate::braincloud::HTTPS,
    &crate::hydra::HTTPS,
    &crate::bethesda::HTTPS,
    &crate::playfab::HTTPS,
];

pub(crate) static SCHANNEL: &[&SchannelService] = &[
    &crate::demonware::SCHANNEL,
    &crate::shift::SCHANNEL,
    &crate::pros::SCHANNEL,
    &crate::pragma::SCHANNEL,
    &crate::ubisoft::SCHANNEL,
];

pub static INVITES: &[&InviteCarrier] = &[
    &crate::steam::INVITES,
    &crate::eos::INVITES,
    &crate::playfab::mp::INVITES,
    &crate::galaxy::INVITES,
    &crate::discord::INVITES,
    &crate::ubisoft::INVITES,
];

pub(crate) static OTHER_LOBBIES: &[&str] = &[
    crate::playfab::party::NS,
    crate::ugs::lobby::NS,
    crate::rallyhere::session::NS,
    crate::nakama::MATCH_NS,
    crate::nakama::PARTY_NS,
    crate::accelbyte::GAME_SESSION_NS,
    crate::accelbyte::PARTY_NS,
    crate::pros::SESSION_NS,
    crate::pros::PARTY_NS,
    crate::coherence::ROOM_NS,
    crate::coherence::WORLD_NS,
    crate::coherence::LOBBY_NS,
    crate::beamable::LOBBY_NS,
    crate::beamable::MATCH_NS,
    crate::beamable::PARTY_NS,
    crate::normcore::ROOM_NS,
    crate::colyseus::ROOM_NS,
    crate::pragma::PARTY_NS,
    crate::pragma::GAME_NS,
    crate::hydra::PARTY_NS,
    crate::hydra::MATCH_NS,
    crate::braincloud::LOBBY_NS,
    crate::shift::session::NS,
    crate::blaze::NS,
    crate::ubisoft::NS,
    crate::gamespy::NS,
];

pub(crate) static OVERLAY: &[&OverlayListener] = &[
    &crate::steam::OVERLAY,
    &crate::eos::OVERLAY,
    &crate::galaxy::OVERLAY,
    &crate::discord::OVERLAY,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Front;
    use peerparty_protocol::catalog;

    #[test]
    fn the_tables_match_the_catalog() {
        // Every service on the HTTPS server is one the catalog says uses it, and back.
        let mut https: Vec<&str> = HTTPS.iter().map(|s| s.name).collect();
        let mut listed: Vec<&str> = catalog::https_layers().collect();
        https.sort_unstable();
        listed.sort_unstable();
        assert_eq!(https, listed);
        // Every SChannel service is registered on the HTTPS server and in the catalog.
        for s in SCHANNEL {
            assert!(HTTPS.iter().any(|h| h.name == s.name), "{}", s.name);
            assert!(catalog::LAYERS.iter().any(|l| l.id == s.name), "{}", s.name);
        }
        // Every DNS layer is a catalog layer.
        for d in DNS {
            assert!(
                catalog::LAYERS.iter().any(|l| l.id == d.layer),
                "{}",
                d.layer
            );
        }
        // The invite carriers are the fronts that carry invites, each once.
        let mut fronts: Vec<Front> = INVITES.iter().map(|c| c.front).collect();
        let mut carry: Vec<Front> = Front::ALL
            .into_iter()
            .filter(|f| f.carries_invites())
            .collect();
        fronts.sort_by_key(|f| f.label());
        carry.sort_by_key(|f| f.label());
        assert_eq!(fronts, carry);
        assert_eq!(OVERLAY.len(), 4);
    }

    #[test]
    fn hosts_belong_to_one_dns_service() {
        for (host, layer) in [
            ("abc.playfabapi.com", "playfab"),
            ("lobby.services.api.unity.com", "ugs"),
            ("game.heroiclabs.com", "nakama"),
            ("studio-game.prod.gamingservices.accelbyte.io", "accelbyte"),
            ("global-eds.prismray.io", "pros"),
            ("api.prod.coherence.io", "coherence"),
            ("api.lootlocker.io", "lootlocker"),
            ("11aaa11.api.lootlocker.io", "lootlocker"),
            ("api.lootlocker.com", "lootlocker"),
            ("11aaa11.api.lootlocker.com", "lootlocker"),
            ("api.beamable.com", "beamable"),
            ("normcore-matcher.normcore.io", "normcore"),
            ("us-nyc-12345.colyseus.cloud", "colyseus"),
            ("demo.colyseus.dev", "colyseus"),
            ("api.pragma.gg", "pragma"),
            ("social.pragmaplatform.com", "pragma"),
            ("wb-hydra.wbgames.com", "hydra"),
            ("api.bethesda.net", "bethesda"),
            ("prod-notification-websocket.bethesda.net", "bethesda"),
            ("api.braincloudservers.com", "braincloud"),
            ("sharedprod.braincloudservers.com", "braincloud"),
            ("social.xboxlive.com", "xboxlive"),
            ("ns.exitgames.com", "photon"),
            ("title-pc-auth3.prod.demonware.net", "demonware"),
            ("discovery.services.gearboxsoftware.com", "shift"),
            ("gosredirector.ea.com", "blaze"),
            ("public-ubiservices.ubi.com", "ubisoft"),
            ("gpcm.gamespy.com", "gamespy"),
            ("api.steampowered.com", "steam"),
        ] {
            let owners: Vec<&str> = DNS
                .iter()
                .filter(|d| (d.is_host)(host))
                .map(|d| d.layer)
                .collect();
            assert_eq!(owners, [layer], "{host}");
        }
        assert!(DNS.iter().all(|d| !(d.is_host)("www.example.com")));
    }

    #[test]
    fn schannel_active_or_wanted_includes_wanted_before_activation() {
        let dw = SCHANNEL
            .iter()
            .find(|s| s.name == "demonware")
            .expect("demonware SCHANNEL");
        assert_eq!(
            (dw.active_or_wanted)(),
            crate::demonware::active() || peerparty_hook_demonware::wanted()
        );
        let sh = SCHANNEL
            .iter()
            .find(|s| s.name == "shift")
            .expect("shift SCHANNEL");
        assert_eq!(
            (sh.active_or_wanted)(),
            crate::shift::active() || peerparty_hook_shift::wanted()
        );
    }
}
