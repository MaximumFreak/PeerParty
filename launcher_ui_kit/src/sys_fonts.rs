//! System font discovery and reduced-motion detection for the launcher UI theme.

use std::path::PathBuf;

/// One face in a font file (a `.ttc` holds several).
#[derive(Clone, Debug)]
pub struct FontFile {
    pub path: PathBuf,
    pub index: u32,
}

/// The interface fonts the system has (any may be missing: the regular face, or a
/// fallback font, fills in).
#[derive(Clone, Debug, Default)]
pub struct UiFonts {
    pub regular: Option<FontFile>,
    pub semibold: Option<FontFile>,
    /// For room codes and paths.
    pub mono: Option<FontFile>,
    /// An icon font with the code points `icons` names.
    pub icons: Option<FontFile>,
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;

    use super::{FontFile, UiFonts};

    fn fonts_dir() -> PathBuf {
        let win = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| r"C:\Windows".into());
        win.join("Fonts")
    }

    /// The first of these font files that exists, with the face to use in it.
    fn first_font(names: &[(&str, u32)]) -> Option<FontFile> {
        let dir = fonts_dir();
        names
            .iter()
            .map(|(n, i)| (dir.join(n), *i))
            .find(|(p, _)| p.is_file())
            .map(|(path, index)| FontFile { path, index })
    }

    /// The interface fonts: Segoe UI, its semibold, Consolas, and the Fluent (or MDL2) icon
    /// font. Fonts Wine and Proton prefixes have come after them (no font is built in).
    pub fn ui_fonts() -> UiFonts {
        UiFonts {
            regular: first_font(&[
                ("segoeui.ttf", 0),
                ("tahoma.ttf", 0),
                ("arial.ttf", 0),
                ("verdana.ttf", 0),
                ("micross.ttf", 0),
            ]),
            semibold: first_font(&[
                ("seguisb.ttf", 0),
                ("segoeuib.ttf", 0),
                ("tahomabd.ttf", 0),
                ("arialbd.ttf", 0),
            ]),
            mono: first_font(&[
                ("consola.ttf", 0),
                ("CascadiaMono.ttf", 0),
                ("lucon.ttf", 0),
                ("cour.ttf", 0),
            ]),
            icons: first_font(&[("SegoeIcons.ttf", 0), ("segmdl2.ttf", 0)]),
        }
    }

    /// A font for a character the interface fonts lack (another script, a symbol), by
    /// Unicode block. `lang` picks between the Chinese, Japanese and Korean fonts.
    pub fn fallback_font(c: char, lang: &str) -> Option<FontFile> {
        // The collections' "UI" faces (Yu Gothic UI, Microsoft YaHei UI, JhengHei UI) are
        // drawn to sit on Segoe UI's baseline, so a Latin word among them lines up.
        let cjk: &[(&str, u32)] = match lang {
            "ja" => &[
                ("YuGothM.ttc", 1),
                ("meiryo.ttc", 2),
                ("msgothic.ttc", 0),
                ("msyh.ttc", 1),
            ],
            "ko" => &[("malgun.ttf", 0), ("msyh.ttc", 1)],
            "zh-TW" => &[("msjh.ttc", 1), ("msjh.ttf", 0), ("msyh.ttc", 1)],
            _ => &[
                ("msyh.ttc", 1),
                ("msyh.ttf", 0),
                ("simsun.ttc", 0),
                ("YuGothM.ttc", 1),
            ],
        };
        let names: &[(&str, u32)] = match c as u32 {
            0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => &[("malgun.ttf", 0)],
            0x3040..=0x30FF | 0x31F0..=0x31FF => {
                &[("YuGothM.ttc", 1), ("meiryo.ttc", 2), ("msgothic.ttc", 0)]
            }
            0x2E80..=0x2FDF
            | 0x3000..=0x303F
            | 0x3100..=0x312F
            | 0x3190..=0x31EF
            | 0x3200..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x3FFFF => cjk,
            0x0E00..=0x0EFF => &[("LeelawUI.ttf", 0), ("leelawad.ttf", 0)],
            0x0900..=0x0DFF => &[("Nirmala.ttc", 0), ("Nirmala.ttf", 0)],
            0x1F000..=0x1FAFF | 0x2600..=0x27BF => &[("seguiemj.ttf", 0), ("seguisym.ttf", 0)],
            _ => &[("seguisym.ttf", 0)],
        };
        first_font(names)
    }

    /// Windows' "Animation effects" (Settings > Accessibility > Visual effects).
    pub fn animations_enabled() -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
        };
        let mut on = 1i32;
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&mut on as *mut i32).cast(),
                0,
            )
        };
        ok == 0 || on != 0
    }
}

