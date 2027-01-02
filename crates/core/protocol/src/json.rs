//! Just enough JSON for the pipe between the launcher and the hook and for the services'
//! REST bodies: parse a request, build a response.
//!
//! Integers stay integers: a literal without `.`, `e` or `E` reads as `U64` (or `Int` when
//! negative), so 64-bit ids (SteamIDs, XUIDs, invite ids) come back exactly, where an
//! `f64` keeps only 53 bits. `Int` and `U64` of the same value are equal, and each
//! accessor takes either.

/// A parsed or constructed JSON value.
///
/// ```
/// use peerparty_protocol::json::Json;
///
/// let steam_id: u64 = 76561198012345679;
/// let doc = Json::parse(&format!(r#"{{"id":{steam_id},"ok":true,"name":"alice"}}"#))
///     .expect("valid JSON");
/// assert_eq!(doc.get_u64("id"), Some(steam_id));
/// assert_eq!(doc.get_bool("ok"), Some(true));
/// assert_eq!(doc.get_str("name"), Some("alice"));
/// assert!(doc.get("missing").is_null());
/// ```
#[derive(Clone, Debug)]
pub enum Json {
    /// JSON `null`.
    Null,
    /// JSON boolean.
    Bool(bool),
    /// A negative integer (a non-negative one may be here too when built by hand).
    Int(i64),
    /// A non-negative integer.
    U64(u64),
    /// A number with a fraction or an exponent, or an integer too big for 64 bits.
    Num(f64),
    /// JSON string.
    Str(String),
    /// JSON array.
    Arr(Vec<Json>),
    /// Keys keep their order; a key found twice is read as its first.
    Obj(Vec<(String, Json)>),
}

impl PartialEq for Json {
    fn eq(&self, other: &Json) -> bool {
        use Json::*;
        match (self, other) {
            (Null, Null) => true,
            (Bool(a), Bool(b)) => a == b,
            (Int(a), Int(b)) => a == b,
            (U64(a), U64(b)) => a == b,
            (Int(a), U64(b)) | (U64(b), Int(a)) => u64::try_from(*a).is_ok_and(|a| a == *b),
            (Num(a), Num(b)) => a == b,
            // A whole float is written as an integer and reads back as one: the same
            // number, when the float holds it exactly.
            (Num(a), Int(b)) | (Int(b), Num(a)) => Num(*a).as_i64() == Some(*b),
            (Num(a), U64(b)) | (U64(b), Num(a)) => Num(*a).as_u64() == Some(*b),
            (Str(a), Str(b)) => a == b,
            (Arr(a), Arr(b)) => a == b,
            (Obj(a), Obj(b)) => a == b,
            _ => false,
        }
    }
}

/// The largest integer an `f64` holds exactly (2^53): an integral `Num` beyond it is
/// not trusted as an id.
const EXACT_IN_F64: f64 = 9_007_199_254_740_992.0;

impl Json {
    /// Builds a JSON object from `(key, value)` pairs.
    pub fn obj(pairs: Vec<(&str, Json)>) -> Json {
        Json::Obj(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
    }

    /// Builds a JSON string value.
    pub fn str(s: impl Into<String>) -> Json {
        Json::Str(s.into())
    }

    /// An integer: `U64` when it isn't negative, so it compares and prints as parsed.
    pub fn int(n: i64) -> Json {
        u64::try_from(n).map_or(Json::Int(n), Json::U64)
    }

    /// Builds a JSON unsigned 64-bit integer value.
    pub fn u64(n: u64) -> Json {
        Json::U64(n)
    }

    /// Looks up `key` in a JSON object, returning `&Json::Null` if absent or not an object.
    pub fn get(&self, key: &str) -> &Json {
        match self {
            Json::Obj(pairs) => pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v)
                .unwrap_or(&Json::Null),
            _ => &Json::Null,
        }
    }

