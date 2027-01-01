use super::advert::*;
use super::*;

// ---- ISteamMatchmakingServers ----

pub fn browser() -> Vec<(&'static str, usize)> {
    vec![
        (
            "RequestInternetServerList",
            request_internet as *const () as usize,
        ),
        ("RequestLANServerList", request_lan as *const () as usize),
        (
            "RequestFriendsServerList",
            request_friends as *const () as usize,
        ),
        (
            "RequestFavoritesServerList",
            request_favorites as *const () as usize,
        ),
        (
            "RequestHistoryServerList",
            request_history as *const () as usize,
        ),
        (
            "RequestSpectatorServerList",
            request_spectator as *const () as usize,
        ),
        ("ReleaseRequest", release_request as *const () as usize),
        ("GetServerDetails", get_server_details as *const () as usize),
        ("CancelQuery", cancel_query as *const () as usize),
        ("RefreshQuery", refresh_query as *const () as usize),
        ("IsRefreshing", is_refreshing as *const () as usize),
        ("GetServerCount", get_server_count as *const () as usize),
        ("RefreshServer", refresh_server as *const () as usize),
        ("PingServer", ping_server as *const () as usize),
        ("PlayerDetails", player_details as *const () as usize),
        ("ServerRules", server_rules as *const () as usize),
        (
            "CancelServerQuery",
            cancel_server_query as *const () as usize,
        ),
    ]
}

/// Reads up to 64 Steamworks server-browser filter key/value pairs.
///
/// # Safety
/// If `filters` is non-null, `*filters` must be null or point to at least `n.min(64)` readable `KeyValue` entries.
pub(super) unsafe fn read_filters(
    filters: *const *const KeyValue,
    n: u32,
) -> Vec<(String, String)> {
    if filters.is_null() {
        return Vec::new();
    }
    // Steam's own headers pass a pointer to one array of pairs.
    // SAFETY: Caller guarantees non-null `filters` is readable.
    let base = unsafe { *filters };
    if base.is_null() {
        return Vec::new();
    }
    let cut = |b: &[u8]| {
        let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
        String::from_utf8_lossy(b.get(..end).unwrap_or(b)).into_owned()
    };
    (0..n.min(64) as usize)
        .map(|i| {
            // SAFETY: Caller guarantees `base` points to at least `n.min(64)` readable `KeyValue` entries.
            let kv = unsafe { &*base.add(i) };
            (cut(&kv.key), cut(&kv.value))
        })
        .collect()
}

pub(super) fn start_list(kind: ListKind, filters: Vec<(String, String)>, response: usize) -> usize {
    note_join_activity();
    let handle = STATE.atomics.next_handle.fetch_add(1, Ordering::Relaxed);
    let search = searches(kind)
        .then(|| lan().map(|l| l.search(Query::new(NS))))
        .flatten();
    log!("steam-lan server list {kind:?} request={handle:#x} filters={filters:?}");
    let mut inner = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
    if inner.lists.len() >= MAX_SERVER_LISTS
        && let Some(&oldest) = inner.lists.keys().min()
    {
        inner.lists.remove(&oldest);
    }
    inner.lists.insert(
        handle,
        List {
            kind,
            filters,
            response,
            search,
            items: Vec::new(),
            refreshing: true,
            generation: 0,
        },
    );
    drop(inner);
    if search.is_none() {
        // Nothing to look for: complete on the next dispatch.
        crate::sys::lock(&STATE.pending_empty).push((handle, 0));
    }
    handle
}

/// Which lists hold LAN servers.
pub(super) fn searches(kind: ListKind) -> bool {
    matches!(kind, ListKind::Internet | ListKind::Lan | ListKind::Friends)
}

