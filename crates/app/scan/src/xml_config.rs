//! Lightweight XML tag/attribute helpers for reading Microsoft Store / Xbox
//! `MicrosoftGame.config` and `appxmanifest.xml` files.

use std::path::Path;

/// The value of attribute `name` in an XML start tag: `name="..."` or `name='...'`,
/// not the end of another name (`xName="..."`, `foo-Name="..."`, `ns:Name="..."`)
/// and not inside another attribute's quoted value.
pub fn attr(tag: &str, name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let bytes = tag.as_bytes();
    let name_bytes = name.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while let Some(&b) = bytes.get(i) {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if bytes.get(i..).is_some_and(|s| s.starts_with(name_bytes)) {
            let before_ok = !tag
                .get(..i)
                .and_then(|s| s.chars().next_back())
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'));
            let after_eq = i + name_bytes.len();
            if before_ok
                && bytes.get(after_eq) == Some(&b'=')
                && let Some(&q) = bytes
                    .get(after_eq + 1)
                    .filter(|&&c| c == b'"' || c == b'\'')
            {
                let val_start = after_eq + 2;
                let end = bytes.get(val_start..)?.iter().position(|&c| c == q)?;
                return tag.get(val_start..val_start + end).map(str::to_owned);
            }
        }
        i += 1;
    }
    None
}

fn visit_tags<'a>(xml: &'a str, name: &str, mut on_tag: impl FnMut(&'a str) -> bool) {
    let mut from = 0;
    while let Some(rest) = xml.get(from..) {
        if rest.is_empty() {
            break;
        }
        let Some(lt_rel) = rest.find('<') else {
            break;
        };
        let i = from + lt_rel;
        let Some(after_lt) = xml.get(i + 1..) else {
            break;
        };
        if after_lt.starts_with("!--") {
            let Some(close) = after_lt.get(3..).and_then(|s| s.find("-->")) else {
                break;
            };
            from = i + 4 + close + 3;
            continue;
        }
        if !after_lt.starts_with(name) {
            from = i + 1;
            continue;
        }
        from = i + 1 + name.len();
        let Some(tail) = xml.get(from..) else {
            break;
        };
        if !tail.starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>') {
            continue;
        }
        let mut end_rel = None;
        let mut quote: Option<char> = None;
        for (offset, ch) in tail.char_indices() {
            if let Some(q) = quote {
                if ch == q {
                    quote = None;
                }
            } else if ch == '"' || ch == '\'' {
                quote = Some(ch);
            } else if ch == '>' {
                end_rel = Some(offset);
                break;
            }
        }
        let Some(end) = end_rel else {
            break;
        };
        if let Some(found_tag) = xml.get(i..from + end)
            && !on_tag(found_tag)
        {
            break;
        }
        from += end + 1;
    }
}

/// Every start tag `<name ...` in `xml`, up to its `>`, skipping XML comments. The name
/// ends at whitespace, `/` or `>` (configs break the line after it as often as they put a
/// space), so `<Executable` isn't found in `<ExecutableList>`.
pub fn tags<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    visit_tags(xml, name, |t| {
        found.push(t);
        true
    });
    found
}

/// Returns the first start tag `<name ...` in `xml`, skipping XML comments.
pub fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let mut first = None;
    visit_tags(xml, name, |t| {
        first = Some(t);
        false
    });
    first
}

/// Reads a UTF-8 (with or without BOM) or UTF-16LE/BE (with BOM) XML file.
pub fn read_xml(path: &Path) -> Option<String> {
    let bytes = crate::read_bytes_bounded(path, crate::MAX_SCAN_FILE_BYTES).ok()?;
    let utf16 = bytes
        .strip_prefix(&[0xFF, 0xFE])
        .map(|rest| (rest, u16::from_le_bytes as fn([u8; 2]) -> u16))
        .or_else(|| {
            bytes
                .strip_prefix(&[0xFE, 0xFF])
                .map(|rest| (rest, u16::from_be_bytes as fn([u8; 2]) -> u16))
        });
    if let Some((rest, decode)) = utf16 {
        let (chunks, rem) = rest.as_chunks::<2>();
        if !rem.is_empty() {
            return None;
        }
        let units: Vec<u16> = chunks.iter().copied().map(decode).collect();
        return String::from_utf16(&units).ok();
    }
    let mut text = String::from_utf8(bytes).ok()?;
    if text.starts_with('\u{feff}') {
        text.drain(..'\u{feff}'.len_utf8());
    }
    Some(text)
}

