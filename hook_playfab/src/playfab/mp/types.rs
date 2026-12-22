//! `#[repr(C)]` ABI structures for PlayFab Multiplayer (Lobby & Matchmaking).

#[cfg(test)]
use std::ffi::c_char;

#[cfg(test)]
#[repr(C)]
pub(super) struct MpInitConfig {
    pub(super) title_id: *const c_char,
    pub(super) task_queue: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct EntityKey {
    pub(super) id: usize,
    pub(super) ty: usize,
}

#[repr(C)]
pub(super) struct CreateConfig {
    pub(super) max_members: u32,
    pub(super) migration: u32,
    pub(super) access: u32,
    pub(super) search_count: u32,
    pub(super) search_keys: usize,
    pub(super) search_values: usize,
    pub(super) lobby_count: u32,
    pub(super) lobby_keys: usize,
    pub(super) lobby_values: usize,
}

#[repr(C)]
pub(super) struct ArrangedConfig {
    pub(super) max_members: u32,
    pub(super) migration: u32,
    pub(super) access: u32,
    pub(super) member_count: u32,
    pub(super) member_keys: usize,
    pub(super) member_values: usize,
}

#[repr(C)]
pub(super) struct JoinConfig {
    pub(super) member_count: u32,
    pub(super) member_keys: usize,
    pub(super) member_values: usize,
}

#[repr(C)]
pub(super) struct DataUpdate {
    pub(super) new_owner: usize,
    pub(super) max_members: usize,
    pub(super) access: usize,
    pub(super) lock: usize,
    pub(super) search_count: u32,
    pub(super) search_keys: usize,
    pub(super) search_values: usize,
    pub(super) lobby_count: u32,
    pub(super) lobby_keys: usize,
    pub(super) lobby_values: usize,
}

#[repr(C)]
pub(super) struct MemberDataUpdate {
    pub(super) count: u32,
    pub(super) keys: usize,
    pub(super) values: usize,
}

#[repr(C)]
pub(super) struct SearchConfig {
    pub(super) friends: usize,
    pub(super) filter: usize,
    pub(super) sort: usize,
    pub(super) count: usize,
}

#[repr(C)]
pub(super) struct SearchResult {
    pub(super) lobby_id: usize,
    pub(super) connection: usize,
    pub(super) owner: usize,
    pub(super) max_members: u32,
    pub(super) members: u32,
    pub(super) search_count: u32,
    pub(super) search_keys: usize,
    pub(super) search_values: usize,
    pub(super) friend_count: u32,
    pub(super) friends: usize,
    pub(super) lock: u32,
}

#[repr(C)]
pub(super) struct MemberUpdateSummary {
    pub(super) member: EntityKey,
    pub(super) connection_updated: bool,
    pub(super) count: u32,
    pub(super) keys: usize,
}

#[repr(C)]
pub(super) struct TicketConfig {
    pub(super) timeout: u32,
    pub(super) queue: usize,
    pub(super) members_count: u32,
    pub(super) members: usize,
}

#[repr(C)]
pub(super) struct MatchMember {
    pub(super) entity: EntityKey,
    pub(super) team: usize,
    pub(super) attributes: usize,
}

#[repr(C)]
pub(super) struct MatchDetails {
    pub(super) match_id: usize,
    pub(super) members: usize,
    pub(super) member_count: u32,
    pub(super) regions: usize,
    pub(super) region_count: u32,
    pub(super) arrangement: usize,
    pub(super) server: usize,
}

// ---- state changes ----

#[repr(C)]
pub(super) struct LobbyCompleted {
    pub(super) ty: u32,
    pub(super) result: i32,
    pub(super) ctx: usize,
    pub(super) lobby: usize,
}

#[repr(C)]
pub(super) struct ConnectCompleted {
    pub(super) ty: u32,
    pub(super) result: i32,
    pub(super) new_member: EntityKey,
    pub(super) lobby_id: usize,
    pub(super) ctx: usize,
    pub(super) lobby: usize,
}

/// JoinLobbyCompleted and JoinArrangedLobbyCompleted.
#[repr(C)]
pub(super) struct JoinCompleted {
    pub(super) ty: u32,
    pub(super) result: i32,
    pub(super) member: EntityKey,
    pub(super) ctx: usize,
    pub(super) lobby: usize,
}

#[repr(C)]
pub(super) struct MemberAdded {
    pub(super) ty: u32,
    pub(super) lobby: usize,
    pub(super) member: EntityKey,
}

#[repr(C)]
pub(super) struct MemberRemoved {
    pub(super) ty: u32,
    pub(super) lobby: usize,
    pub(super) member: EntityKey,
    pub(super) reason: u32,
}

/// ForceRemoveMemberCompleted and PostUpdateCompleted.
#[repr(C)]
pub(super) struct MemberOpCompleted {
    pub(super) ty: u32,
    pub(super) result: i32,
    pub(super) lobby: usize,
    pub(super) member: EntityKey,
    pub(super) ctx: usize,
}

#[repr(C)]
pub(super) struct LeaveCompleted {
    pub(super) ty: u32,
    pub(super) lobby: usize,
    pub(super) local_user: usize,
    pub(super) ctx: usize,
}

#[repr(C)]
pub(super) struct Updated {
    pub(super) ty: u32,
    pub(super) lobby: usize,
    pub(super) owner: bool,
    pub(super) max_members: bool,
    pub(super) access: bool,
    pub(super) lock: bool,
    pub(super) search_count: u32,
    pub(super) search_keys: usize,
    pub(super) lobby_count: u32,
    pub(super) lobby_keys: usize,
    pub(super) member_count: u32,
    pub(super) members: usize,
    pub(super) server: bool,
    pub(super) server_count: u32,
    pub(super) server_keys: usize,
    pub(super) server_connection: bool,
}

#[repr(C)]
pub(super) struct Disconnecting {
    pub(super) ty: u32,
    pub(super) lobby: usize,
    pub(super) reason: u32,
}

#[repr(C)]
pub(super) struct Disconnected {
    pub(super) ty: u32,
    pub(super) lobby: usize,
}

#[repr(C)]
pub(super) struct FindCompleted {
    pub(super) ty: u32,
    pub(super) result: i32,
    pub(super) searcher: EntityKey,
    pub(super) ctx: usize,
    pub(super) count: u32,
    pub(super) results: usize,
}

#[repr(C)]
pub(super) struct InviteReceived {
    pub(super) ty: u32,
    pub(super) listener: EntityKey,
    pub(super) inviter: EntityKey,
    pub(super) connection: usize,
    pub(super) lobby_id: usize,
}

#[repr(C)]
pub(super) struct ListenerChanged {
    pub(super) ty: u32,
    pub(super) listener: EntityKey,
}

#[repr(C)]
pub(super) struct SendInviteCompleted {
    pub(super) ty: u32,
    pub(super) result: i32,
    pub(super) lobby: usize,
    pub(super) sender: EntityKey,
    pub(super) invitee: EntityKey,
    pub(super) ctx: usize,
}

#[repr(C)]
pub(super) struct TicketChanged {
    pub(super) ty: u32,
    pub(super) ticket: usize,
}

#[repr(C)]
pub(super) struct TicketCompleted {
    pub(super) ty: u32,
    pub(super) result: i32,
    pub(super) ticket: usize,
    pub(super) ctx: usize,
}
