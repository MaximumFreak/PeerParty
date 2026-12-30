//! Bounded XML stanza framing, attribute manipulation, and JID sanitization helpers for
//! the local SHiFT / Bifrost XMPP server.

pub(super) const MAX_STANZA_LEN: usize = 64 * 1024;
const MAX_XML_DEPTH: usize = 32;

/// Parsed top-level event from an XMPP XML stream buffer.
#[derive(Debug, PartialEq, Eq)]
pub enum XmlEvent {
    /// Opening `<stream:stream ...>` tag.
    StreamOpen,
    /// Closing `</stream:stream>` tag.
    StreamClose,
    /// Complete top-level XML stanza.
    Stanza(String),
    /// Malformed, oversized, or overly nested XML input.
    Invalid,
}

/// Pops the next XMPP stream event or complete top-level XML stanza from `buf`.
/// Returns `None` when more bytes are needed. Enforces `MAX_XML_DEPTH` and `MAX_STANZA_LEN`.
pub fn next_xml_event(buf: &mut Vec<u8>) -> Option<XmlEvent> {
    let mut cursor = 0usize;
    let ev = (|| {
        loop {
            let rem = buf.get(cursor..)?;
            // Strip leading whitespace / keepalive spaces.
            let lead = rem
                .iter()
                .position(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
                .unwrap_or(rem.len());
            cursor += lead;
            let rem = buf.get(cursor..)?;
            let &first = rem.first()?;
            if first != b'<' {
                return Some(XmlEvent::Invalid);
            }

            // Processing instruction `<?xml ... ?>` or comment `<!-- ... -->`.
            if rem.starts_with(b"<?") {
                let end = find_bytes(rem, b"?>")?;
                cursor += end + 2;
                continue;
            }
            if rem.starts_with(b"<!--") {
                let end = find_bytes(rem, b"-->")?;
                cursor += end + 3;
                continue;
            }

            // Stream closing tag `</stream:stream>`.
            if rem.starts_with(b"</stream:stream") {
                let end = find_tag_end(rem, 0)?;
                cursor += end + 1;
                return Some(XmlEvent::StreamClose);
            }
            // Stream opening tag `<stream:stream ...>`.
            if rem.starts_with(b"<stream:stream") {
                let end = find_tag_end(rem, 0)?;
                cursor += end + 1;
                return Some(XmlEvent::StreamOpen);
            }

            // Scan one complete top-level XML element with bounded nesting depth.
            let mut pos = 0usize;
            let mut stack: Vec<(usize, usize)> = Vec::new();
            while let Some(tail) = rem.get(pos..) {
                let Some(&ch) = tail.first() else {
                    break;
                };
                if pos > MAX_STANZA_LEN {
                    return Some(XmlEvent::Invalid);
                }
                if ch != b'<' {
                    let rel = tail.iter().position(|&b| b == b'<')?;
                    pos += rel;
                    continue;
                }
                if tail.starts_with(b"<![CDATA[") {
                    let end = find_bytes(tail, b"]]>")?;
                    pos += end + 3;
                    continue;
                }
                if tail.starts_with(b"<!--") {
                    let end = find_bytes(tail, b"-->")?;
                    pos += end + 3;
                    continue;
                }
                if tail.starts_with(b"<?") {
                    let end = find_bytes(tail, b"?>")?;
                    pos += end + 2;
                    continue;
                }
                let tag_end = find_tag_end(rem, pos)?;
                let is_close = rem.get(pos + 1) == Some(&b'/');
                let is_self_close = tag_end > pos + 1 && rem.get(tag_end - 1) == Some(&b'/');
                let name_range = tag_name_range(rem, pos, is_close);
                if name_range.0 == name_range.1 {
                    return Some(XmlEvent::Invalid);
                }
                if is_close {
                    let Some(open_range) = stack.pop() else {
                        return Some(XmlEvent::Invalid);
                    };
                    if rem.get(open_range.0..open_range.1) != rem.get(name_range.0..name_range.1) {
                        return Some(XmlEvent::Invalid);
                    }
                } else if !is_self_close {
                    if stack.len() >= MAX_XML_DEPTH {
                        return Some(XmlEvent::Invalid);
                    }
                    stack.push(name_range);
                }
                pos = tag_end + 1;
                if stack.is_empty() {
                    cursor += pos;
                    let stanza_bytes = rem.get(..pos)?;
                    let Ok(s) = std::str::from_utf8(stanza_bytes) else {
                        return Some(XmlEvent::Invalid);
                    };
                    return Some(XmlEvent::Stanza(s.to_owned()));
                }
            }
            return None;
        }
    })();
    if cursor == buf.len() {
        buf.clear();
    } else if cursor > 0 {
        buf.drain(..cursor);
    }
    ev
}

fn tag_name_range(buf: &[u8], start: usize, is_close: bool) -> (usize, usize) {
    let name_start = start + if is_close { 2 } else { 1 };
    let rest = buf.get(name_start..).unwrap_or(&[]);
    let len = rest
        .iter()
        .position(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
        .unwrap_or(rest.len());
    (name_start, name_start + len)
}

pub(super) fn is_valid_single_stanza(xml: &str) -> bool {
    let mut b = xml.as_bytes().to_vec();
    matches!(next_xml_event(&mut b), Some(XmlEvent::Stanza(_)))
        && b.iter().all(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n'))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn find_tag_end(buf: &[u8], start: usize) -> Option<usize> {
    let mut quote: u8 = 0;
    let mut i = start + 1;
    while let Some(&b) = buf.get(i) {
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'\'' || b == b'"' {
            quote = b;
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub(super) fn root_tag_name(xml: &str) -> &str {
    let s = xml.trim_start();
    let rest = s.strip_prefix('<').unwrap_or(s);
    let end = rest
        .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
        .unwrap_or(rest.len());
    let name = rest.get(..end).unwrap_or(rest);
    name.rsplit(':').next().unwrap_or(name)
}

/// Extracts and XML-unescapes an attribute value from the opening tag of `xml`.
pub fn extract_attr(xml: &str, name: &str) -> Option<String> {
    let open_end = find_tag_end(xml.as_bytes(), 0)?;
    let head = xml.get(..open_end)?;
    let bytes = head.as_bytes();
    let mut i = 1;
    // Skip the opening tag name first so `<presence/>` exits cleanly at `/`.
    while bytes
        .get(i)
        .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'/')
    {
        i += 1;
    }
    while i < bytes.len() {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        if bytes.get(i).is_none_or(|&b| b == b'/') {
            break;
        }
        let key_start = i;
        while bytes
            .get(i)
            .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'=' && *b != b'/')
        {
            i += 1;
        }
        if i == key_start {
            // Malformed byte (e.g. stray `=`): advance to guarantee termination.
            i += 1;
            continue;
        }
        let key = head.get(key_start..i)?;
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        let Some(&quote) = bytes.get(i) else {
            break;
        };
        if quote != b'\'' && quote != b'"' {
            while bytes
                .get(i)
                .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'/')
            {
                i += 1;
            }
            continue;
        }
        i += 1;
        let val_start = i;
        while bytes.get(i).is_some_and(|&b| b != quote) {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let val = head.get(val_start..i)?;
        i += 1;
        if key.eq_ignore_ascii_case(name) {
            return Some(xml_unescape(val));
        }
    }
    None
}

pub(super) fn extract_element_text(xml: &str, tag: &str) -> Option<String> {
    let bytes = xml.as_bytes();
    let mut offset = 0;
    while let Some(rel) = xml.get(offset..).and_then(|s| s.find('<')) {
        let start = offset + rel;
        let name_start = start + 1;
        if xml.get(name_start..).is_some_and(|s| s.starts_with(tag)) {
            let after_name = name_start + tag.len();
            if bytes
                .get(after_name)
                .is_some_and(|b| *b == b'>' || *b == b'/' || b.is_ascii_whitespace())
            {
                let tag_end = find_tag_end(bytes, start)?;
                if tag_end > start + 1 && bytes.get(tag_end - 1) == Some(&b'/') {
                    return Some(String::new());
                }
                let after_open = tag_end + 1;
                let mut close_offset = after_open;
                while let Some(crel) = xml.get(close_offset..).and_then(|s| s.find("</")) {
                    let close_start = close_offset + crel;
                    let close_name_start = close_start + 2;
                    if let Some(after_tag) = xml
                        .get(close_name_start..)
                        .and_then(|s| s.strip_prefix(tag))
                        && after_tag.starts_with('>')
                    {
                        return Some(xml_unescape(xml.get(after_open..close_start)?.trim()));
                    }
                    close_offset = close_name_start;
                }
                return None;
            }
        }
        offset = name_start;
    }
    None
}

pub(super) fn parse_sasl_plain_user(xml: &str) -> Option<String> {
    let start = find_tag_end(xml.as_bytes(), 0)? + 1;
    let end = xml.rfind("</")?;
    if end <= start {
        return None;
    }
    let b64: String = xml
        .get(start..end)?
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let decoded = decode_base64(&b64)?;
    // SASL PLAIN format: [authzid] NUL authcid NUL passwd
    let mut parts = decoded.split(|&b| b == 0);
    let _authzid = parts.next()?;
    let authcid = parts.next()?;
    let user = std::str::from_utf8(authcid).ok()?.trim();
    (!user.is_empty()).then(|| user.to_string())
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    if input.len() > 4096 {
        return None;
    }
    crate::util::encoding::base64_decode(input)
}

pub(super) fn stamp_from(xml: &str, from: &str) -> String {
    let Some(open_end) = find_tag_end(xml.as_bytes(), 0) else {
        return xml.to_string();
    };
    let (Some(head), Some(tail)) = (xml.get(..open_end), xml.get(open_end..)) else {
        return xml.to_string();
    };
    let stripped = strip_attr(head, "from");
    let insert_at = stripped
        .strip_suffix('/')
        .map_or(stripped.len(), |s| s.len());
    format!(
        "{} from='{}'{}{tail}",
        stripped.get(..insert_at).unwrap_or(&stripped),
        xml_escape(from),
        stripped.get(insert_at..).unwrap_or("")
    )
}

pub(super) fn rewrite_from_and_to(xml: &str, from: &str, to: &str) -> String {
    let Some(open_end) = find_tag_end(xml.as_bytes(), 0) else {
        return xml.to_string();
    };
    let (Some(head), Some(tail)) = (xml.get(..open_end), xml.get(open_end..)) else {
        return xml.to_string();
    };
    let stripped = strip_attrs(head, &["from", "to"]);
    let insert_at = stripped
        .strip_suffix('/')
        .map_or(stripped.len(), |s| s.len());
    format!(
        "{} from='{}' to='{}'{}{tail}",
        stripped.get(..insert_at).unwrap_or(&stripped),
        xml_escape(from),
        xml_escape(to),
        stripped.get(insert_at..).unwrap_or("")
    )
}

pub(super) fn strip_attr(head: &str, name: &str) -> String {
    strip_attrs(head, &[name])
}

fn strip_attrs(head: &str, names: &[&str]) -> String {
    let bytes = head.as_bytes();
    let mut out = String::with_capacity(head.len());
    let mut i = 0;
    // Copy `<tagname`
    while bytes
        .get(i)
        .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'/')
    {
        i += 1;
    }
    if let Some(prefix) = head.get(..i) {
        out.push_str(prefix);
    }
    while i < bytes.len() {
        let ws_start = i;
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        let Some(&ch) = bytes.get(i) else {
            break;
        };
        if ch == b'/' {
            out.push('/');
            break;
        }
        let attr_start = i;
        while bytes
            .get(i)
            .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'=' && *b != b'/')
        {
            i += 1;
        }
        if i == attr_start {
            i += 1;
            continue;
        }
        let Some(key) = head.get(attr_start..i) else {
            break;
        };
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        if bytes.get(i) == Some(&b'=') {
            i += 1;
            while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
                i += 1;
            }
            if let Some(&q) = bytes.get(i).filter(|&&b| b == b'\'' || b == b'"') {
                i += 1;
                while bytes.get(i).is_some_and(|&b| b != q) {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                while bytes
                    .get(i)
                    .is_some_and(|b| !b.is_ascii_whitespace() && *b != b'/')
                {
                    i += 1;
                }
            }
        }
        if !names.iter().any(|n| key.eq_ignore_ascii_case(n))
            && let Some(slice) = head.get(ws_start..i)
        {
            out.push_str(slice);
        }
    }
    out
}

pub(super) fn sanitize_jid_node(s: &str) -> String {
    s.chars()
        .take(64)
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .collect()
}

pub(super) fn sanitize_jid_resource(s: &str) -> String {
    s.chars()
        .take(64)
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '&' | '\'' | '"'))
        .collect()
}