    /// Returns the inner string slice if this value is [`Json::Str`].
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Returns the inner boolean if this value is [`Json::Bool`].
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// An integer that fits `i64`: `Int`, `U64` up to `i64::MAX`, or a whole `Num` an
    /// `f64` holds exactly (what an older writer sent).
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(n) => Some(*n),
            Json::U64(n) => i64::try_from(*n).ok(),
            Json::Num(n) if n.fract() == 0.0 && n.abs() <= EXACT_IN_F64 => Some(*n as i64),
            _ => None,
        }
    }

    /// A non-negative integer: `U64`, a non-negative `Int`, or a whole, non-negative
    /// `Num` an `f64` holds exactly.
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Json::U64(n) => Some(*n),
            Json::Int(n) => u64::try_from(*n).ok(),
            Json::Num(n) if n.fract() == 0.0 && *n >= 0.0 && *n <= EXACT_IN_F64 => Some(*n as u64),
            _ => None,
        }
    }

    /// Any number, integers included (rounded beyond 2^53).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            Json::Int(n) => Some(*n as f64),
            Json::U64(n) => Some(*n as f64),
            _ => None,
        }
    }

    /// Returns the array elements if this value is [`Json::Arr`], else an empty slice.
    pub fn as_arr(&self) -> &[Json] {
        match self {
            Json::Arr(v) => v,
            _ => &[],
        }
    }

    /// Returns the object entries if this value is [`Json::Obj`], else an empty slice.
    pub fn as_obj(&self) -> &[(String, Json)] {
        match self {
            Json::Obj(v) => v,
            _ => &[],
        }
    }

    /// Returns `true` if this value is [`Json::Null`].
    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    /// Looks up `key` as a string slice.
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).as_str()
    }

    /// Looks up `key` as a boolean.
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key).as_bool()
    }

    /// Looks up `key` as a `u64`.
    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.get(key).as_u64()
    }

    /// Looks up `key` as a `u32`.
    pub fn get_u32(&self, key: &str) -> Option<u32> {
        self.get(key).as_u64().and_then(|n| u32::try_from(n).ok())
    }

    /// Looks up `key` as a `u16`.
    pub fn get_u16(&self, key: &str) -> Option<u16> {
        self.get(key).as_u64().and_then(|n| u16::try_from(n).ok())
    }

    /// Looks up `key` as a `u8`.
    pub fn get_u8(&self, key: &str) -> Option<u8> {
        self.get(key).as_u64().and_then(|n| u8::try_from(n).ok())
    }

    /// Looks up `key` as an `i32`.
    pub fn get_i32(&self, key: &str) -> Option<i32> {
        self.get(key).as_i64().and_then(|n| i32::try_from(n).ok())
    }

    /// Optional `u32` field: `Null`/missing -> `Some(None)`, valid `u32` -> `Some(Some(n))`,
    /// anything else -> `None`.
    pub fn get_opt_u32(&self, key: &str) -> Option<Option<u32>> {
        match self.get(key) {
            Json::Null => Some(None),
            n => n.as_u64().and_then(|v| u32::try_from(v).ok()).map(Some),
        }
    }

    /// `u32` field that defaults to `default` when `Null`/missing, failing on non-`u32`.
    pub fn get_u32_or(&self, key: &str, default: u32) -> Option<u32> {
        self.get_opt_u32(key).map(|v| v.unwrap_or(default))
    }

    /// Parses a JSON value from `text`, returning `None` on syntax errors or trailing input.
    pub fn parse(text: &str) -> Option<Json> {
        let mut p = Parser {
            s: text.as_bytes(),
            i: 0,
            depth: 0,
        };
        let v = p.value()?;
        p.ws();
        (p.i == p.s.len()).then_some(v)
    }
}

/// Lightweight value-to-`Json` conversion for `json_obj!`.
pub trait ToJson {
    /// Converts `self` into a [`Json`] value.
    fn to_json(&self) -> Json;
}

impl<T: ToJson + ?Sized> ToJson for &T {
    fn to_json(&self) -> Json {
        (**self).to_json()
    }
}
impl ToJson for Json {
    fn to_json(&self) -> Json {
        self.clone()
    }
}
impl ToJson for bool {
    fn to_json(&self) -> Json {
        Json::Bool(*self)
    }
}
impl ToJson for u8 {
    fn to_json(&self) -> Json {
        Json::u64((*self).into())
    }
}
impl ToJson for u16 {
    fn to_json(&self) -> Json {
        Json::u64((*self).into())
    }
}
impl ToJson for u32 {
    fn to_json(&self) -> Json {
        Json::u64((*self).into())
    }
}
impl ToJson for u64 {
    fn to_json(&self) -> Json {
        Json::u64(*self)
    }
}
impl ToJson for i32 {
    fn to_json(&self) -> Json {
        Json::int((*self).into())
    }
}
impl ToJson for i64 {
    fn to_json(&self) -> Json {
        Json::int(*self)
    }
}
impl ToJson for str {
    fn to_json(&self) -> Json {
        Json::Str(self.to_string())
    }
}
impl ToJson for String {
    fn to_json(&self) -> Json {
        Json::Str(self.clone())
    }
}
impl<T: ToJson> ToJson for Option<T> {
    fn to_json(&self) -> Json {
        self.as_ref().map_or(Json::Null, ToJson::to_json)
    }
}
impl<T: ToJson> ToJson for [T] {
    fn to_json(&self) -> Json {
        Json::Arr(self.iter().map(ToJson::to_json).collect())
    }
}
impl<T: ToJson> ToJson for Vec<T> {
    fn to_json(&self) -> Json {
        self.as_slice().to_json()
    }
}

