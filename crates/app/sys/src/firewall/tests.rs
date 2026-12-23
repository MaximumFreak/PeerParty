use super::*;

#[cfg(windows)]
use super::win::{NoWindow, REPORT_PIPE, RULES_KEY, Report, powershell, reg_values};

/// The elevated fix's reason reaches the launcher through its pipe, and nothing but
/// one of those pipes is written to.
#[cfg(windows)]
#[test]
fn a_failed_fix_says_why() {
    let r = Report::new().expect("pipe");
    assert_eq!(r.read(), None);
    assert!(report(&r.1, "Access is denied.\r\n"));
    assert_eq!(r.read().as_deref(), Some("Access is denied."));
    let file = std::env::temp_dir().join(format!("peerparty-report-{}.txt", std::process::id()));
    assert!(!report(&file.to_string_lossy(), "x"));
    assert!(!report(&format!(r"{}..\..\x", REPORT_PIPE), "x"));
    assert!(!file.exists());
}

fn none(s: &str) -> String {
    s.to_string()
}

fn rule(text: &str) -> Rule {
    parse("id", text, false, &none).unwrap()
}

const PRIVATE_ONLY: Profiles = Profiles {
    current: PRIVATE,
    enabled: ALL,
    block_all: 0,
    default_block: ALL,
};

#[test]
fn parses_what_windows_leaves_when_its_prompt_is_cancelled() {
    let r = rule(
        r"v2.10|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Private|App=C:\games\some game\game.exe|Name=game|Desc=game|",
    );
    assert_eq!(
        r,
        Rule {
            id: "id".into(),
            name: "game".into(),
            app: Some(r"c:\games\some game\game.exe".into()),
            allow: false,
            inbound: true,
            active: true,
            protocol: Some(6),
            profiles: PRIVATE,
            narrowed: false,
            policy: false,
        }
    );
    // No Profile: all of them; no Protocol: any; repeated Profile fields add up.
    let r = rule(r"v2.33|Action=Allow|Active=TRUE|Dir=In|App=C:\x.exe|Name=x|Defer=User|");
    assert_eq!((r.profiles, r.protocol, r.allow), (ALL, None, true));
    assert_eq!(
        rule(r"v2.10|Action=Allow|Dir=In|Profile=Domain|Profile=Public|App=C:\x.exe|").profiles,
        DOMAIN | PUBLIC
    );
    // Ports, a service or a package narrow it.
    assert!(rule(r"v2.33|Action=Allow|Active=FALSE|Dir=In|Protocol=17|LPort=3389|App=%SystemRoot%\system32\svchost.exe|Svc=termservice|").narrowed);
    assert!(parse("id", "not a rule", false, &none).is_none());
    assert!(parse("id", "v2.10|Active=TRUE|Dir=In|", false, &none).is_none());
}

#[cfg(windows)]
#[test]
fn expands_environment_variables_in_programs() {
    let e = |s: &str| s.replace("%SystemRoot%", r"C:\Windows");
    assert_eq!(
        parse(
            "id",
            r"v2.10|Action=Allow|Dir=In|App=%SystemRoot%\System32\x.exe|",
            false,
            &e
        )
        .unwrap()
        .app
        .as_deref(),
        Some(r"c:\windows\system32\x.exe")
    );
    // SAFETY of the test: only reads.
    let root = std::env::var("SystemRoot").unwrap_or_default();
    assert_eq!(expand_env(r"%SystemRoot%\a"), format!(r"{root}\a"));
    assert_eq!(
        expand_env("%PEERPARTY_NOT_SET_ANYWHERE%x"),
        "%PEERPARTY_NOT_SET_ANYWHERE%x"
    );
    assert_eq!(expand_env("50% off"), "50% off");
}

