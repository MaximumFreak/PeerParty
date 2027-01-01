//! Demonware's bit buffers: values packed bit by bit, the lowest first. The first bit says
//! whether each value comes after its type (5 bits). The game's do; it takes ours without.

#[derive(Default)]
pub struct Writer {
    bytes: Vec<u8>,
    len: usize,
}

impl Writer {
    /// A buffer without types.
    pub fn new() -> Self {
        let mut w = Self::default();
        w.bits(0, 1);
        w
    }

    pub fn bits(&mut self, value: u64, n: usize) {
        for i in 0..n {
            if self.len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            let bit = ((value >> i) & 1) as u8;
            if let Some(last) = self.bytes.last_mut() {
                *last |= bit << (self.len % 8);
            }
            self.len += 1;
        }
    }

    pub fn u8(&mut self, v: u8) {
        self.bits(v.into(), 8);
    }

    pub fn u32(&mut self, v: u32) {
        self.bits(v.into(), 32);
    }

    pub fn u64(&mut self, v: u64) {
        self.bits(v, 64);
    }

    pub fn raw(&mut self, v: &[u8]) {
        for &b in v {
            self.u8(b);
        }
    }

    pub fn blob(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.raw(v);
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

/// A value as the game sends it, with its type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// Its type and its bits.
    Number(u8, u64),
    Blob(Vec<u8>),
    /// Without the zero it ends with.
    Text(Vec<u8>),
}

const BLOB: u8 = 19;
const TEXT: u8 = 16;
/// Longer than any of the game's.
const MAX_TEXT: usize = 4096;
const U32: u8 = 8;

/// How many bits a value of a type has; 0 for the types the game does not send.
fn size(kind: u8) -> usize {
    match kind {
        1 => 1,
        2 | 3 => 8,
        4..=6 => 16,
        7 | 8 | 13 => 32,
        9 | 10 | 14 => 64,
        _ => 0,
    }
}

impl Value {
    pub fn blob(&self) -> Option<&[u8]> {
        match self {
            Self::Blob(b) => Some(b),
            _ => None,
        }
    }

    pub fn number(&self) -> Option<u64> {
        match self {
            Self::Number(_, v) => Some(*v),
            _ => None,
        }
    }

    /// Writes it without its type.
    pub fn write(&self, w: &mut Writer) {
        match self {
            Self::Number(kind, v) => w.bits(*v, size(*kind)),
            Self::Blob(b) => w.blob(b),
            Self::Text(t) => {
                w.raw(t);
                w.u8(0);
            }
        }
    }

    /// As text, for a match shared with the other players.
    pub fn encode(&self) -> String {
        match self {
            Self::Number(kind, v) => format!("{kind}={v:x}"),
            Self::Blob(b) => format!("{BLOB}={}", super::hex(b)),
            Self::Text(t) => format!("{TEXT}={}", super::hex(t)),
        }
    }

    pub fn decode(text: &str) -> Option<Self> {
        let (kind, v) = text.split_once('=')?;
        let kind: u8 = kind.parse().ok()?;
        if kind == BLOB {
            return unhex(v).map(Self::Blob);
        }
        if kind == TEXT {
            return unhex(v).filter(|t| !t.contains(&0)).map(Self::Text);
        }
        let bits = size(kind);
        let v = u64::from_str_radix(v, 16).ok()?;
        (bits > 0 && (bits == 64 || v >> bits == 0)).then_some(Self::Number(kind, v))
    }
}

use crate::util::encoding::unhex;

pub struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    typed: bool,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Option<Self> {
        let mut r = Self {
            data,
            at: 0,
            typed: false,
        };
        r.typed = r.bits(1)? == 1;
        Some(r)
    }

    pub fn bits(&mut self, n: usize) -> Option<u64> {
        if n > 64 {
            return None;
        }
        let end = self.at.checked_add(n)?;
        let total_bits = self.data.len().checked_mul(8)?;
        if end > total_bits {
            return None;
        }
        let mut v = 0;
        for i in 0..n {
            let byte = self.data.get(self.at / 8).copied()?;
            let bit = (byte >> (self.at % 8)) & 1;
            v |= u64::from(bit) << i;
            self.at += 1;
        }
        Some(v)
    }

    pub fn raw(&mut self, n: usize) -> Option<Vec<u8>> {
        let need_bits = n.checked_mul(8)?;
        let total_bits = self.data.len().checked_mul(8)?;
        if need_bits > total_bits.saturating_sub(self.at) {
            return None;
        }
        (0..n).map(|_| self.bits(8).map(|b| b as u8)).collect()
    }

    /// A u32, after its type if the buffer has them.
    pub fn u32(&mut self) -> Option<u32> {
        if self.typed && self.bits(5)? != u64::from(U32) {
            return None;
        }
        self.bits(32).map(|v| v as u32)
    }

    /// The next value of a buffer with types; `None` at the first thing that is not one,
    /// such as the zeros at the end.
    pub fn value(&mut self) -> Option<Value> {
        if !self.typed {
            return None;
        }
        let kind = self.bits(5)? as u8;
        if kind == BLOB {
            let n = self.u32()? as usize;
            return self.raw(n).map(Value::Blob);
        }
        if kind == TEXT {
            return self.text().map(Value::Text);
        }
        let n = size(kind);
        if n == 0 {
            return None;
        }
        self.bits(n).map(|v| Value::Number(kind, v))
    }

    fn text(&mut self) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        while out.len() < MAX_TEXT {
            match self.bits(8)? as u8 {
                0 => return Some(out),
                b => out.push(b),
            }
        }
        None
    }

    pub fn values(&mut self) -> Vec<Value> {
        std::iter::from_fn(|| self.value()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::unhex;

    #[test]
    fn unhex_decodes_valid_hex_and_rejects_invalid_inputs() {
        let hex64 = "000102030405060708090a0B0c0D0e0F101112131415161718191a1B1c1D1e1F";
        let expected: Vec<u8> = (0u8..32).collect();
        assert_eq!(unhex(hex64), Some(expected));
        assert_eq!(unhex(""), Some(Vec::new()));
        assert_eq!(unhex("abc"), None);
        assert_eq!(unhex("+f"), None);
        assert_eq!(unhex("zz"), None);
        assert_eq!(unhex("é"), None);
    }

    #[test]
    fn reader_bits_rejects_width_over_64_and_overflow() {
        let data = [0u8; 16];
        let mut r = super::Reader::new(&data).expect("header");
        assert_eq!(r.bits(65), None);
        assert_eq!(r.bits(usize::MAX), None);
    }
}
