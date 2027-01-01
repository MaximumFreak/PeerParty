use super::*;
use peerparty_base::pattern::Pattern;

const RENDERER_TAGS: &[&str] = &[r"(dx|d3d)(9|10|11|12)", r"vulkan", r"vk"];
const OLD_RENDERER_TAGS: &[&str] = &[r"(dx|d3d)(9|10|11)"];

/// Original pattern definitions retained in tests to verify exact behavioral equivalence.
const UTILITY_NAMES: &[&str] = &[
    r"unins\d*",
    r"uninstall.*",
    r".*crash[ _-]?(handler|report|pad|uploader|sender|dump|rpt).*",
    r"dxsetup",
    r"dxwebsetup",
    r"dsetup",
    r"vc_?redist.*",
    r"vcredist.*",
    r"dotnet.*",
    r"ndp\d.*",
    r"netfx.*",
    r"windowsdesktop-runtime.*",
    r"physx.*",
    r"oalinst",
    r"ue[345]?prereqsetup.*",
    r"easyanticheat_(eos_)?setup",
    r"7z.*",
    r"dosbox.*",
];

const MAIN_NOT_EXTRA: &[&str] = &[
    r"(.*[ _-])?(setup|installer)([ _-].*)?",
    r"(.*[ _-])?(updater|patcher)(64)?",
    r".*redist.*",
    r"directx.*",
    r"visualc.*",
    r"xnafx.*",
    r"crs-.*",
    r".*breakpad.*",
    r".*language[ ._-]?(changer|select(or)?|setup).*",
    r".*selector",
    r".*webhelper.*",
    r".*subprocess.*",
    r".*overlay.*",
    r".*injector.*",
    r".*bootstrap.*",
    r".*mod ?manager.*",
    r".*artbook.*",
    r"pbsvc.*",
    r"eacoreserver",
    r"eaproxyinstaller",
    r"eaappinstaller.*",
    r"activationui",
    r"cleanup",
    r"touchup",
    r"battle\.net-setup.*",
    r"blizzardbrowser",
    r"ubisoftgamelauncher.*",
    r"ubisoftconnectinstaller.*",
    r"uplaybrowser",
    r"installermessage",
    r"patchprogress",
    r"dxwnd.*",
    r"gamingrepair.*",
    r"netimguiserver",
    r"cdb",
];

const REDIST_DIRS: &[&str] = &[
    r"_?commonredist",
    r"redist",
    r"redistributables?",
    r"_redist",
    r"_?redsit",
    r"directx",
    r"vcredist",
    r"vc_?redist",
    r"dotnet",
    r"\.net",
    r"physx",
    r"prerequisites",
    r"prereqs?",
    r"support",
    r"__installer",
    r"installers?",
    r"_installer",
    r"__macosx",
    r"artbook",
    r"gamingrepair",
];

const COMPAT_DIRS: &[&str] = &[r"compat(ibility)?", r"legacy"];

const TOOL_NAMES: &[&str] = &[
    r".*(editor|toolkit|tools?|packager|packer|unpacker|modkit|devkit|sdk|uploader|converter|compiler|configurator|config|settings|benchmark|server)([ _-]?(64|32|x64|x86))?",
    r".*(map|level|world)[ _-]?(maker|builder)([ _-]?(64|32|x64|x86))?",
];

fn whole_pattern(names: &[&[&str]], suffix: &str) -> Pattern {
    let all: Vec<&str> = names.iter().flat_map(|n| n.iter().copied()).collect();
    Pattern::new(&format!("(?i)^({}){suffix}$", all.join("|")))
}