#[test]
fn a_block_rule_for_the_game_on_the_network_in_use_is_a_warning() {
    let rules = vec![
        rule(
            r"v2.10|Action=Block|Active=TRUE|Dir=In|Protocol=6|Profile=Private|App=C:\Games\Puzzler\puzzler.exe|Name=k|",
        ),
        rule(
            r"v2.10|Action=Block|Active=TRUE|Dir=In|Protocol=17|Profile=Private|App=C:\games\puzzler\PUZZLER.EXE|Name=k|",
        ),
        rule(
            r"v2.10|Action=Allow|Active=TRUE|Dir=In|Protocol=6|Profile=Public|App=c:\games\puzzler\puzzler.exe|Name=k|",
        ),
    ];
    let v = assess(
        &rules,
        Path::new(r"C:\GAMES\Puzzler\Puzzler.exe"),
        PRIVATE_ONLY,
    );
    assert_eq!(v.blocks.len(), 2);
    assert!(v.blocked());
    assert!(v.warning().unwrap().contains("Puzzler.exe"));
    assert!(v.note().is_none());
    // On a public network, those Private rules don't apply; the Public allow is only TCP.
    let public = Profiles {
        current: PUBLIC,
        ..PRIVATE_ONLY
    };
    let v = assess(&rules, Path::new(r"C:\Games\Puzzler\puzzler.exe"), public);
    assert!(!v.blocked());
    assert!(!v.allowed);
    assert!(v.note().is_some());
    // Another program's rule, a turned-off one, an outbound one, a port-narrowed one,
    // and one for another protocol don't count.
    let others = vec![
        rule(r"v2.10|Action=Block|Active=TRUE|Dir=In|App=C:\Games\Other\puzzler.exe|"),
        rule(r"v2.10|Action=Block|Active=FALSE|Dir=In|App=C:\Games\Puzzler\puzzler.exe|"),
        rule(r"v2.10|Action=Block|Active=TRUE|Dir=Out|App=C:\Games\Puzzler\puzzler.exe|"),
        rule(
            r"v2.10|Action=Block|Active=TRUE|Dir=In|LPort=27015|App=C:\Games\Puzzler\puzzler.exe|",
        ),
        rule(r"v2.10|Action=Block|Active=TRUE|Dir=In|Protocol=1|App=C:\Games\Puzzler\puzzler.exe|"),
    ];
    assert!(
        !assess(
            &others,
            Path::new(r"C:\Games\Puzzler\puzzler.exe"),
            PRIVATE_ONLY
        )
        .blocked()
    );
}

#[test]
fn block_beats_allow_and_allow_needs_tcp_and_udp() {
    let exe = Path::new(r"D:\g\game.exe");
    let allow = vec![
        rule(
            r"v2.10|Action=Allow|Active=TRUE|Dir=In|Protocol=6|Profile=Private|App=D:\g\game.exe|",
        ),
        rule(
            r"v2.10|Action=Allow|Active=TRUE|Dir=In|Protocol=17|Profile=Private|App=D:\g\game.exe|",
        ),
    ];
    let v = assess(&allow, exe, PRIVATE_ONLY);
    assert!(v.allowed && !v.blocked() && v.warning().is_none() && v.note().is_none());
    assert!(!assess(&allow[..1], exe, PRIVATE_ONLY).allowed);
    let mut both = allow.clone();
    both.push(rule(
        r"v2.10|Action=Block|Active=TRUE|Dir=In|App=D:\g\game.exe|",
    ));
    assert!(assess(&both, exe, PRIVATE_ONLY).blocked());
}

#[test]
fn firewall_off_or_open_by_default_or_shut_tight() {
    let exe = Path::new(r"D:\g\game.exe");
    let block = vec![rule(
        r"v2.10|Action=Block|Active=TRUE|Dir=In|App=D:\g\game.exe|",
    )];
    let off = Profiles {
        enabled: PUBLIC,
        ..PRIVATE_ONLY
    };
    let v = assess(&block, exe, off);
    assert!(!v.blocked() && v.allowed);
    let open = Profiles {
        default_block: PUBLIC,
        ..PRIVATE_ONLY
    };
    assert!(assess(&[], exe, open).allowed);
    let tight = Profiles {
        block_all: PRIVATE,
        ..PRIVATE_ONLY
    };
    let v = assess(&[], exe, tight);
    assert!(v.blocked() && v.warning().unwrap().contains("all incoming"));
}

#[test]
fn policy_rules_are_named_and_left_alone_by_the_fix() {
    let exe = Path::new(r"D:\g\game.exe");
    let rules = vec![
        parse(
            "gp",
            r"v2.10|Action=Block|Active=TRUE|Dir=In|App=D:\g\game.exe|",
            true,
            &none,
        )
        .unwrap(),
        parse(
            "mine",
            r"v2.10|Action=Block|Active=TRUE|Dir=In|Profile=Private|App=D:\g\game.exe|",
            false,
            &none,
        )
        .unwrap(),
        parse(
            "pub",
            r"v2.10|Action=Block|Active=TRUE|Dir=In|Profile=Public|App=D:\g\game.exe|",
            false,
            &none,
        )
        .unwrap(),
        parse(
            "old",
            r"v2.10|Action=Allow|Active=TRUE|Dir=In|App=D:\g\game.exe|Name=peerparty: game.exe|",
            false,
            &none,
        )
        .unwrap(),
        parse(
            "theirs",
            r"v2.10|Action=Allow|Active=TRUE|Dir=In|App=D:\g\game.exe|Name=game|",
            false,
            &none,
        )
        .unwrap(),
    ];
    let only_gp = assess(&rules[..1], exe, PRIVATE_ONLY);
    assert!(only_gp.warning().unwrap().contains("policy"));
    // Private and domain: the public-only block stays; public too: it goes.
    assert_eq!(
        plan(&rules, exe, PRIVATE | DOMAIN),
        (vec!["mine"], vec!["old"], 1)
    );
    assert_eq!(plan(&rules, exe, ALL).0, vec!["mine", "pub"]);
}

