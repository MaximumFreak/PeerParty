//! Additional unit tests for `launch` environment sync.

use super::*;

#[test]
fn sync_auto_accept_from_env_handles_unset_case_whitespace_and_values() {
    // Unset PEERPARTY_INVITES leaves prefs.auto_accept untouched in both directions.
    let empty = ChildEnv::default();
    let mut prefs_false = Prefs::default();
    sync_auto_accept_from_env(&mut prefs_false, &empty);
    assert!(!prefs_false.auto_accept);

    let mut prefs_true = Prefs {
        auto_accept: true,
        ..Prefs::default()
    };
    sync_auto_accept_from_env(&mut prefs_true, &empty);
    assert!(prefs_true.auto_accept);

    for val in ["auto", "accept", "on", "1", "lan", "  AUTO  ", "Lan"] {
        let mut env = ChildEnv::default();
        env.set(penv::INVITES, val);
        let mut prefs = Prefs::default();
        sync_auto_accept_from_env(&mut prefs, &env);
        assert!(prefs.auto_accept, "expected true for {val:?}");
    }

    for val in ["ask", "off", "0", "", "prompt"] {
        let mut env = ChildEnv::default();
        env.set(penv::INVITES, val);
        let mut prefs = Prefs {
            auto_accept: true,
            ..Prefs::default()
        };
        sync_auto_accept_from_env(&mut prefs, &env);
        assert!(!prefs.auto_accept, "expected false for {val:?}");
    }
}