/// The rules as built, against the regex crate's reading of the same patterns.
#[test]
fn rules_match_like_regex() {
    let all: Vec<&str> = [UTILITY_NAMES, MAIN_NOT_EXTRA]
        .iter()
        .flat_map(|n| n.iter().copied())
        .collect();
    let main_not = regex::Regex::new(&format!(r"(?i)^({})\.exe$", all.join("|"))).unwrap();
    let dirs = regex::Regex::new(&format!("(?i)^({})$", REDIST_DIRS.join("|"))).unwrap();
    let compat = regex::Regex::new(&format!("(?i)^({})$", COMPAT_DIRS.join("|"))).unwrap();
    let tool = regex::Regex::new(&format!("(?i)^({})$", TOOL_NAMES.join("|"))).unwrap();
    let renderer = regex::Regex::new(&format!(
        r"(?i)[ _.-]?({})(?P<sep>$|[ _.-])",
        RENDERER_TAGS.join("|")
    ))
    .unwrap();
    let names = [
        "unins000.exe",
        "UnityCrashHandler64.exe",
        "game.exe",
        "Game_dx11.exe",
        "setup.exe",
        "my setup tool.exe",
        "dxwnd.exe",
        "cdb.exe",
        "cdbx.exe",
        "Overlay64.exe",
        "GameLauncher.exe",
        "Battle.net-Setup.exe",
        "redist",
        "_CommonRedist",
        "Support",
        "supporting",
        "__MACOSX",
        "compat",
        "Compatibility",
        "legacy",
        "game_dx11_vk",
        "Game-D3D12",
        "game.vulkan.x",
        "dx9",
        "game dx10 ",
        "game_dx13",
        "game__dx11",
        "über_dx11",
        "日本_dx9",
        "pbsvc_r.exe",
        "Touchup.exe",
        "",
        "EDITOR",
        "MK2Toolkit",
        "Map Maker x64",
        "LevelBuilder_64",
        "DedicatedServer",
        "Settings",
        "tool",
        "mk2",
    ];
    for n in names {
        assert_eq!(is_main_not(n), main_not.is_match(n), "main-not {n:?}");
        assert_eq!(is_not_game_dir(n), dirs.is_match(n), "dir {n:?}");
        assert_eq!(is_compat_dir(n), compat.is_match(n), "compat {n:?}");
        assert_eq!(is_tool(n), tool.is_match(n), "tool {n:?}");
        assert_eq!(
            without_tags(n),
            renderer.replace_all(n, "${sep}"),
            "tags {n:?}"
        );
    }
}