#[cfg(windows)]
#[test]
fn the_fix_script_quotes_and_names_profiles() {
    let s = fix_script(
        &["TCP Query User{X}c:\\it's\\game.exe"],
        &["old"],
        r"C:\it's\game.exe",
        PRIVATE | DOMAIN,
    );
    assert!(
        s.contains(r"Disable-NetFirewallRule -Name 'TCP Query User{X}c:\it''s\game.exe';"),
        "{s}"
    );
    assert!(s.contains("Remove-NetFirewallRule -Name 'old';"), "{s}");
    assert!(
        s.contains(r"-Program 'C:\it''s\game.exe' -Protocol TCP -Profile Domain,Private"),
        "{s}"
    );
    assert!(
        s.contains(
            r"-Program 'C:\it''s\game.exe' -Protocol UDP -Profile Domain,Private | Out-Null"
        ),
        "{s}"
    );
    assert!(!s.ends_with(';'), "{s}");
    assert!(s.contains("-DisplayName 'peerparty: game.exe'"), "{s}");
    let s = fix_script(&[], &[], r"C:\g.exe", ALL);
    assert!(
        !s.contains("Disable-")
            && !s.contains("Remove-")
            && s.contains("-Profile Domain,Private,Public"),
        "{s}"
    );
    // A rule named after a path with brackets means that rule, not a pattern.
    let s = fix_script(
        &[r"TCP Query User{X}c:\games\some game [v1.2]\game.exe"],
        &[],
        r"C:\Games\Some Game [v1.2]\game.exe",
        PRIVATE,
    );
    assert!(s.contains(r"Disable-NetFirewallRule -Name 'TCP Query User{X}c:\games\some game `[v1.2`]\game.exe';"), "{s}");
    assert!(
        s.contains(r"-Program 'C:\Games\Some Game [v1.2]\game.exe'"),
        "{s}"
    );
}

/// Runs `script` in Windows PowerShell the way the fix does; what it printed.
#[cfg(windows)]
fn run_ps(script: &str) -> String {
    let out = std::process::Command::new(powershell())
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags_no_window()
        .output()
        .expect("Windows PowerShell runs");
    assert!(
        out.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// What PowerShell itself makes of our quoting: every string comes back as it went
/// in, as one string. The typographic quotes are the point: PowerShell ends a
/// single-quoted string at those too, and a path with one would otherwise run
/// whatever followed it, as administrator.
#[cfg(windows)]
#[test]
fn powershell_reads_quoted_strings_back_whole() {
    assert!(powershell().is_file(), "{}", powershell().display());
    let nasty = [
        "it's",
        "a\u{2019}; exit 7; \u{2019}b",
        "\u{2018}\u{201A}\u{201B}''\u{2019}",
        "C:\\Games\\Fran\u{2019}s $(exit 9) `Games` [v1]\\game.exe",
        "two \"double\" quotes",
    ];
    for s in nasty {
        // As UTF-16 code units, so the console's code page has no say.
        let got = run_ps(&format!("([int[]][char[]]{}) -join ','", ps_quote(s)));
        let units: Vec<u16> = got
            .split(',')
            .filter(|n| !n.is_empty())
            .map(|n| n.parse().unwrap())
            .collect();
        assert_eq!(String::from_utf16_lossy(&units), s);
    }
}

/// `-Name` takes wildcards: an escaped name matches itself and nothing else.
#[cfg(windows)]
#[test]
fn powershell_takes_escaped_rule_names_literally() {
    for (pattern, text, matches) in [
        ("a[bc]d", "a[bc]d", true),
        ("a[bc]d", "abd", false),
        ("x*y?z`", "x*y?z`", true),
        ("x*y", "xAAy", false),
    ] {
        let got = run_ps(&format!(
            "{} -like {}",
            ps_quote(text),
            ps_literal_name(pattern)
        ));
        assert_eq!(got == "True", matches, "{text} -like {pattern}: {got}");
    }
}

/// This PC's own firewall, read only (no rule is changed): the parser takes every
/// rule the store has, and the profile read agrees with what PowerShell says.
#[cfg(windows)]
#[test]
fn reads_this_pcs_firewall() {
    let rules = rules();
    let total = reg_values(RULES_KEY).len();
    assert!(
        total == 0 || rules.len() * 10 >= total * 9,
        "{} of {total} rules parsed",
        rules.len()
    );
    let p = profiles();
    assert!(p.current != 0 && p.current & !ALL == 0, "{p:?}");
}
