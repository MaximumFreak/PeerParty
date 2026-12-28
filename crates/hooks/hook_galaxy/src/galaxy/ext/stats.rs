//! `IStats` implementation split from `ext.rs`.

use super::*;

fn achievement_at(index: u32) -> String {
    with_stats(|st| {
        st.achievements
            .keys()
            .nth(index as usize)
            .cloned()
            .unwrap_or_default()
    })
}

fn stored(listener: usize, reset: bool) {
    let (snapshot, unlocked) = with_stats(|st| {
        if reset {
            let keep: Vec<String> = st.achievements.keys().cloned().collect();
            *st = Stats {
                loaded: true,
                ..Default::default()
            };
            for k in keep {
                st.achievements.insert(k, 0);
            }
        }
        (st.clone(), std::mem::take(&mut st.unlocked))
    });
    let ok = save(&snapshot);
    if !ok {
        log!("galaxy stats: couldn't write them to disk");
    }
    for a in &unlocked {
        log!("galaxy achievement unlocked: {a}");
        crate::ipc::note_notice(peerparty_protocol::ipc::Notice::achievement(a));
    }
    notify(STATS_AND_ACHIEVEMENTS_STORE, listener, |l| {
        virt!(l, 1, fn());
    });
    if !unlocked.is_empty() {
        let names: Vec<CString> = unlocked.iter().map(|a| owned(a)).collect();
        notify(ACHIEVEMENT_CHANGE, 0, move |l| {
            for n in &names {
                virt!(l, 1, fn(*const c_char), n.as_ptr());
            }
        });
    }
}

// Leaderboards live on GOG's servers: every request fails as if offline.

fn leaderboard_fail(
    name: *const c_char,
    event: &'static str,
    listener: usize,
    call: impl Fn(usize, *const c_char) + Send + 'static,
) {
    ours();
    crate::log_gap!("galaxy", "leaderboards (answered as offline)");
    let n = owned(&s(name));
    notify(event, listener, move |l| call(l, n.as_ptr()));
}

fn entries_failed(name: *const c_char, listener: usize) {
    leaderboard_fail(name, LEADERBOARD_ENTRIES_RETRIEVE, listener, |l, p| {
        virt!(l, 2, fn(*const c_char, u32), p, ENTRIES_CONNECTION_FAILURE);
    });
}

fn score_failed(name: *const c_char, score: i32, listener: usize) {
    leaderboard_fail(name, LEADERBOARD_SCORE_UPDATE, listener, move |l, p| {
        virt!(
            l,
            2,
            fn(*const c_char, i32, u32),
            p,
            score,
            SCORE_CONNECTION_FAILURE
        );
    });
}

fn leaderboard_failed(name: *const c_char, listener: usize) {
    leaderboard_fail(name, LEADERBOARD_RETRIEVE, listener, |l, p| {
        virt!(l, 2, fn(*const c_char, u32), p, STATS_CONNECTION_FAILURE);
    });
}