#[test]
fn direct_matchers_match_original_patterns_exactly() {
    let orig_main_not = whole_pattern(&[UTILITY_NAMES, MAIN_NOT_EXTRA], r"\.exe");
    let orig_dir = whole_pattern(&[REDIST_DIRS], "");
    let orig_compat = whole_pattern(&[COMPAT_DIRS], "");
    let orig_tool = whole_pattern(&[TOOL_NAMES], "");

    let main_not_cases = [
        // Empty, non-.exe, weird extensions, newlines, Unicode
        "",
        ".exe",
        ".EXE",
        "a",
        "game",
        "game.exe.bak",
        "game.dll",
        "SETUP",
        "unins000",
        "crashhandler.exe\n",
        "my\ncrashhandler.exe",
        "setup\ngame.exe",
        "über_setup.exe",
        "日本語.exe",
        "日本語_crash_report.exe",
        "some_long_application_binary_win64.exe",
        "my_super_long_app_prefix_modmanager_tool.exe",
        // UTILITY_NAMES branches
        "unins.exe",
        "unins0.exe",
        "UNINS000.EXE",
        "unins000x.exe",
        "uninsX.exe",
        "myunins000.exe",
        "uninstall.exe",
        "UnInstall_Game.exe",
        "my_uninstall.exe",
        "crashhandler.exe",
        "crash_handler.exe",
        "crash-report.exe",
        "crash pad.exe",
        "crashuploader.exe",
        "crash_sender.exe",
        "crashdump.exe",
        "crashrpt.exe",
        "my_crash_fix_crashhandler.exe",
        "crash_test_crash_rpt_x64.exe",
        "crash_only.exe",
        "crashtest.exe",
        "crash__handler.exe",
        "dxsetup.exe",
        "DXSETUP.EXE",
        "dxsetup2.exe",
        "dxwebsetup.exe",
        "dxwebsetup_x64.exe",
        "dsetup.exe",
        "dsetup32.exe",
        "vcredist.exe",
        "vc_redist.x64.exe",
        "VC_REDIST_X86.exe",
        "vc__redist.exe",
        "vc-redist.exe",
        "my_vcredist.exe",
        "dotnet.exe",
        "DotNetFx40.exe",
        "ndp4.exe",
        "ndp48-x86-x64.exe",
        "ndp.exe",
        "ndpx.exe",
        "netfx.exe",
        "netfx_setup.exe",
        "windowsdesktop-runtime.exe",
        "windowsdesktop-runtime-8.0.exe",
        "physx.exe",
        "PhysX_9.19.exe",
        "oalinst.exe",
        "oalinst2.exe",
        "ueprereqsetup.exe",
        "ue3prereqsetup_x64.exe",
        "UE4PrereqSetup_x64.exe",
        "ue5prereqsetup.exe",
        "ue6prereqsetup.exe",
        "ue45prereqsetup.exe",
        "easyanticheat_setup.exe",
        "easyanticheat_eos_setup.exe",
        "EasyAntiCheat_Setup.exe",
        "easyanticheat_eos_setup2.exe",
        "easyanticheat_other_setup.exe",
        "7z.exe",
        "7za.exe",
        "7zFM.exe",
        "dosbox.exe",
        "DOSBox-0.74.exe",
        // MAIN_NOT_EXTRA branches
        "setup.exe",
        "SETUP_GAME.exe",
        "game_setup.exe",
        "game-setup-v2.exe",
        "game setup .exe",
        "setupgame.exe",
        "gamesetup.exe",
        "setupx_setup.exe",
        "setup_something_setup.exe",
        "installer.exe",
        "Game_Installer_v2.exe",
        "installer_foo.exe",
        "installergame.exe",
        "installerx-installer.exe",
        "updater.exe",
        "updater64.exe",
        "my_updater.exe",
        "my-updater64.exe",
        "my updater.exe",
        "myupdater.exe",
        "myupdater64.exe",
        "updater_v2.exe",
        "updater32.exe",
        "updater6464.exe",
        "patcher.exe",
        "patcher64.exe",
        "Game-Patcher.exe",
        "game_patcher64.exe",
        "gamepatcher.exe",
        "patcher_foo.exe",
        "my_redist_tool.exe",
        "directx.exe",
        "DirectX_EndUser.exe",
        "my_directx.exe",
        "visualc.exe",
        "VisualCpp.exe",
        "xnafx.exe",
        "xnafx40_redist.exe",
        "crs-.exe",
        "crs-handler.exe",
        "crs.exe",
        "breakpad.exe",
        "my_breakpad_client.exe",
        "languagechanger.exe",
        "language.changer.exe",
        "language_select.exe",
        "language-selector.exe",
        "language setup.exe",
        "my_language_foo_language_setup.exe",
        "language__changer.exe",
        "language_none.exe",
        "language.exe",
        "selector.exe",
        "myselector.exe",
        "selector_foo.exe",
        "webhelper.exe",
        "steamwebhelper_x64.exe",
        "subprocess.exe",
        "my_subprocess_2.exe",
        "overlay.exe",
        "GameOverlay64.exe",
        "injector.exe",
        "my_injector.exe",
        "bootstrap.exe",
        "AppBootstrapper.exe",
        "modmanager.exe",
        "mod manager.exe",
        "Mod Manager v1.exe",
        "mod_manager.exe",
        "mod  manager.exe",
        "artbook.exe",
        "Digital_Artbook.exe",
        "pbsvc.exe",
        "pbsvc_game.exe",
        "eacoreserver.exe",
        "EACoreServer.exe",
        "eacoreserver2.exe",
        "eaproxyinstaller.exe",
        "eaproxyinstaller2.exe",
        "eaappinstaller.exe",
        "EAappInstaller_123.exe",
        "activationui.exe",
        "activationui2.exe",
        "cleanup.exe",
        "cleanup2.exe",
        "touchup.exe",
        "touchup_x64.exe",
        "battle.net-setup.exe",
        "Battle.net-Setup-enUS.exe",
        "battlexnet-setup.exe",
        "blizzardbrowser.exe",
        "blizzardbrowser2.exe",
        "ubisoftgamelauncher.exe",
        "UbisoftGameLauncher64.exe",
        "ubisoftconnectinstaller.exe",
        "UbisoftConnectInstaller_v2.exe",
        "uplaybrowser.exe",
        "uplaybrowser2.exe",
        "installermessage.exe",
        "installermessage2.exe",
        "patchprogress.exe",
        "patchprogress2.exe",
        "dxwnd.exe",
        "dxwnd_2.exe",
        "gamingrepair.exe",
        "GamingRepairProgram.exe",
        "netimguiserver.exe",
        "netimguiserver2.exe",
        "cdb.exe",
        "CDB.EXE",
        "cdbx.exe",
    ];
    let long_nomatch = format!("{}.exe", "a".repeat(116));
    for case in main_not_cases
        .iter()
        .copied()
        .chain(std::iter::once(long_nomatch.as_str()))
    {
        assert_eq!(
            is_main_not(case),
            orig_main_not.is_match(case),
            "is_main_not mismatch for {case:?}"
        );
    }

    let dir_cases = [
        "",
        "commonredist",
        "_CommonRedist",
        "__commonredist",
        "redist",
        "REDIST",
        "redistributable",
        "Redistributables",
        "redistributabless",
        "_redist",
        "redsit",
        "_redsit",
        "directx",
        "vcredist",
        "vc_redist",
        "vc__redist",
        "dotnet",
        ".net",
        ".NET",
        "xnet",
        "physx",
        "prerequisites",
        "prereq",
        "prereqs",
        "prereqss",
        "support",
        "supporting",
        "__installer",
        "installer",
        "Installers",
        "_installer",
        "__macosx",
        "artbook",
        "gamingrepair",
        "bin",
        "x64",
        "redist\n",
    ];
    for case in dir_cases {
        assert_eq!(
            is_not_game_dir(case),
            orig_dir.is_match(case),
            "is_not_game_dir mismatch for {case:?}"
        );
    }

    let compat_cases = [
        "",
        "compat",
        "COMPAT",
        "compatibility",
        "Compatibility",
        "compat2",
        "mycompat",
        "legacy",
        "LEGACY",
        "legacy_bin",
        "compat\n",
    ];
    for case in compat_cases {
        assert_eq!(
            is_compat_dir(case),
            orig_compat.is_match(case),
            "is_compat_dir mismatch for {case:?}"
        );
    }

    let tool_cases = [
        "",
        "game",
        "MK2",
        "editor",
        "LevelEditor",
        "EDITOR_64",
        "Editor x64",
        "Editor-x86",
        "Editor32",
        "Editor64x",
        "MK2Toolkit",
        "tool",
        "tools",
        "tools_x64",
        "packager",
        "packer",
        "unpacker",
        "modkit",
        "devkit",
        "sdk",
        "uploader",
        "converter",
        "compiler",
        "configurator",
        "config",
        "settings",
        "benchmark",
        "server",
        "DedicatedServer",
        "DedicatedServer64",
        "mapmaker",
        "Map Maker",
        "map_maker_x64",
        "map-maker-32",
        "map__maker",
        "levelbuilder",
        "Level Builder 64",
        "world_builder_x86",
        "world-maker",
        "my_map_maker_x64",
        "maker",
        "builder",
        "x64",
        "64",
        "editor\n",
        "my\neditor",
    ];
    for case in tool_cases {
        assert_eq!(
            is_tool(case),
            orig_tool.is_match(case),
            "is_tool mismatch for {case:?}"
        );
    }
}

