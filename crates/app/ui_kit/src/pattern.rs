//! Re-export of [`peerparty_base::pattern`] for compatibility.

pub use peerparty_base::pattern::*;

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pattern shape the rules use, against the regex crate's answers.
    #[test]
    fn matches_like_regex() {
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
}