vtable_group! {
    pub fn stats() {
        "RequestUserStatsAndAchievements~1" => request_stats_1;
        "StoreStatsAndAchievements~0" => store_stats_0;
        "ResetStatsAndAchievements~0" => reset_stats_0;
        "RequestLeaderboards~0" => request_leaderboards_0;
        "RequestLeaderboardEntriesGlobal~3" => entries_global_3;
        "RequestLeaderboardEntriesAroundUser~4" => entries_around_4;
        "RequestLeaderboardEntriesForUsers~3" => entries_for_users_3;
        "SetLeaderboardScore~3" => set_score_3;
        "SetLeaderboardScoreWithDetails~5" => set_score_details_5;
        "FindLeaderboard~1" => find_leaderboard_1;
        "FindOrCreateLeaderboard~4" => find_or_create_leaderboard_4;
        "RequestUserTimePlayed~1" => request_time_played_1;

        "RequestUserStatsAndAchievements" fn request_stats(_this: usize, user: Gid, listener: usize) {
            ours();
            let id = if is_me(user) { my_id() } else { gid(user) };
            with_stats(|_| ());
            notify(USER_STATS_AND_ACHIEVEMENTS_RETRIEVE, listener, move |l| virt!(l, 1, fn(Gid), by_value(&id)));
        }
        "GetStatInt" fn get_stat_int(_this: usize, name: *const c_char, user: Gid) -> i32 {
            ours();
            if !is_me(user) {
                return 0;
            }
            let n = s(name);
            with_stats(|st| st.ints.get(&n).copied().unwrap_or(0))
        }
        "GetStatFloat" fn get_stat_float(_this: usize, name: *const c_char, user: Gid) -> f32 {
            ours();
            if !is_me(user) {
                return 0.0;
            }
            let n = s(name);
            with_stats(|st| {
                st.floats.get(&n).copied().or_else(|| st.rates.get(&n).map(|(c, l)| if *l > 0.0 { (c / l) as f32 } else { 0.0 })).unwrap_or(0.0)
            })
        }
        "SetStatInt" fn set_stat_int(_this: usize, name: *const c_char, value: i32) {
            ours();
            let n = s(name);
            with_stats(|st| st.ints.insert(n, value));
        }
        "SetStatFloat" fn set_stat_float(_this: usize, name: *const c_char, value: f32) {
            ours();
            let n = s(name);
            with_stats(|st| st.floats.insert(n, value));
        }
        "UpdateAvgRateStat" fn update_avg_rate(_this: usize, name: *const c_char, count: f32, length: f64) {
            ours();
            let n = s(name);
            with_stats(|st| {
                let r = st.rates.entry(n).or_insert((0.0, 0.0));
                r.0 += count as f64;
                r.1 += length;
            });
        }
        "GetAchievementsNumber" fn achievements_number(_this: usize) -> u32 { ours(); with_stats(|st| st.achievements.len() as u32) }
        "GetAchievementName" fn achievement_name(_this: usize, index: u32) -> *const c_char { ours(); c_str(&achievement_at(index)) }
        "GetAchievementNameCopy" fn achievement_name_copy(_this: usize, index: u32, buf: *mut c_char, len: u32) {
            ours();
            copy_out(&achievement_at(index), buf, len);
        }
        "GetAchievement" fn get_achievement(_this: usize, name: *const c_char, unlocked: *mut bool, time: *mut u32, user: Gid) {
            ours();
            let n = s(name);
            let t = if is_me(user) { with_stats(|st| st.achievements.get(&n).copied().unwrap_or(0)) } else { 0 };
            // SAFETY: caller provides writable `unlocked` and `time` out-pointers when non-null.
            unsafe {
                if !unlocked.is_null() {
                    *unlocked = t != 0;
                }
                if !time.is_null() {
                    *time = t;
                }
            }
        }
        "SetAchievement" fn set_achievement(_this: usize, name: *const c_char) {
            ours();
            let n = s(name);
            with_stats(|st| {
                let t = st.achievements.entry(n.clone()).or_insert(0);
                if *t == 0 {
                    *t = now().max(1);
                    st.unlocked.push(n);
                }
            });
        }
        "ClearAchievement" fn clear_achievement(_this: usize, name: *const c_char) {
            ours();
            let n = s(name);
            with_stats(|st| {
                st.achievements.insert(n.clone(), 0);
                st.unlocked.retain(|u| *u != n);
            });
        }
        "StoreStatsAndAchievements" fn store_stats(_this: usize, listener: usize) { ours(); stored(listener, false) }
        "ResetStatsAndAchievements" fn reset_stats(_this: usize, listener: usize) { ours(); stored(listener, true) }
        "GetAchievementDisplayName" | "GetLeaderboardDisplayName" fn same_name(_this: usize, name: *const c_char) -> *const c_char { ours(); c_str(&s(name)) }
        "GetAchievementDisplayNameCopy" | "GetLeaderboardDisplayNameCopy" fn same_name_copy(_this: usize, name: *const c_char, buf: *mut c_char, len: u32) { ours(); copy_out(&s(name), buf, len) }
        "GetAchievementDescription" fn empty_for_name(_this: usize, _name: *const c_char) -> *const c_char { ours(); c_str("") }
        "GetAchievementDescriptionCopy" fn empty_for_name_copy(_this: usize, _name: *const c_char, buf: *mut c_char, len: u32) { ours(); copy_out("", buf, len) }
        "IsAchievementVisible" | "IsAchievementVisibleWhileLocked" fn yes_for_name(_this: usize, _name: *const c_char) -> bool { ours(); true }
        "GetLeaderboardSortMethod" | "GetLeaderboardDisplayType" | "GetLeaderboardEntryCount" fn zero_for_name(_this: usize, _name: *const c_char) -> u32 { ours(); 0 }
        "RequestLeaderboards" fn request_leaderboards(_this: usize, listener: usize) {
            ours();
            crate::log_gap!("galaxy", "leaderboards (answered as offline)");
            notify(LEADERBOARDS_RETRIEVE, listener, |l| virt!(l, 2, fn(u32), STATS_CONNECTION_FAILURE));
        }
        "RequestLeaderboardEntriesGlobal" fn entries_global(_this: usize, name: *const c_char, _start: u32, _end: u32, listener: usize) { entries_failed(name, listener) }
        "RequestLeaderboardEntriesAroundUser" fn entries_around(_this: usize, name: *const c_char, _before: u32, _after: u32, _user: Gid, listener: usize) { entries_failed(name, listener) }
        "RequestLeaderboardEntriesForUsers" fn entries_for_users(_this: usize, name: *const c_char, _users: *const u64, _count: u32, listener: usize) { entries_failed(name, listener) }
        "GetRequestedLeaderboardEntry" fn requested_entry(_this: usize, _index: u32, rank: *mut u32, score: *mut i32, user: *mut u64) {
            ours();
            // SAFETY: caller provides writable `rank`, `score`, and `user` out-pointers when non-null.
            unsafe {
                for p in [rank, score as *mut u32] {
                    if !p.is_null() {
                        *p = 0;
                    }
                }
                if !user.is_null() {
                    *user = 0;
                }
            }
        }
        "GetRequestedLeaderboardEntryWithDetails" fn requested_entry_details(_this: usize, index: u32, rank: *mut u32, score: *mut i32, _details: *mut u8, _size: u32, out: *mut u32, user: *mut u64) {
            // SAFETY: forwards caller out-pointers verbatim to `requested_entry`.
            unsafe { requested_entry(_this, index, rank, score, user) };
            if !out.is_null() {
                // SAFETY: caller provides a writable `u32` out-pointer when non-null.
                unsafe { *out = 0 };
            }
        }
        "SetLeaderboardScore" fn set_score(_this: usize, name: *const c_char, score: i32, _force: bool, listener: usize) { score_failed(name, score, listener) }
        "SetLeaderboardScoreWithDetails" fn set_score_details(_this: usize, name: *const c_char, score: i32, _details: *const u8, _size: u32, _force: bool, listener: usize) {
            score_failed(name, score, listener);
        }
        "FindLeaderboard" fn find_leaderboard(_this: usize, name: *const c_char, listener: usize) { leaderboard_failed(name, listener) }
        "FindOrCreateLeaderboard" fn find_or_create_leaderboard(_this: usize, name: *const c_char, _display: *const c_char, _sort: *const u32, _kind: *const u32, listener: usize) {
            leaderboard_failed(name, listener);
        }
        "RequestUserTimePlayed" fn request_time_played(_this: usize, user: Gid, listener: usize) {
            ours();
            let id = if is_me(user) { my_id() } else { gid(user) };
            notify(USER_TIME_PLAYED_RETRIEVE, listener, move |l| virt!(l, 1, fn(Gid), by_value(&id)));
        }
        "GetUserTimePlayed" fn time_played(_this: usize, _user: Gid) -> u32 { ours(); 0 }
    }
}