#[cfg(unix)]
mod imp {
    use std::path::{Path, PathBuf};

    use peerparty_launcher_rt::os::linux::{home, xdg_dir};

    use super::{FontFile, UiFonts};

    /// The folders fonts are installed in: the system's, then the user's.
    fn font_dirs() -> Vec<PathBuf> {
        let mut out = vec![
            PathBuf::from("/usr/share/fonts"),
            PathBuf::from("/usr/local/share/fonts"),
        ];
        out.extend(xdg_dir("XDG_DATA_HOME", ".local/share").map(|d| d.join("fonts")));
        out.extend(home().map(|h| h.join(".fonts")));
        out
    }

    /// The first of these font files found (by file name, anywhere a few folders down in
    /// the font folders), with the face to use in it.
    fn first_font(names: &[(&str, u32)]) -> Option<FontFile> {
        fn find(dir: &Path, name: &str, depth: u32) -> Option<PathBuf> {
            let entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
            if let Some(e) = entries
                .iter()
                .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))
            {
                return Some(e.path());
            }
            if depth == 0 {
                return None;
            }
            entries
                .iter()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .find_map(|e| find(&e.path(), name, depth - 1))
        }
        let dirs = font_dirs();
        names.iter().find_map(|(name, index)| {
            dirs.iter()
                .find_map(|d| find(d, name, 4))
                .map(|path| FontFile {
                    path,
                    index: *index,
                })
        })
    }

    /// The interface fonts: Noto Sans (SteamOS's and most systems'), else the common others.
    /// No icon font: `icons` draws its shapes.
    pub fn ui_fonts() -> UiFonts {
        UiFonts {
            regular: first_font(&[
                ("NotoSans-Regular.ttf", 0),
                ("Cantarell-Regular.otf", 0),
                ("DejaVuSans.ttf", 0),
                ("LiberationSans-Regular.ttf", 0),
            ]),
            semibold: first_font(&[
                ("NotoSans-SemiBold.ttf", 0),
                ("NotoSans-Bold.ttf", 0),
                ("Cantarell-Bold.otf", 0),
                ("DejaVuSans-Bold.ttf", 0),
            ]),
            mono: first_font(&[
                ("NotoSansMono-Regular.ttf", 0),
                ("DejaVuSansMono.ttf", 0),
                ("LiberationMono-Regular.ttf", 0),
            ]),
            icons: None,
        }
    }

    /// A font for a character the interface fonts lack, by Unicode block. `lang` picks the
    /// face of Noto's CJK collection (Japanese, Korean, Simplified or Traditional Chinese).
    pub fn fallback_font(c: char, lang: &str) -> Option<FontFile> {
        let cjk_face = match lang {
            "ja" => 0,
            "ko" => 1,
            "zh-TW" => 3,
            _ => 2,
        };
        let cjk = [
            ("NotoSansCJK-Regular.ttc", cjk_face),
            ("NotoSansCJKsc-Regular.otf", 0),
            ("wqy-microhei.ttc", 0),
            ("DroidSansFallbackFull.ttf", 0),
        ];
        let names: &[(&str, u32)] = match c as u32 {
            0x1100..=0x11FF
            | 0x3040..=0x30FF
            | 0x3130..=0x318F
            | 0x31F0..=0x31FF
            | 0xAC00..=0xD7AF
            | 0x2E80..=0x2FDF
            | 0x3000..=0x303F
            | 0x3100..=0x312F
            | 0x3190..=0x31EF
            | 0x3200..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFFEF
            | 0x20000..=0x3FFFF => &cjk,
            0x0E00..=0x0EFF => &[("NotoSansThai-Regular.ttf", 0)],
            0x0900..=0x0DFF => &[("NotoSansDevanagari-Regular.ttf", 0)],
            0x1F000..=0x1FAFF | 0x2600..=0x27BF => &[
                ("NotoColorEmoji.ttf", 0),
                ("NotoSansSymbols2-Regular.ttf", 0),
                ("DejaVuSans.ttf", 0),
            ],
            _ => &[
                ("NotoSansSymbols2-Regular.ttf", 0),
                ("NotoSansSymbols-Regular.ttf", 0),
                ("DejaVuSans.ttf", 0),
            ],
        };
        first_font(names)
    }

    /// The desktop's reduced-motion setting isn't one there is everywhere: animations on.
    pub fn animations_enabled() -> bool {
        true
    }
}

pub use imp::{animations_enabled, fallback_font, ui_fonts};