vmethod! {
    fn request_internet(_this: usize, _app: u32, filters: *const *const KeyValue, n: u32, response: usize) -> usize {
        // SAFETY: `filters` and `n` come from the game's `RequestInternetServerList` call.
        start_list(ListKind::Internet, unsafe { read_filters(filters, n) }, response)
    }
}
vmethod! {
    fn request_lan(_this: usize, _app: u32, response: usize) -> usize {
        start_list(ListKind::Lan, Vec::new(), response)
    }
}
vmethod! {
    fn request_friends(_this: usize, _app: u32, filters: *const *const KeyValue, n: u32, response: usize) -> usize {
        // SAFETY: `filters` and `n` come from the game's `RequestFriendsServerList` call.
        start_list(ListKind::Friends, unsafe { read_filters(filters, n) }, response)
    }
}
vmethod! {
    fn request_favorites(_this: usize, _app: u32, filters: *const *const KeyValue, n: u32, response: usize) -> usize {
        // SAFETY: `filters` and `n` come from the game's `RequestFavoritesServerList` call.
        start_list(ListKind::Favorites, unsafe { read_filters(filters, n) }, response)
    }
}
vmethod! {
    fn request_history(_this: usize, _app: u32, filters: *const *const KeyValue, n: u32, response: usize) -> usize {
        // SAFETY: `filters` and `n` come from the game's `RequestHistoryServerList` call.
        start_list(ListKind::History, unsafe { read_filters(filters, n) }, response)
    }
}
vmethod! {
    fn request_spectator(_this: usize, _app: u32, filters: *const *const KeyValue, n: u32, response: usize) -> usize {
        // SAFETY: `filters` and `n` come from the game's `RequestSpectatorServerList` call.
        start_list(ListKind::Spectator, unsafe { read_filters(filters, n) }, response)
    }
}

vmethod! {
    fn release_request(_this: usize, handle: usize) {
        crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner").lists.remove(&handle);
    }
}

vmethod! {
    fn get_server_details(_this: usize, handle: usize, index: i32) -> *mut ServerItem {
        let Ok(index) = usize::try_from(index) else {
            return std::ptr::null_mut();
        };
        let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
        st.lists
            .get_mut(&handle)
            .and_then(|l| l.items.get_mut(index))
            .map_or(std::ptr::null_mut(), |b| &mut **b as *mut ServerItem)
    }
}

vmethod! {
    fn cancel_query(_this: usize, handle: usize) {
        if let Some(l) = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner").lists.get_mut(&handle) {
            l.generation = l.generation.wrapping_add(1);
            l.search = None;
            l.refreshing = false;
            l.response = 0;
        }
    }
}

vmethod! {
    fn refresh_query(_this: usize, handle: usize) {
        let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
        let Some(l) = st.lists.get_mut(&handle) else { return };
        l.generation = l.generation.wrapping_add(1);
        l.items.clear();
        l.refreshing = true;
        l.search = searches(l.kind).then(|| lan().map(|lan| lan.search(Query::new(NS)))).flatten();
        if l.search.is_none() {
            crate::sys::lock(&STATE.pending_empty).push((handle, l.generation));
        }
    }
}

vmethod! {
    fn is_refreshing(_this: usize, handle: usize) -> bool {
        crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner").lists.get(&handle).is_some_and(|l| l.refreshing)
    }
}

vmethod! {
    fn get_server_count(_this: usize, handle: usize) -> i32 {
        crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner").lists.get(&handle).map_or(0, |l| l.items.len() as i32)
    }
}

vmethod! { fn refresh_server(_this: usize, _handle: usize, _index: i32) {} }

pub(super) fn start_query(kind: QueryKind, ip: u32, port: u16, response: usize) -> i32 {
    // No object to answer: nothing to start (HSERVERQUERY_INVALID).
    if response == 0 {
        return -1;
    }
    let Some(lan) = lan() else { return -1 };
    let search = lan.search(Query::new(NS));
    let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
    let mut id = 0i32;
    for _ in 0..=MAX_BROWSER_QUERIES {
        let raw = STATE.atomics.next_query.fetch_add(1, Ordering::Relaxed) & 0x7fff_ffff;
        let cand = i32::try_from(raw).unwrap_or(0);
        if cand > 0 && !st.queries.contains_key(&cand) {
            id = cand;
            break;
        }
    }
    if id == 0 {
        return -1;
    }
    st.record_query(
        id,
        ServerQuery {
            kind,
            ip,
            port,
            response,
            search,
        },
    );
    id
}