/// Escapes special XML characters and strips disallowed control characters.
pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            c if c.is_control() && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        let replacement = [
            ("&quot;", "\""),
            ("&apos;", "'"),
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&amp;", "&"),
        ]
        .into_iter()
        .find(|(entity, _)| after.starts_with(entity));
        if let Some((entity, ch)) = replacement {
            out.push_str(ch);
            rest = &after[entity.len()..];
        } else {
            out.push('&');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::{XmlEvent, next_xml_event, xml_unescape};

    #[test]
    fn xml_unescape_is_single_pass() {
        assert_eq!(xml_unescape("&amp;lt;"), "&lt;");
        assert_eq!(xml_unescape("&amp;amp;quot;"), "&amp;quot;");
        assert_eq!(
            xml_unescape("&lt;a attr=&quot;1&amp;2&quot;&gt;&apos;x&apos;&lt;/a&gt;"),
            "<a attr=\"1&2\">'x'</a>"
        );
        assert_eq!(xml_unescape("plain & unknown;"), "plain & unknown;");
    }

    #[test]
    fn next_xml_event_skips_preamble_and_drains_cursor() {
        let mut buf =
            b" \t\r\n<?xml version=\"1.0\"?><!-- hi --><stream:stream to=\"x\"><iq/>".to_vec();
        assert_eq!(next_xml_event(&mut buf), Some(XmlEvent::StreamOpen));
        assert_eq!(
            next_xml_event(&mut buf),
            Some(XmlEvent::Stanza("<iq/>".to_string()))
        );
        assert!(buf.is_empty());

        let mut partial = b"  <?xml version=\"1.0\"".to_vec();
        assert_eq!(next_xml_event(&mut partial), None);
        assert_eq!(partial, b"<?xml version=\"1.0\"");
    }
}