/// The MicrosoftGame.config in a package's folder, if it has one.
pub fn read_config(content: &Path) -> Option<String> {
    let primary = read_xml(&content.join("MicrosoftGame.config"));
    #[cfg(not(windows))]
    let primary = primary.or_else(|| read_xml(&content.join("MicrosoftGame.Config")));
    primary
}

/// The programs a MicrosoftGame.config lists: each Executable's Name (a path in the
/// package's folder) and Id (the appxmanifest Application that starts it), in order.
pub fn executables(config: &str) -> Vec<(String, Option<String>)> {
    tags(config, "Executable")
        .into_iter()
        .filter_map(|t| Some((attr(t, "Name")?.replace('/', "\\"), attr(t, "Id"))))
        .collect()
}

/// The program a package's library entry starts: the one DesktopRegistration's
/// MultiplayerProtocol names when it lists several (the one other players join), else the
/// first. Any other one is picked like a second program of any game.
pub fn main_program(config: &str) -> Option<String> {
    let multiplayer = tag(config, "MultiplayerProtocol")
        .and_then(|t| attr(t, "Executable"))
        .map(|n| n.replace('/', "\\"));
    let mut first = None;
    let mut matched = None;
    visit_tags(config, "Executable", |t| {
        let Some(name) = attr(t, "Name").map(|n| n.replace('/', "\\")) else {
            return true;
        };
        if let Some(m) = &multiplayer
            && name.eq_ignore_ascii_case(m)
        {
            matched = Some(name);
            return false;
        }
        if first.is_none() {
            first = Some(name);
        }
        multiplayer.is_some()
    });
    matched.or(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_commented_out_tags() {
        let xml = r#"
<Game>
  <ExecutableList>
    <!-- <Executable Name="Old/Stub.exe" Id="Old" /> -->
    <Executable Name="Bin/Real.exe" Id="Game" />
  </ExecutableList>
  <!-- <MultiplayerProtocol Executable="Old/Stub.exe" /> -->
  <DesktopRegistration>
    <MultiplayerProtocol Executable="Bin/Real.exe" />
  </DesktopRegistration>
</Game>
"#;
        assert_eq!(
            executables(xml),
            vec![("Bin\\Real.exe".to_string(), Some("Game".to_string()))]
        );
        assert_eq!(main_program(xml).as_deref(), Some("Bin\\Real.exe"));
    }

    #[test]
    fn parses_single_and_double_quoted_attributes() {
        let xml = "<Executable Name='Bin/Game.exe' Id=\"Main\" />";
        assert_eq!(attr(xml, "Name").as_deref(), Some("Bin/Game.exe"));
        assert_eq!(attr(xml, "Id").as_deref(), Some("Main"));
        assert_eq!(attr("<Executable Name='unterminated", "Name"), None);
    }

    #[test]
    fn ignores_unterminated_comment() {
        let xml = r#"<Game><!-- <Executable Name="Ghost.exe" />"#;
        assert!(executables(xml).is_empty());
    }

    #[test]
    fn reads_utf8_bom_and_utf16_configs() {
        let root = std::env::temp_dir().join(format!("peerparty-xml-bom-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let body = r#"<Game><ExecutableList><Executable Name="Bin/App.exe" Id="App" /></ExecutableList></Game>"#;

        // UTF-16LE with BOM
        let mut le = vec![0xFFu8, 0xFE];
        for u in body.encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
        }
        let le_path = root.join("le.xml");
        std::fs::write(&le_path, &le).unwrap();
        assert_eq!(
            main_program(&read_xml(&le_path).unwrap()).as_deref(),
            Some("Bin\\App.exe")
        );

        // UTF-16BE with BOM
        let mut be = vec![0xFEu8, 0xFF];
        for u in body.encode_utf16() {
            be.extend_from_slice(&u.to_be_bytes());
        }
        let be_path = root.join("be.xml");
        std::fs::write(&be_path, &be).unwrap();
        assert_eq!(
            main_program(&read_xml(&be_path).unwrap()).as_deref(),
            Some("Bin\\App.exe")
        );

        // UTF-8 with BOM
        let utf8_path = root.join("MicrosoftGame.config");
        std::fs::write(&utf8_path, format!("\u{feff}{body}")).unwrap();
        let cfg = read_config(&root).unwrap();
        assert!(!cfg.starts_with('\u{feff}'));
        assert_eq!(main_program(&cfg).as_deref(), Some("Bin\\App.exe"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_malformed_xml_and_odd_utf16_without_panicking() {
        assert!(executables("").is_empty());
        assert_eq!(main_program(""), None);
        // Unclosed tag and unclosed attribute quote.
        assert!(tags("<Executable Name=\"a.exe\"", "Executable").is_empty());
        assert_eq!(attr("<Executable Name=\"unterminated", "Name"), None);
        assert_eq!(attr("<Executable xName=\"wrong.exe\" />", "Name"), None);
        // Prefix collision between <Executable and <ExecutableList.
        assert!(tags("<ExecutableList><Other/></ExecutableList>", "Executable").is_empty());
        // Multi-byte UTF-8 boundary inside tags/comments.
        let utf8_xml = "<Game><!-- 日本語 --><Executable Name=\"Bin/日本語.exe\" /></Game>";
        assert_eq!(main_program(utf8_xml).as_deref(), Some("Bin\\日本語.exe"));
        // Invalid UTF-8 and odd-length UTF-16LE/BE return None cleanly.
        let root = std::env::temp_dir().join(format!("peerparty-xml-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let bad_utf8 = root.join("bad_utf8.xml");
        std::fs::write(&bad_utf8, [0xFFu8, 0xFE, 0x41]).unwrap();
        assert_eq!(read_xml(&bad_utf8), None);
        let bad_be = root.join("bad_be.xml");
        std::fs::write(&bad_be, [0xFEu8, 0xFF, 0x00]).unwrap();
        assert_eq!(read_xml(&bad_be), None);
        let raw_bad_utf8 = root.join("raw_bad.xml");
        std::fs::write(&raw_bad_utf8, [0xC3u8, 0x28]).unwrap();
        assert_eq!(read_xml(&raw_bad_utf8), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn attr_and_tags_respect_quotes_and_name_prefixes() {
        let xml = r#"<Game><Executable Note="Id='fake' a>b" foo-Name="bad" xml:Name="ns" a.Name="dot" Name="Bin/Real.exe" Id="Real" /></Game>"#;
        let found = tags(xml, "Executable");
        assert_eq!(found.len(), 1);
        assert_eq!(attr(found[0], "Id").as_deref(), Some("Real"));
        assert_eq!(attr(found[0], "Name").as_deref(), Some("Bin/Real.exe"));
        assert_eq!(main_program(xml).as_deref(), Some("Bin\\Real.exe"));

        // Attribute inside single quotes containing double-quoted decoy.
        let single_quoted = r#"<Executable Note='Name="fake.exe"' Name='Bin/True.exe' />"#;
        assert_eq!(attr(single_quoted, "Name").as_deref(), Some("Bin/True.exe"));

        // Rejects hyphenated, namespaced, and dotted prefixes when real attr is absent.
        assert_eq!(
            attr(r#"<Executable foo-Id="1" xml:Id="2" a.Id="3" />"#, "Id"),
            None
        );

        // Unterminated quoted '>' does not produce a truncated tag.
        assert!(tags(r#"<Executable Note="a>b"#, "Executable").is_empty());
    }
}