legacy_forward! {
    fn request_stats_1(user: Gid) => request_stats(..., 0);
    fn store_stats_0() => store_stats(..., 0);
    fn reset_stats_0() => reset_stats(..., 0);
    fn request_leaderboards_0() => request_leaderboards(..., 0);
    fn entries_global_3(name: *const c_char, start: u32, end: u32) => entries_global(..., 0);
    fn entries_around_4(name: *const c_char, before: u32, after: u32, user: Gid) => entries_around(..., 0);
    fn entries_for_users_3(name: *const c_char, users: *const u64, count: u32) => entries_for_users(..., 0);
    fn set_score_3(name: *const c_char, score: i32, force: bool) => set_score(..., 0);
    fn set_score_details_5(name: *const c_char, score: i32, details: *const u8, size: u32, force: bool) => set_score_details(..., 0);
    fn find_leaderboard_1(name: *const c_char) => find_leaderboard(..., 0);
    /// The sort method and display type went by reference in 1.70 and by value from
    /// 1.72: pointer-sized either way, and not read.
    fn find_or_create_leaderboard_4(this: usize, name: *const c_char, display: *const c_char, _sort: usize, _kind: usize) => find_or_create_leaderboard(this, name, display, std::ptr::null(), std::ptr::null(), 0);
    fn request_time_played_1(user: Gid) => request_time_played(..., 0);
}