vmethod! {
    fn ping_server(_this: usize, ip: u32, port: u16, response: usize) -> i32 {
        note_join_activity();
        start_query(QueryKind::Ping, ip, port, response)
    }
}
vmethod! {
    fn player_details(_this: usize, ip: u32, port: u16, response: usize) -> i32 {
        note_join_activity();
        start_query(QueryKind::Players, ip, port, response)
    }
}
vmethod! {
    fn server_rules(_this: usize, ip: u32, port: u16, response: usize) -> i32 {
        note_join_activity();
        start_query(QueryKind::Rules, ip, port, response)
    }
}
vmethod! {
    fn cancel_server_query(_this: usize, query: i32) {
        crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner").remove_query(query);
        // Cancelled from inside one of its own answers: the rest of them don't go.
        crate::sys::lock(&STATE.delivering).retain(|q| *q != query);
    }
}

// ---- calling the game's response objects ----

/// Calls virtual method `slot` of a game object (thiscall on x86).
macro_rules! virt {
    ($obj:expr, $slot:expr, fn($($t:ty),*) $(, $arg:expr)*) => {{
        let obj: usize = $obj;
        // SAFETY: `obj` is a live game response object whose vtable contains `$slot` with the declared signature.
        unsafe {
            let f = *(*(obj as *const *const usize)).add($slot);
            #[cfg(target_arch = "x86")]
            let f: unsafe extern "thiscall" fn(usize $(, $t)*) = std::mem::transmute(f);
            #[cfg(not(target_arch = "x86"))]
            let f: unsafe extern "C" fn(usize $(, $t)*) = std::mem::transmute(f);
            f(obj $(, $arg)*)
        }
    }};
}

pub(super) enum Call {
    Responded(usize, usize, i32),
    Complete(usize, usize, i32),
    Ping(usize, Option<Box<ServerItem>>),
    Player(usize, String, i32),
    PlayersDone(usize, bool),
    Rule(usize, String, String),
    RulesDone(usize, bool),
}

/// What must still hold for a call to go: the list request still there with that
/// response object and generation (not released, cancelled, or refreshed meanwhile),
/// or the query not cancelled.
pub(super) enum Guard {
    List(usize, usize, u64),
    Query(i32),
}

impl Guard {
    pub(super) fn holds(&self) -> bool {
        match *self {
            Guard::List(h, resp, generation) => {
                crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner")
                    .lists
                    .get(&h)
                    .is_some_and(|l| l.response == resp && l.generation == generation)
            }
            Guard::Query(id) => crate::sys::lock(&STATE.delivering).contains(&id),
        }
    }
}

