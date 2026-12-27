//! System font discovery and reduced-motion detection for the launcher UI theme.

use std::path::PathBuf;

/// One face in a font file (a `.ttc` holds several).
#[derive(Clone, Debug)]
pub struct FontFile {
    /// Filesystem path to the font file.
    pub path: PathBuf,
    /// Zero-based face index inside the font file (used for `.ttc` collections).
    pub index: u32,
}

/// The interface fonts the system has (any may be missing: the regular face, or a
/// fallback font, fills in).
#[derive(Clone, Debug, Default)]
pub struct UiFonts {
    /// Primary regular-weight UI font face.
    pub regular: Option<FontFile>,
    /// Semibold or bold UI font face for headings and emphasis.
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
        peerparty_rt::os::windows::animations_enabled()
    }
}

#[cfg(any(unix, test))]
const FONT_SEARCH_DEPTH: u32 = 4;

/// Single-pass case-insensitive index of font file names across prioritized root directories.
#[cfg(any(unix, test))]
struct FontIndex {
    by_lower_name: std::collections::HashMap<String, PathBuf>,
}

#[cfg(any(unix, test))]
impl FontIndex {
    fn from_dirs(dirs: &[PathBuf]) -> Self {
        Self::build(dirs, FONT_SEARCH_DEPTH)
    }

    fn build(dirs: &[PathBuf], max_depth: u32) -> Self {
        let mut by_lower_name = std::collections::HashMap::new();
        for dir in dirs {
            Self::walk(dir, max_depth, &mut by_lower_name);
        }
        Self { by_lower_name }
    }

    fn walk(
        dir: &std::path::Path,
        max_depth: u32,
        out: &mut std::collections::HashMap<String, PathBuf>,
    ) {
        let mut queue = std::collections::VecDeque::from([(dir.to_path_buf(), max_depth)]);
        while let Some((cur, depth)) = queue.pop_front() {
            let Ok(read_dir) = std::fs::read_dir(&cur) else {
                continue;
            };
            for entry in read_dir.flatten() {
                let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                if is_dir {
                    if depth > 0 {
                        queue.push_back((entry.path(), depth - 1));
                    }
                } else {
                    let key = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    out.entry(key).or_insert_with(|| entry.path());
                }
            }
        }
    }

    fn lookup(&self, candidates: &[&str]) -> Option<PathBuf> {
        candidates.iter().find_map(|name| {
            let key = name.to_ascii_lowercase();
            self.by_lower_name.get(&key).cloned()
        })
    }
}

#[cfg(unix)]
mod imp {
    use std::path::PathBuf;
    use std::sync::OnceLock;

    use peerparty_rt::os::linux::{home, xdg_dir};

    use super::{FontFile, FontIndex, UiFonts};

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

    fn font_index() -> &'static FontIndex {
        static INDEX: OnceLock<FontIndex> = OnceLock::new();
        INDEX.get_or_init(|| FontIndex::from_dirs(&font_dirs()))
    }

    /// The first of these font files found (by file name, anywhere a few folders down in
    /// the font folders), with the face to use in it.
    fn first_font(names: &[(&str, u32)]) -> Option<FontFile> {
        let index = font_index();
        names.iter().find_map(|(name, face_index)| {
            index.lookup(&[name]).map(|path| FontFile {
                path,
                index: *face_index,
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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{FONT_SEARCH_DEPTH, FontIndex};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> std::io::Result<Self> {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "peerparty_sys_fonts_{label}_{}_{id}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path)?;
            Ok(Self(path))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_font(path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, b"font")
    }

    fn recursive_find(dir: &Path, name: &str, depth: u32) -> Option<PathBuf> {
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
            .find_map(|e| recursive_find(&e.path(), name, depth - 1))
    }

    #[test]
    fn depth_limit_and_mixed_case() -> std::io::Result<()> {
        let root = TempDir::new("depth")?;
        let d0 = root.path().join("DepthZero.TTF");
        let d4 = root
            .path()
            .join("a")
            .join("b")
            .join("c")
            .join("d")
            .join("DepthFour.otf");
        let d5 = root
            .path()
            .join("a")
            .join("b")
            .join("c")
            .join("d")
            .join("e")
            .join("DepthFive.ttf");
        write_font(&d0)?;
        write_font(&d4)?;
        write_font(&d5)?;

        let index = FontIndex::from_dirs(&[root.path().to_path_buf()]);
        assert_eq!(index.lookup(&["depthzero.ttf"]), Some(d0));
        assert_eq!(index.lookup(&["DEPTHFOUR.OTF"]), Some(d4));
        assert_eq!(index.lookup(&["depthfive.ttf"]), None);
        assert_eq!(index.lookup(&["missing.ttf"]), None);
        Ok(())
    }

    #[test]
    fn first_root_and_shallower_priority() -> std::io::Result<()> {
        let root1 = TempDir::new("root1")?;
        let root2 = TempDir::new("root2")?;

        let r1_deep = root1
            .path()
            .join("d1")
            .join("d2")
            .join("d3")
            .join("d4")
            .join("Shared.ttf");
        let r2_shallow = root2.path().join("shared.ttf");
        write_font(&r1_deep)?;
        write_font(&r2_shallow)?;

        let r1_shallow = root1.path().join("Same.ttf");
        let r1_deeper = root1.path().join("sub").join("same.ttf");
        write_font(&r1_shallow)?;
        write_font(&r1_deeper)?;

        let index = FontIndex::from_dirs(&[root1.path().to_path_buf(), root2.path().to_path_buf()]);
        assert_eq!(index.lookup(&["SHARED.TTF"]), Some(r1_deep));
        assert_eq!(index.lookup(&["SAME.TTF"]), Some(r1_shallow));
        assert_eq!(
            index.lookup(&["absent.ttf", "shared.ttf", "same.ttf"]),
            index.lookup(&["shared.ttf"])
        );
        Ok(())
    }

    #[test]
    fn parity_with_recursive_lookup() -> std::io::Result<()> {
        let root1 = TempDir::new("parity1")?;
        let root2 = TempDir::new("parity2")?;

        write_font(&root1.path().join("noto").join("NotoSans-Regular.ttf"))?;
        write_font(
            &root1
                .path()
                .join("a")
                .join("b")
                .join("c")
                .join("d")
                .join("DejaVuSans.ttf"),
        )?;
        write_font(&root2.path().join("Cantarell-Regular.otf"))?;
        write_font(
            &root2
                .path()
                .join("a")
                .join("b")
                .join("c")
                .join("d")
                .join("e")
                .join("TooDeep.ttf"),
        )?;
        let missing = root1.path().join("nonexistent_dir");

        let dirs = vec![
            missing,
            root1.path().to_path_buf(),
            root2.path().to_path_buf(),
        ];
        let index = FontIndex::from_dirs(&dirs);

        let queries = [
            "notosans-regular.ttf",
            "CANTARELL-REGULAR.OTF",
            "DejaVuSans.ttf",
            "toodeep.ttf",
            "missing.ttf",
        ];
        for q in queries {
            let expected = dirs
                .iter()
                .find_map(|d| recursive_find(d, q, FONT_SEARCH_DEPTH));
            assert_eq!(index.lookup(&[q]), expected, "mismatch for {q}");
        }
        Ok(())
    }
}