fn orig_without_tags(pattern: &Pattern, name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut from = 0;
    while let Some((start, end)) = pattern.find(name, from) {
        out.push_str(&name[from..start]);
        let last = name.as_bytes()[end - 1];
        if b" _.-".contains(&last) {
            out.push(last as char);
        }
        from = end;
    }
    out.push_str(&name[from..]);
    out
}

#[test]
fn renderer_tags_match_original_patterns_exactly() {
    let orig_renderer = Pattern::new(&format!(
        r"(?i)[ _.-]?({})(?P<sep>$|[ _.-])",
        RENDERER_TAGS.join("|")
    ));
    let orig_old = Pattern::new(&format!(
        r"(?i)[ _.-]?({})(?P<sep>$|[ _.-])",
        OLD_RENDERER_TAGS.join("|")
    ));

    let cases = [
        // Empty and plain names
        "",
        "game",
        "App",
        "Win64",
        "shipping",
        "a",
        "d",
        "v",
        "dx",
        "d3d",
        "vulka",
        "vulk",
        // Standalone tags
        "dx9",
        "dx10",
        "dx11",
        "dx12",
        "d3d9",
        "d3d10",
        "d3d11",
        "d3d12",
        "vulkan",
        "vk",
        // Mixed case
        "DX9",
        "Dx10",
        "dX11",
        "DX12",
        "D3D9",
        "d3D10",
        "D3d11",
        "d3D12",
        "Vulkan",
        "VULKAN",
        "Vk",
        "vK",
        "VK",
        // Invalid / partial versions and trailing non-separators
        "dx1",
        "d3d1",
        "dx8",
        "dx13",
        "d3d8",
        "d3d13",
        "dx100",
        "dx110",
        "dx120",
        "d3d11x",
        "game_dx1",
        "game_d3d1",
        "game_dx11x",
        "game_dx12x",
        "game_vulkanx",
        "game_vkx",
        "game_dx11vk",
        "game_dx11d3d12",
        "dx11_foo",
        "dx11foo",
        "vkfoo",
        "vulkanfoo",
        // Separators: space, underscore, dot, hyphen
        "_dx11_",
        " dx11 ",
        ".dx11.",
        "-dx11-",
        "_dx11",
        "dx11_",
        ".vk",
        "vk.",
        " game-dx11",
        "game.d3d10.shipping",
        "game-d3d11-shipping",
        "game_d3d12_win64",
        "game vulkan x64",
        "game.vk-release",
        // Overlapping and consecutive tags / separators
        "game_dx11_vk",
        "game-dx11-vk",
        "game__vk_",
        "game__dx11__",
        "game._dx11-.vk_",
        "dx9_dx10_dx11_dx12_vulkan_vk",
        "d3d9-d3d10-d3d11-d3d12",
        "_dx11_dx12_",
        "__d3d11__vulkan__",
        "dx11 dx11",
        "dx11_dx11",
        "game_dx11_dx11_vk",
        "game_dx12_dx11",
        "game_vulkan_dx9",
        "game_dx9_vulkan",
        "game_dx11x_dx11",
        "game_vk_vulkan",
        "game_vulkan_vk",
        // Separator edge cases
        " ",
        "_",
        ".",
        "-",
        "__",
        " _.-",
        " _dx11",
        "dx11_ ",
        "dx11..",
        "dx11--",
        // Non-ASCII UTF-8 bytes before, between, and after tags
        "über_dx11",
        "über_dx11_日本語",
        "日本_dx9",
        "日本語_d3d11-vk",
        "café.vulkan.x64",
        "game_dx11é",
        "game_dx11日",
        "game_vk日",
        "é_dx11_é",
        "🎮_d3d10_🎮",
        "🎮dx12",
        "no_tag_héllo_世界",
    ];

    for case in cases {
        assert_eq!(
            without_tags(case),
            orig_without_tags(&orig_renderer, case),
            "without_tags mismatch for {case:?}"
        );
        assert_eq!(
            has_old_renderer_tag(case),
            orig_old.is_match(case),
            "has_old_renderer_tag mismatch for {case:?}"
        );
    }
}