/// Calls the game's response objects in turn. Each answer can release or cancel what
/// the next ones are for (and free their object): each is checked just before it goes.
pub(super) fn run(calls: Vec<(Guard, Call)>) {
    for (guard, c) in calls {
        if !guard.holds() {
            continue;
        }
        let query = match guard {
            Guard::Query(id) => Some(id),
            Guard::List(..) => None,
        };
        let last = matches!(
            c,
            Call::Ping(..) | Call::PlayersDone(..) | Call::RulesDone(..)
        );
        match c {
            Call::Responded(resp, h, i) => virt!(resp, 0, fn(usize, i32), h, i),
            Call::Complete(resp, h, r) => virt!(resp, 2, fn(usize, i32), h, r),
            Call::Ping(resp, Some(mut item)) => {
                virt!(resp, 0, fn(*mut ServerItem), &mut *item as *mut ServerItem);
            }
            Call::Ping(resp, None) => virt!(resp, 1, fn()),
            Call::Player(resp, name, score) => {
                let name = std::ffi::CString::new(name).unwrap_or_default();
                virt!(
                    resp,
                    0,
                    fn(*const c_char, i32, f32),
                    name.as_ptr(),
                    score,
                    0.0f32
                );
            }
            Call::PlayersDone(resp, true) => virt!(resp, 2, fn()),
            Call::PlayersDone(resp, false) => virt!(resp, 1, fn()),
            Call::Rule(resp, k, v) => {
                let k = std::ffi::CString::new(k).unwrap_or_default();
                let v = std::ffi::CString::new(v).unwrap_or_default();
                virt!(
                    resp,
                    0,
                    fn(*const c_char, *const c_char),
                    k.as_ptr(),
                    v.as_ptr()
                );
            }
            Call::RulesDone(resp, true) => virt!(resp, 2, fn()),
            Call::RulesDone(resp, false) => virt!(resp, 1, fn()),
        }
        // A query's last answer: it's done.
        if let Some(id) = query.filter(|_| last) {
            crate::sys::lock(&STATE.delivering).retain(|q| *q != id);
        }
    }
}

pub(super) fn matches_address(l: &Lobby, ip: u32, port: u16) -> bool {
    let conn_port: u16 = num(l, "port");
    let raw_query_port: u16 = num(l, "qport");
    let query_port = if raw_query_port == 0 {
        conn_port
    } else {
        raw_query_port
    };
    let port_ok = port == conn_port || port == query_port;
    let ip_ok = ip == address_of(l)
        || ip == num::<u32>(l, "ip")
        || std::net::Ipv4Addr::from(ip).is_loopback();
    port_ok && ip_ok
}

/// Answers browser requests whose LAN search finished, and empty lists.
pub fn on_event(ev: &Event) {
    let Event::SearchDone { search, results } = ev else {
        return;
    };
    {
        let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
        for l in results {
            // Only the id the lobby's owner would have: a listing can't take over
            // another player's server.
            let sid: u64 = num(l, "sid");
            if sid != 0 && hosted_by(sid, l.owner) {
                st.record_host(sid, l.owner);
            }
        }
    }
    let mut calls = Vec::new();
    {
        let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
        for (h, list) in st
            .lists
            .iter_mut()
            .filter(|(_, l)| l.search == Some(*search))
        {
            list.search = None;
            list.refreshing = false;
            list.items = results
                .iter()
                .filter_map(|l| {
                    if l.namespace != NS {
                        return None;
                    }
                    match filter_item(l, &list.filters) {
                        Ok(item) => Some(Box::new(item)),
                        Err(why) => {
                            crate::log::throttled_key(("steam-lan server filter", &why), 4, |n| {
                                log!(
                                    "steam-lan server list {:?} filtered out \"{}\" (gamedir={} map={} tags=\"{}\" players={}/{}): failed {why} (n={n})",
                                    list.kind,
                                    attr_cow(l, "name"),
                                    attr_cow(l, "gamedir"),
                                    attr_cow(l, "map"),
                                    attr_cow(l, "tags"),
                                    player_count_of(l),
                                    attr_cow(l, "max"),
                                );
                            });
                            None
                        }
                    }
                })
                .collect();
            log!(
                "steam-lan server list {:?} request={h:#x}: {} servers",
                list.kind,
                list.items.len()
            );
            if list.response == 0 {
                continue;
            }
            calls.reserve(list.items.len() + 1);
            for i in 0..list.items.len() {
                calls.push((
                    Guard::List(*h, list.response, list.generation),
                    Call::Responded(list.response, *h, i as i32),
                ));
            }
            // eServerResponded, or eNoServersListedOnMasterServer.
            let r = if list.items.is_empty() { 2 } else { 0 };
            calls.push((
                Guard::List(*h, list.response, list.generation),
                Call::Complete(list.response, *h, r),
            ));
        }
        let done: Vec<i32> = st
            .queries
            .iter()
            .filter(|(_, q)| q.search == *search)
            .map(|(id, _)| *id)
            .collect();
        for id in done {
            let Some(q) = st.remove_query(id) else {
                continue;
            };
            let mut del = crate::sys::lock(&STATE.delivering);
            if del.len() >= MAX_BROWSER_QUERIES {
                del.remove(0);
            }
            del.push(id);
            drop(del);
            let found = results
                .iter()
                .find(|l| l.namespace == NS && matches_address(l, q.ip, q.port));
            let g = || Guard::Query(id);
            match q.kind {
                QueryKind::Ping => calls.push((
                    g(),
                    Call::Ping(q.response, found.map(|l| Box::new(item_of(l)))),
                )),
                QueryKind::Players => {
                    if let Some(l) = found {
                        for (_, score, name) in players_of(l) {
                            calls.push((g(), Call::Player(q.response, name, score as i32)));
                        }
                    }
                    calls.push((g(), Call::PlayersDone(q.response, found.is_some())));
                }
                QueryKind::Rules => {
                    if let Some(l) = found {
                        for a in l.attrs.iter().filter(|a| a.key.starts_with("r:")) {
                            calls.push((
                                g(),
                                Call::Rule(
                                    q.response,
                                    a.key.strip_prefix("r:").unwrap_or(&a.key).to_string(),
                                    a.value.text(),
                                ),
                            ));
                        }
                    }
                    calls.push((g(), Call::RulesDone(q.response, found.is_some())));
                }
            }
        }
    }
    run(calls);
}

