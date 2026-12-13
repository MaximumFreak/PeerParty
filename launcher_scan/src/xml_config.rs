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

/// Every start tag `<name ...` in `xml`, up to its `>`. The name ends at whitespace, `/`
/// or `>` (configs break the line after it as often as they put a space), so `<Executable`
/// isn't found in `<ExecutableList>`.
pub fn tags<'a>(xml: &'a str, name: &str) -> Vec<&'a str> {
    let open = format!("<{name}");
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(i) = xml[from..].find(&open).map(|i| i + from) {
        from = i + open.len();
        if !xml[from..].starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>') {
            continue;
        }
        let Some(end) = xml[from..].find('>') else {
            break;
        };
        found.push(&xml[i..from + end]);
    }
    found
}

pub fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    tags(xml, name).into_iter().next()
}

/// The MicrosoftGame.config in a package's folder, if it has one.
pub fn read_config(content: &Path) -> Option<String> {
    ["MicrosoftGame.config", "MicrosoftGame.Config"]
        .iter()
        .find_map(|n| std::fs::read_to_string(content.join(n)).ok())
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