/// Every pattern shape the rules use, against the regex crate's answers.
#[test]
fn pattern_matches_like_regex() {
    let patterns = [
        r"(?i)^(unins\d*|uninstall.*|.*crash[ _-]?(handler|report|pad|uploader|sender|dump|rpt).*|vc_?redist.*|ue[345]?prereqsetup.*|easyanticheat_(eos_)?setup|(.*[ _-])?(setup|installer)([ _-].*)?|(.*[ _-])?(updater|patcher)(64)?|.*language[ ._-]?(changer|select(or)?|setup).*|battle\.net-setup.*|mod ?manager.*)\.exe$",
        r"(?i)^(_?commonredist|redistributables?|\.net|prereqs?|installers?)$",
        r"(?i)[ _.-]?((dx|d3d)(9|10|11|12)|vulkan|vk)(?P<sep>$|[ _.-])",
        r"(?i)[ _.-]?((dx|d3d)(9|10|11))(?P<sep>$|[ _.-])",
    ];
    let names = [
        "unins000.exe",
        "Uninstall Game.exe",
        "UnityCrashHandler64.exe",
        "crashpad_handler.exe",
        "CrashReport.exe",
        "vc_redist.x64.exe",
        "VCREDIST.exe",
        "UE4PrereqSetup_x64.exe",
        "EasyAntiCheat_EOS_Setup.exe",
        "EasyAntiCheat_Setup.exe",
        "setup.exe",
        "game setup.exe",
        "Game_Installer_v2.exe",
        "updater64.exe",
        "Game-Patcher.exe",
        "language_selector.exe",
        "LanguageChanger.exe",
        "Battle.net-Setup-enUS.exe",
        "Mod Manager.exe",
        "modmanager.exe",
        "Game.exe",
        "setupgame.exe",
        "game.exe.bak",
        "unins.exe",
        "uninsX.exe",
        "_CommonRedist",
        "commonredist",
        "Redistributable",
        "redistributables",
        ".NET",
        "xnet",
        "prereq",
        "Installers",
        "installer",
        "game_dx11",
        "Game-D3D12",
        "game_dx11_vk",
        "gamevk",
        "game.vulkan.x",
        "dx9",
        "game dx10 ",
        "game_dx13",
        "game_dx",
        "dx11game",
        "DX12",
        "",
        "a",
        "-",
        "game__dx11",
        "über_dx11",
        "日本_dx9",
    ];
    for p in patterns {
        let ours = Pattern::new(p);
        let re = regex::Regex::new(p).unwrap();
        for n in names {
            assert_eq!(ours.is_match(n), re.is_match(n), "{p} on {n:?}");
            let theirs = re.find(n).map(|m| (m.start(), m.end()));
            assert_eq!(ours.find(n, 0), theirs, "{p} on {n:?}");
        }
    }
}