/// Completes lists that have nothing to search. Runs from the game's dispatch.
pub fn finish_empty() {
    let handles: Vec<(usize, u64)> = std::mem::take(&mut *crate::sys::lock(&STATE.pending_empty));
    let mut calls = Vec::new();
    {
        let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
        for (h, generation) in handles {
            if let Some(l) = st.lists.get_mut(&h)
                && l.generation == generation
            {
                l.refreshing = false;
                if l.response != 0 {
                    calls.push((
                        Guard::List(h, l.response, generation),
                        Call::Complete(l.response, h, 2),
                    ));
                }
            }
        }
    }
    run(calls);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_server_index_returns_null_and_refresh_advances_guard_generation() {
        let resp = 0x1234usize;
        let h = start_list(ListKind::Favorites, Vec::new(), resp);
        {
            let mut st = crate::steam::lock_sdk(&STATE.inner, "steam.gs.inner");
            let l = st.lists.get_mut(&h).expect("list inserted");
            l.items.push(Box::new(item_of(&Lobby::new(NS))));
        }

        // SAFETY: `h` is a valid list handle inserted by `start_list`.
        assert!(unsafe { get_server_details(0, h, -1) }.is_null());
        // SAFETY: `h` is a valid list handle with one item at index 0.
        assert!(!unsafe { get_server_details(0, h, 0) }.is_null());
        assert!(Guard::List(h, resp, 0).holds());

        // SAFETY: `h` is a valid list handle inserted by `start_list`.
        unsafe { refresh_query(0, h) };
        assert!(
            !Guard::List(h, resp, 0).holds(),
            "old generation must not deliver after refresh"
        );
        assert!(Guard::List(h, resp, 1).holds());

        // SAFETY: `h` is a valid list handle inserted by `start_list`.
        unsafe { release_request(0, h) };
        crate::sys::lock(&STATE.pending_empty).retain(|(handle, _)| *handle != h);
    }

    #[test]
    fn start_query_returns_invalid_handle_without_response_or_lan() {
        assert_eq!(start_query(QueryKind::Ping, 0, 27015, 0), -1);
        assert_eq!(start_query(QueryKind::Ping, 0, 27015, 0x1234), -1);
    }
}