/// Builds a `Json::Obj` from `key => value` pairs using `ToJson`.
macro_rules! json_obj {
    ( $( $k:expr => $v:expr ),* $(,)? ) => {
        $crate::json::Json::Obj(vec![
            $( ($k.to_string(), $crate::json::ToJson::to_json(&$v)) ),*
        ])
    };
}
pub(crate) use json_obj;

impl std::fmt::Display for Json {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write_value(f, self)
    }
}

pub(crate) fn write_value(out: &mut impl std::fmt::Write, v: &Json) -> std::fmt::Result {
    match v {
        // JSON has no infinity or NaN (1e999 parses as one): written bare, the file
        // wouldn't read back.
        Json::Null => out.write_str("null"),
        Json::Num(n) if !n.is_finite() => out.write_str("null"),
        Json::Bool(b) => out.write_str(if *b { "true" } else { "false" }),
        Json::Int(n) => write!(out, "{n}"),
        Json::U64(n) => write!(out, "{n}"),
        Json::Num(n) if n.fract() == 0.0 && n.abs() < 1e15 => write!(out, "{}", *n as i64),
        Json::Num(n) => write!(out, "{n}"),
        Json::Str(s) => write_str(out, s),
        Json::Arr(items) => {
            out.write_char('[')?;
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.write_char(',')?;
                }
                write_value(out, item)?;
            }
            out.write_char(']')
        }
        Json::Obj(pairs) => {
            out.write_char('{')?;
            for (i, (k, v)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.write_char(',')?;
                }
                write_str(out, k)?;
                out.write_char(':')?;
                write_value(out, v)?;
            }
            out.write_char('}')
        }
    }
}

pub(crate) fn write_str(out: &mut impl std::fmt::Write, s: &str) -> std::fmt::Result {
    out.write_char('"')?;
    let bytes = s.as_bytes();
    let mut start = 0;
    // Scan raw bytes for `"`, `\`, or ASCII control bytes (< 0x20). All three are ASCII (< 0x80),
    // so they cannot appear inside a multi-byte UTF-8 sequence and every slice boundary stays valid.
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0..0x20 => {
                if start < i {
                    out.write_str(&s[start..i])?;
                }
                write!(out, "\\u{b:04x}")?;
                start = i + 1;
                continue;
            }
            _ => continue,
        };
        if start < i {
            out.write_str(&s[start..i])?;
        }
        out.write_str(esc)?;
        start = i + 1;
    }
    if start < bytes.len() {
        out.write_str(&s[start..])?;
    }
    out.write_char('"')
}

