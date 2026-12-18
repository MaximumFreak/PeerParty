//! Lightweight XML tag/attribute helpers for reading Microsoft Store / Xbox
//! `MicrosoftGame.config` and `appxmanifest.xml` files.

use std::path::Path;

/// The value of attribute `name` in an XML start tag: `name="..."`, not the end of
/// another name (`xName="..."`).
pub fn attr(tag: &str, name: &str) -> Option<String> {
    let key = format!("{name}=\"");
    let mut from = 0;
    while let Some(i) = tag[from..].find(&key).map(|i| i + from) {
        if !tag[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            let rest = &tag[i + key.len()..];
            return rest.find('"').map(|end| rest[..end].to_string());
        }
        from = i + key.len();
    }
    None
}

/// Every start tag `<name ...` in `xml`, up to its `>`, skipping XML comments. The name
/// ends at whitespace, `/` or `>` (configs break the line after it as often as they put a
/// space), so `<Executable` isn't found in `<ExecutableList>`.
pub fn tags<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let open = format!("<{name}");
    let mut found = Vec::new();
    let mut from = 0;
    while from < xml.len() {
        let rest = &xml[from..];
        let next_tag = rest.find(&open).map(|i| from + i);
        let next_comment = rest.find("<!--").map(|i| from + i);
        match (next_tag, next_comment) {
            (Some(t), Some(c)) if c < t => {
                let Some(close) = xml[c + 4..].find("-->") else {
                    break;
                };
                from = c + 4 + close + 3;
            }
            (Some(i), _) => {
                from = i + open.len();
                if !xml[from..].starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>') {
                    continue;
                }
                let Some(end) = xml[from..].find('>') else {
                    break;
                };
                found.push(&xml[i..from + end]);
                from += end + 1;
            }
            (None, _) => break,
        }
    }
    found
}

pub fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    tags(xml, name).into_iter().next()
}

/// Reads a UTF-8 (with or without BOM) or UTF-16LE/BE (with BOM) XML file.
pub fn read_xml(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (chunks, rem) = rest.as_chunks::<2>();
        if !rem.is_empty() {
            return None;
        }
        let units: Vec<u16> = chunks.iter().copied().map(u16::from_le_bytes).collect();
        return String::from_utf16(&units).ok();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (chunks, rem) = rest.as_chunks::<2>();
        if !rem.is_empty() {
            return None;
        }
        let units: Vec<u16> = chunks.iter().copied().map(u16::from_be_bytes).collect();
        return String::from_utf16(&units).ok();
    }
    let text = String::from_utf8(bytes).ok()?;
    Some(
        text.strip_prefix('\u{feff}')
            .map(str::to_string)
            .unwrap_or(text),
    )
}

/// The MicrosoftGame.config in a package's folder, if it has one.
pub fn read_config(content: &Path) -> Option<String> {
    ["MicrosoftGame.config", "MicrosoftGame.Config"]
        .iter()
        .find_map(|n| read_xml(&content.join(n)))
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
    let programs = executables(config);
    let multiplayer = tag(config, "MultiplayerProtocol")
        .and_then(|t| attr(t, "Executable"))
        .map(|n| n.replace('/', "\\"));
    multiplayer
        .and_then(|m| programs.iter().find(|(n, _)| n.eq_ignore_ascii_case(&m)))
        .or(programs.first())
        .map(|(n, _)| n.clone())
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
}
