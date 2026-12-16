//! Host-crate callbacks wired by `peerparty_hook` via `peerparty_hook_rt::host`.

pub use peerparty_hook_rt::host::{
    HostServices as SteamHost, InviteDecision, Request, Waits, set_host,
};
pub(crate) use peerparty_hook_rt::host::{
    demonware, https, invite, ipc, modes, net, overlay, swap,
};
pub(crate) use peerparty_hook_window as window;

pub(crate) mod saves {
    use std::path::PathBuf;

    pub(crate) use peerparty_hook_rt::host::saves::{
        adopt_legacy_steam, adopt_steam, earlier_own_steam_ids, first_slot, learn, own_saves,
        vfs_note_steam_remote, watching, write_whole,
    };

    #[cfg(test)]
    static TEST_VFS: peerparty_core::sync::traced::Mutex<Option<(u32, PathBuf)>> =
        peerparty_core::sync::traced::Mutex::new("steam.test_vfs", None);

    #[cfg(test)]
    pub(crate) fn set_test_vfs(slot_dir: Option<(u32, PathBuf)>) {
        *peerparty_hook_rt::sys::lock(&TEST_VFS) = slot_dir;
    }

    pub(crate) fn vfs_slot_player_dir() -> Option<(u32, PathBuf)> {
        #[cfg(test)]
        if let Some(v) = peerparty_hook_rt::sys::lock(&TEST_VFS).clone() {
            return Some(v);
        }
        peerparty_hook_rt::host::saves::vfs_slot_player_dir()
    }
}