/// Arrays and objects nest at most this deep. The parser calls itself for each level,
/// and it reads what other players send (lobby data, match tickets) on the game's own
/// threads: a few kilobytes of '[' ran the stack out, which ends the game with no error.
pub const MAX_DEPTH: usize = 64;

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    depth: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.s.get(self.i).is_some_and(u8::is_ascii_whitespace) {
            self.i += 1;
        }
    }

    fn eat(&mut self, lit: &str) -> bool {
        if self
            .s
            .get(self.i..)
            .is_some_and(|rest| rest.starts_with(lit.as_bytes()))
        {
            self.i += lit.len();
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Option<Json> {
        self.depth += 1;
        let v = if self.depth > MAX_DEPTH {
            None
        } else {
            self.one()
        };
        self.depth -= 1;
        v
    }

    fn one(&mut self) -> Option<Json> {
        self.ws();
        match *self.s.get(self.i)? {
            b'{' => {
                self.i += 1;
                let mut pairs = Vec::new();
                self.ws();
                if self.eat("}") {
                    return Some(Json::Obj(pairs));
                }
                loop {
                    self.ws();
                    let Json::Str(k) = self.value()? else {
                        return None;
                    };
                    self.ws();
                    if !self.eat(":") {
                        return None;
                    }
                    let v = self.value()?;
                    pairs.push((k, v));
                    self.ws();
                    if self.eat(",") {
                        continue;
                    }
                    return self.eat("}").then_some(Json::Obj(pairs));
                }
            }
            b'[' => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.eat("]") {
                    return Some(Json::Arr(items));
                }
                loop {
                    items.push(self.value()?);
                    self.ws();
                    if self.eat(",") {
                        continue;
                    }
                    return self.eat("]").then_some(Json::Arr(items));
                }
            }
            b'"' => {
                self.i += 1;
                let mut start = self.i;
                let mut out: Option<String> = None;
                loop {
                    // Scan contiguous unescaped bytes up to `"`, `\`, or a control byte (< 0x20).
                    // Because all three are ASCII (< 0x80), they cannot appear inside a multi-byte
                    // UTF-8 sequence, so each run can be validated and copied in one pass.
                    while let Some(&b) = self.s.get(self.i) {
                        if b == b'"' || b == b'\\' || b < 0x20 {
                            break;
                        }
                        self.i += 1;
                    }
                    let b = *self.s.get(self.i)?;
                    let run = std::str::from_utf8(self.s.get(start..self.i)?).ok()?;
                    match b {
                        b'"' => {
                            self.i += 1;
                            let s = match out {
                                Some(mut buf) => {
                                    buf.push_str(run);
                                    buf
                                }
                                None => run.to_owned(),
                            };
                            return Some(Json::Str(s));
                        }
                        b'\\' => {
                            let buf = out.get_or_insert_with(String::new);
                            buf.push_str(run);
                            self.i += 1;
                            let e = *self.s.get(self.i)?;
                            self.i += 1;
                            match e {
                                b'"' => buf.push('"'),
                                b'\\' => buf.push('\\'),
                                b'/' => buf.push('/'),
                                b'n' => buf.push('\n'),
                                b'r' => buf.push('\r'),
                                b't' => buf.push('\t'),
                                b'b' => buf.push('\u{8}'),
                                b'f' => buf.push('\u{c}'),
                                b'u' => {
                                    let mut code = self.hex4()?;
                                    if (0xd800..0xdc00).contains(&code) && self.eat("\\u") {
                                        // A high half followed by something that isn't a
                                        // low half is no character.
                                        let low = self.hex4()?;
                                        code = match low.checked_sub(0xdc00) {
                                            Some(low) if low < 0x400 => {
                                                0x10000 + ((code - 0xd800) << 10) + low
                                            }
                                            _ => 0xfffd,
                                        };
                                    }
                                    buf.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                                }
                                _ => return None,
                            }
                            start = self.i;
                        }
                        _ => return None,
                    }
                }
            }
            b't' => self.eat("true").then_some(Json::Bool(true)),
            b'f' => self.eat("false").then_some(Json::Bool(false)),
            b'n' => self.eat("null").then_some(Json::Null),
            _ => {
                let start = self.i;
                while self
                    .s
                    .get(self.i)
                    .is_some_and(|b| matches!(b, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'))
                {
                    self.i += 1;
                }
                let text = std::str::from_utf8(self.s.get(start..self.i)?).ok()?;
                number(text)
            }
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let h = std::str::from_utf8(self.s.get(self.i..self.i + 4)?).ok()?;
        if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        self.i += 4;
        u32::from_str_radix(h, 16).ok()
    }
}

/// A number's text: an integer when it has no fraction or exponent and fits 64 bits,
/// else a finite `f64`. Rejects non-RFC-8259 leading `+`, leading zeros, and overflow.
fn number(text: &str) -> Option<Json> {
    if text.starts_with('+') {
        return None;
    }
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let int_part = unsigned.split(['.', 'e', 'E']).next().unwrap_or("");
    if int_part.is_empty() || (int_part.len() > 1 && int_part.starts_with('0')) {
        return None;
    }
    if !text.contains(['.', 'e', 'E']) {
        if text.starts_with('-') {
            if let Ok(n) = text.parse::<i64>() {
                return Some(Json::Int(n));
            }
        } else if let Ok(n) = text.parse::<u64>() {
            return Some(Json::U64(n));
        }
    }
    text.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .map(Json::Num)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_service_shapes() {
        let text = r#"{"Creator":{"Entity":{"Id":"AB12","Type":"title_player_account"},"Attributes":{"EscapedDataObject":"{\"PASS\":\"AAAAA\",\"ROLES\":[\"ALLY\"]}"}},"GiveUpAfterSeconds":120,"QueueName":"coop","x":-1.5e2,"t":true,"n":null,"u":"é😀"}"#;
        let v = Json::parse(text).expect("parses");
        assert_eq!(v.get("QueueName").as_str(), Some("coop"));
        assert_eq!(v.get("GiveUpAfterSeconds").as_f64(), Some(120.0));
        assert_eq!(v.get("GiveUpAfterSeconds").as_u64(), Some(120));
        assert_eq!(v.get("x").as_f64(), Some(-150.0));
        assert_eq!(v.get("t").as_bool(), Some(true));
        assert_eq!(v.get("u").as_str(), Some("é😀"));
        let inner = v.get("Creator").get("Attributes").get("EscapedDataObject");
        let data = Json::parse(inner.as_str().unwrap()).unwrap();
        assert_eq!(data.get("PASS").as_str(), Some("AAAAA"));
        assert_eq!(data.get("ROLES").as_arr().len(), 1);
        assert!(v.get("missing").is_null());
        assert_eq!(Json::parse(&v.to_string()), Some(v));
        assert_eq!(Json::parse("{\"a\":1} x"), None);
        // Out-of-range numbers are rejected at parse time; manually constructed
        // non-finite values still serialize as null, not "inf".
        assert_eq!(Json::parse("{\"v\":1e999}"), None);
        assert_eq!(Json::Num(f64::INFINITY).to_string(), "null");
        assert_eq!(Json::Num(f64::NAN).to_string(), "null");
        // Non-RFC-8259 leading `+` and invalid leading zeros are rejected.
        for bad in ["+1", "+0", "007", "01", "-01", "00.5", ".5", "-", "+"] {
            assert_eq!(Json::parse(bad), None, "bad number={bad}");
        }
    }

    /// 64-bit ids come back to the last digit; through an f64 they didn't.
    #[test]
    fn integers_keep_every_bit() {
        let steam_id = 76561198012345679u64;
        assert_ne!(
            steam_id as f64 as u64, steam_id,
            "the case an f64 gets wrong"
        );
        let v = Json::parse(&format!(
            "{{\"id\":{steam_id},\"max\":{},\"neg\":{}}}",
            u64::MAX,
            i64::MIN
        ))
        .unwrap();
        assert_eq!(v.get("id"), &Json::U64(steam_id));
        assert_eq!(v.get("id").as_u64(), Some(steam_id));
        assert_eq!(v.get("max").as_u64(), Some(u64::MAX));
        assert_eq!(v.get("max").as_i64(), None, "past i64::MAX");
        assert_eq!(v.get("neg"), &Json::Int(i64::MIN));
        assert_eq!(v.get("neg").as_i64(), Some(i64::MIN));
        assert_eq!(v.get("neg").as_u64(), None);
        assert_eq!(
            v.to_string(),
            format!(
                "{{\"id\":{steam_id},\"max\":{},\"neg\":{}}}",
                u64::MAX,
                i64::MIN
            )
        );
        // Built either way, the same value is the same JSON.
        assert_eq!(Json::Int(7), Json::U64(7));
        assert_eq!(Json::int(7), Json::U64(7));
        assert_eq!(Json::int(-7), Json::Int(-7));
        assert_ne!(Json::Int(-1), Json::U64(u64::MAX));
        assert_eq!(Json::Num(-150.0), Json::Int(-150));
        assert_eq!(Json::U64(120), Json::Num(120.0));
        assert_ne!(Json::Num(120.5), Json::U64(120));
        assert_ne!(Json::Num(steam_id as f64), Json::U64(steam_id), "not exact");
        assert_eq!(Json::Int(5).as_u64(), Some(5));
        assert_eq!(Json::U64(5).as_i64(), Some(5));
        // Floats stay floats; a whole one an older writer sent still reads as an id.
        assert_eq!(Json::parse("2.5"), Some(Json::Num(2.5)));
        assert_eq!(Json::parse("1e3").and_then(|v| v.as_u64()), Some(1000));
        assert_eq!(Json::Num(42.0).as_u64(), Some(42));
        assert_eq!(Json::Num(-1.0).as_u64(), None);
        assert_eq!(Json::Num(1.5).as_i64(), None);
        assert_eq!(Json::Num(1e300).as_u64(), None, "not exact");
        // Past 64 bits: a float, not an error.
        assert!(matches!(
            Json::parse("18446744073709551616"),
            Some(Json::Num(_))
        ));
        assert!(matches!(
            Json::parse("-9223372036854775809"),
            Some(Json::Num(_))
        ));
        assert_eq!(Json::parse("-0"), Some(Json::U64(0)));
        assert_eq!(Json::parse("1-2"), None);
    }

    #[test]
    fn strings_are_escaped_and_unescaped() {
        let s = "quote \" backslash \\ newline \n tab \t bell \u{7} é😀";
        let written = Json::str(s).to_string();
        assert_eq!(
            written,
            "\"quote \\\" backslash \\\\ newline \\n tab \\t bell \\u0007 é😀\""
        );
        assert_eq!(Json::parse(&written), Some(Json::str(s)));
        assert_eq!(Json::parse(r#""é\b\f\/""#), Some(Json::str("é\u{8}\u{c}/")));
    }

    #[test]
    fn rejects_invalid_string_escapes() {
        assert_eq!(Json::parse(r#""\a""#), None);
        assert_eq!(Json::parse(r#""\x41""#), None);
        assert_eq!(Json::parse("\"\\é\""), None);
        assert_eq!(Json::parse(r#""\u+041""#), None);
        assert_eq!(Json::parse(r#""\u-041""#), None);
    }

    #[test]
    fn deep_nesting_is_refused_not_followed() {
        let nest =
            |open: &str, close: &str, n: usize| format!("{}1{}", open.repeat(n), close.repeat(n));
        assert!(Json::parse(&nest("[", "]", MAX_DEPTH - 1)).is_some());
        assert!(Json::parse(&nest("{\"a\":", "}", MAX_DEPTH - 1)).is_some());
        // On a small stack: without the limit this ends the test run, as it ended games.
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                for n in [MAX_DEPTH, 1000, 100_000] {
                    assert_eq!(Json::parse(&nest("[", "]", n)), None);
                    assert_eq!(Json::parse(&nest("{\"a\":", "}", n)), None);
                    assert_eq!(Json::parse(&"[".repeat(n)), None);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn half_a_surrogate_pair_is_no_character() {
        // A string of escapes: each code as a backslash, 'u' and four hex digits.
        let text = |codes: &[&str], tail: &str| {
            format!(
                "\"{}{tail}\"",
                codes
                    .iter()
                    .map(|c| format!("{}u{c}", char::from(92u8)))
                    .collect::<String>()
            )
        };
        assert_eq!(
            Json::parse(&text(&["d83d", "de00"], "")),
            Some(Json::str(char::from_u32(0x1f600).unwrap().to_string()))
        );
        let lone = char::from_u32(0xfffd).unwrap();
        assert_eq!(
            Json::parse(&text(&["d83d", "0041"], "")),
            Some(Json::str(lone.to_string()))
        );
        assert_eq!(
            Json::parse(&text(&["d83d", "ffff"], "")),
            Some(Json::str(lone.to_string()))
        );
        assert_eq!(
            Json::parse(&text(&["d83d"], "x")),
            Some(Json::str(format!("{lone}x")))
        );
    }

    #[test]
    fn parses_large_payloads_and_mixed_escapes() {
        for size in [16 * 1024, 256 * 1024] {
            let chunk = r#"abc_é_中_😀_\"\\_\n_end|"#;
            let body = chunk.repeat((size / chunk.len()) + 1);
            let long_unescaped = "z".repeat(size);
            let text = format!(r#"{{"k":"v","u":"{long_unescaped}","m":"{body}","tail":42}}"#);
            let parsed = Json::parse(&text).expect("large payload parses");
            assert_eq!(parsed.get_str("k"), Some("v"));
            assert_eq!(parsed.get_str("u").map(str::len), Some(size));
            assert_eq!(parsed.get_u64("tail"), Some(42));
            assert!(parsed.get_str("m").is_some_and(|s| s.contains("😀")));
        }
    }

    #[test]
    fn parses_multibyte_utf8_unescaped_and_interleaved_with_escapes() {
        let two = "éñ";
        let three = "中文日本語";
        let four = "😀🎮🚀";
        let plain = format!(r#""{two}-{three}-{four}""#);
        assert_eq!(
            Json::parse(&plain),
            Some(Json::str(format!("{two}-{three}-{four}")))
        );

        let mixed = format!("\"{two}\\\"{three}\\\\{four}\\n{four}\\uD83D\\uDE00{two}\"");
        let expected = format!("{two}\"{three}\\{four}\n{four}😀{two}");
        assert_eq!(Json::parse(&mixed), Some(Json::str(expected)));
    }

    #[test]
    fn rejects_malformed_strings_control_chars_and_invalid_utf8() {
        // Unescaped ASCII control characters (< 0x20) are invalid per RFC 8259.
        for ctrl in 0x00u8..0x20 {
            let raw = format!("\"a{}b\"", char::from(ctrl));
            assert_eq!(Json::parse(&raw), None, "ctrl 0x{ctrl:02x}");
        }

        // Unterminated strings and truncated escapes.
        for bad in [
            "\"",
            "\"unterminated",
            "\"abc\\",
            "\"abc\\u",
            "\"abc\\u12",
            "\"abc\\u123",
            "\"abc\\ud83d\\u",
            "\"abc\\ud83d\\u12",
            "\"abc\\ud83d\\u123",
        ] {
            assert_eq!(Json::parse(bad), None, "bad={bad}");
        }

        // Invalid UTF-8 bytes mid-run via Parser directly.
        for raw in [
            &b"\"ok\xffend\""[..],
            &b"\"ok\xc3\""[..],
            &b"\"ok\xe4\xb8\""[..],
            &b"\"ok\xf0\x9f\x98\\nend\""[..],
        ] {
            let mut p = Parser {
                s: raw,
                i: 0,
                depth: 0,
            };
            assert_eq!(p.value(), None, "invalid utf8={raw:?}");
        }
    }

    #[test]
    fn write_str_handles_empty_escapes_control_bytes_and_utf8() {
        let mut out = String::new();
        let check = |out: &mut String, input: &str, expected: &str| {
            out.clear();
            assert_eq!(write_str(out, input), Ok(()));
            assert_eq!(out.as_str(), expected, "input={input:?}");
            assert_eq!(
                Json::parse(out),
                Some(Json::str(input)),
                "roundtrip={input:?}"
            );
        };

        // Empty string and single-char escapes.
        check(&mut out, "", "\"\"");
        check(&mut out, "\"", "\"\\\"\"");
        check(&mut out, "\\", "\"\\\\\"");
        check(&mut out, "\n", "\"\\n\"");
        check(&mut out, "\r", "\"\\r\"");
        check(&mut out, "\t", "\"\\t\"");

        // Consecutive escapes at start, middle, and end.
        check(&mut out, "\"\"\\\\\n\r\t", "\"\\\"\\\"\\\\\\\\\\n\\r\\t\"");
        check(&mut out, "a\"\\b", "\"a\\\"\\\\b\"");
        check(&mut out, "plain", "\"plain\"");

        // All ASCII control bytes 0x00..=0x1f.
        for ctrl in 0x00u8..=0x1f {
            let s = format!("x{}y", char::from(ctrl));
            let expected = match ctrl {
                b'\n' => "\"x\\ny\"".to_owned(),
                b'\r' => "\"x\\ry\"".to_owned(),
                b'\t' => "\"x\\ty\"".to_owned(),
                _ => format!("\"x\\u{ctrl:04x}y\""),
            };
            check(&mut out, &s, &expected);
        }

        // Multi-byte UTF-8 (accented, CJK, emoji) interleaved with quotes, backslashes, controls.
        let mixed = "éñ\"中文\\日本語\n😀\u{0000}\u{001f}🎮\r\t🚀";
        let expected = "\"éñ\\\"中文\\\\日本語\\n😀\\u0000\\u001f🎮\\r\\t🚀\"";
        check(&mut out, mixed, expected);

        // Clean multi-byte run with no escapes.
        check(&mut out, "café 中文 😀🎮", "\"café 中文 😀🎮\"");
    }
}
