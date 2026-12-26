//! Downward-only leaf wire codec and shared helpers for `demonware`.
//!
//! Zero `super::` imports: `lobby`, `mm`, `storage`, and `mod` all depend downward on
//! `wire` rather than cross-importing `typed`, `Reader`, `blob`, `hex`, and `lock_sdk`.

/// Bytes as lowercase hex, for logging and LAN presence encoding.
pub(crate) fn hex(data: &[u8]) -> String {
    peerparty_base::hex(data)
}

pub(crate) fn lock_sdk<'a, L: crate::sys::Lockable + ?Sized>(
    m: &'a L,
    name: &'static str,
) -> crate::sys::lock_order::OrderedGuard<L::Guard<'a>> {
    crate::sys::lock_order::lock_ordered(m, crate::sys::lock_order::LockLevel::SdkState, name)
}

/// Type tag for a NUL-terminated string.
pub const STRING: u8 = 0x10;
/// Type tag for a length-prefixed byte blob.
pub const BLOB: u8 = 0x13;

/// Demonware's typed encoding (byte_buffer with data types): a type byte, then the value.
pub mod typed {
    /// Type tag for a boolean byte.
    pub const BOOL: u8 = 1;
    /// Type tag for an unsigned 8-bit integer.
    pub const UBYTE: u8 = 3;
    /// Type tag for a little-endian unsigned 16-bit integer.
    pub const UINT16: u8 = 6;
    /// Type tag for a little-endian unsigned 32-bit integer.
    pub const UINT32: u8 = 8;
    /// Type tag for a little-endian unsigned 64-bit integer.
    pub const UINT64: u8 = 10;
    /// Type tag for a little-endian 32-bit float.
    pub const FLOAT32: u8 = 13;

    /// Appends a typed unsigned byte to `out`.
    pub fn u8(out: &mut Vec<u8>, v: u8) {
        out.extend_from_slice(&[UBYTE, v]);
    }
    /// Appends a typed little-endian `u16` to `out`.
    pub fn u16(out: &mut Vec<u8>, v: u16) {
        out.push(UINT16);
        out.extend_from_slice(&v.to_le_bytes());
    }
    /// Appends a typed little-endian `u32` to `out`.
    pub fn u32(out: &mut Vec<u8>, v: u32) {
        out.push(UINT32);
        out.extend_from_slice(&v.to_le_bytes());
    }
    /// Appends a typed little-endian `u64` to `out`.
    pub fn u64(out: &mut Vec<u8>, v: u64) {
        out.push(UINT64);
        out.extend_from_slice(&v.to_le_bytes());
    }
    /// Appends a typed little-endian `f32` to `out`.
    pub fn f32(out: &mut Vec<u8>, v: f32) {
        out.push(FLOAT32);
        out.extend_from_slice(&v.to_le_bytes());
    }
    /// Appends a typed boolean byte to `out`.
    pub fn bool(out: &mut Vec<u8>, v: bool) {
        out.extend_from_slice(&[BOOL, v as u8]);
    }
    /// A string: its bytes and a NUL, no length.
    pub fn string(out: &mut Vec<u8>, v: &[u8]) {
        out.push(super::STRING);
        out.extend_from_slice(v);
        out.push(0);
    }
}

/// A typed-encoding reader (`typed`): each value after its type byte.
pub struct Reader<'a> {
    b: &'a [u8],
    /// Current byte offset into the input slice.
    pub at: usize,
}

impl<'a> Reader<'a> {
    /// Creates a new reader positioned at the start of `b`.
    pub fn new(b: &'a [u8]) -> Self {
        Reader { b, at: 0 }
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }

    fn tag(&mut self, t: u8) -> Option<()> {
        (self.take(1)?[0] == t).then_some(())
    }

    /// Reads a typed boolean value.
    pub fn bool(&mut self) -> Option<bool> {
        self.tag(typed::BOOL)?;
        Some(self.take(1)?[0] != 0)
    }

    /// Reads a typed little-endian `u16` value.
    pub fn u16(&mut self) -> Option<u16> {
        self.tag(typed::UINT16)?;
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }

    /// Reads a typed little-endian `u32` value.
    pub fn u32(&mut self) -> Option<u32> {
        self.tag(typed::UINT32)?;
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    /// Reads a typed little-endian `u64` value.
    pub fn u64(&mut self) -> Option<u64> {
        self.tag(typed::UINT64)?;
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    /// Reads a typed length-prefixed byte blob.
    pub fn blob(&mut self) -> Option<&'a [u8]> {
        self.tag(BLOB)?;
        let n = self.u32()? as usize;
        self.take(n)
    }

    /// Reads a typed NUL-terminated string.
    pub fn string(&mut self) -> Option<&'a [u8]> {
        self.tag(STRING)?;
        let rest = self.b.get(self.at..)?;
        let n = rest.iter().position(|c| *c == 0)?;
        self.at += n + 1;
        Some(&rest[..n])
    }

    /// Returns the remaining unread bytes.
    pub fn rest(&self) -> &'a [u8] {
        self.b.get(self.at..).unwrap_or_default()
    }
}

/// Appends a typed length-prefixed byte blob to `out`.
pub fn blob(out: &mut Vec<u8>, v: &[u8]) {
    out.push(BLOB);
    typed::u32(out, v.len() as u32);
    out.extend_from_slice(v);
}

#[cfg(test)]
mod tests {
    use super::hex;

    #[test]
    fn hex_matches_lowercase_edges_and_all_bytes() {
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&[0x00, 0x0f, 0x10, 0xab, 0xff]), "000f10abff");
        let all_bytes: Vec<u8> = (0u8..=255).collect();
        let expected: String = all_bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex(&all_bytes), expected);
    }
}
