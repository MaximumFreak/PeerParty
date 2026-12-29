//! EA Blaze Heat / Heat2 TDF (Type-Data-Format) binary encoder and decoder.
//!
//! Each tagged field begins with a 4-byte header: a 4-character ASCII tag packed
//! into 3 bytes (6 bits per character) followed by 1 byte identifying the wire
//! type. All decoders enforce hard recursion, element-count, and payload-size
//! limits so untrusted or truncated inputs can never panic or exhaust memory.

use std::collections::BTreeMap;

/// Maximum nesting depth for groups, lists, maps, and unions.
const MAX_DEPTH: usize = 32;
/// Maximum elements decoded for a single list, varint list, or map.
const MAX_ITEMS: usize = 4096;
/// Maximum byte length for a single string or blob field.
const MAX_BLOB: usize = 512 * 1024;
/// Maximum bytes consumed by a single Heat2 varint (64-bit signed value).
const MAX_VARINT_BYTES: usize = 10;

/// Blaze TDF wire type identifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TdfType {
    /// Variable-length signed integer.
    VarInt = 0x00,
    /// Length-prefixed UTF-8 string (NUL-terminated on wire).
    String = 0x01,
    /// Length-prefixed raw byte blob.
    Blob = 0x02,
    /// Nested struct/group of tagged fields.
    Group = 0x03,
    /// Homogeneous list of values.
    List = 0x04,
    /// Key-value map of values.
    Map = 0x05,
    /// Discriminated union.
    Union = 0x06,
    /// List of variable-length signed integers.
    VarIntList = 0x07,
    /// `(component, entity_type)` pair.
    ObjectType = 0x08,
    /// `(component, entity_type, entity_id)` triple.
    ObjectId = 0x09,
    /// 32-bit big-endian IEEE 754 float.
    Float = 0x0A,
    /// Generic dynamically-typed wrapper.
    Generic = 0x0C,
}

impl TdfType {
    /// Converts a wire type byte into a `TdfType`.
    pub fn from_u8(b: u8) -> Option<Self> {
        match b {
            0x00 => Some(Self::VarInt),
            0x01 => Some(Self::String),
            0x02 => Some(Self::Blob),
            0x03 => Some(Self::Group),
            0x04 => Some(Self::List),
            0x05 => Some(Self::Map),
            0x06 => Some(Self::Union),
            0x07 => Some(Self::VarIntList),
            0x08 => Some(Self::ObjectType),
            0x09 => Some(Self::ObjectId),
            0x0A => Some(Self::Float),
            0x0C => Some(Self::Generic),
            _ => None,
        }
    }
}

/// A 4-character Blaze TDF tag (e.g. `"ADDR"`, `"GID "`, `"CONF"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TdfTag(pub [u8; 4]);

impl TdfTag {
    /// Creates a tag from up to 4 ASCII characters (padded with NULs).
    pub fn from_str_lossy(s: &str) -> Self {
        let mut out = [0u8; 4];
        for (dst, &b) in out.iter_mut().zip(s.as_bytes().iter()) {
            *dst = b;
        }
        Self(out)
    }

    /// Packs the 4-character tag into Blaze's 3-byte 6-bit-per-char representation.
    pub fn encode(self) -> [u8; 3] {
        let pack = |b: u8| -> u32 {
            if b == 0 || b == b' ' {
                0
            } else {
                u32::from(b.saturating_sub(0x20) & 0x3F)
            }
        };
        let v = (pack(self.0[0]) << 18)
            | (pack(self.0[1]) << 12)
            | (pack(self.0[2]) << 6)
            | pack(self.0[3]);
        [
            ((v >> 16) & 0xFF) as u8,
            ((v >> 8) & 0xFF) as u8,
            (v & 0xFF) as u8,
        ]
    }

    /// Unpacks 3 wire bytes into a 4-character tag.
    pub fn decode(raw: [u8; 3]) -> Self {
        let v = (u32::from(raw[0]) << 16) | (u32::from(raw[1]) << 8) | u32::from(raw[2]);
        let unpack = |shift: u32| -> u8 {
            let c = ((v >> shift) & 0x3F) as u8;
            if c == 0 { 0 } else { c + 0x20 }
        };
        Self([unpack(18), unpack(12), unpack(6), unpack(0)])
    }

    /// Returns the tag trimmed of trailing NULs as a displayable string.
    #[cfg(test)]
    pub fn as_str(&self) -> String {
        let len = self.0.iter().position(|&b| b == 0).unwrap_or(4);
        String::from_utf8_lossy(&self.0[..len]).into_owned()
    }
}

/// Blaze ObjectType pair `(component, entity_type)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TdfObjectType {
    /// Blaze component identifier.
    pub component: u16,
    /// Entity type within the component.
    pub entity_type: u16,
}

/// Blaze ObjectId triple `(component, entity_type, entity_id)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TdfObjectId {
    /// Blaze component identifier.
    pub component: u16,
    /// Entity type within the component.
    pub entity_type: u16,
    /// Unique entity identifier.
    pub entity_id: i64,
}

/// Blaze tagged union: `active_member == 0x7F` means unset.
#[derive(Clone, Debug, PartialEq)]
pub struct TdfUnion {
    /// Discriminant selecting the active union member (`0x7F` when unset).
    pub active_member: u8,
    /// Active member tag and value, if set.
    pub value: Option<(TdfTag, Box<TdfValue>)>,
}

/// Decoded or constructed Blaze TDF value.
#[derive(Clone, Debug, PartialEq)]
pub enum TdfValue {
    /// Variable-length signed integer.
    VarInt(i64),
    /// Length-prefixed UTF-8 string.
    String(String),
    /// Length-prefixed raw byte blob.
    Blob(Vec<u8>),
    /// Nested struct/group of tagged fields.
    Group(Vec<(TdfTag, TdfValue)>),
    /// Homogeneous list of values.
    List {
        /// Wire type of each list element.
        elem_type: TdfType,
        /// List element values.
        items: Vec<TdfValue>,
    },
    /// Key-value map of values.
    Map {
        /// Wire type of map keys.
        key_type: TdfType,
        /// Wire type of map values.
        val_type: TdfType,
        /// Map key-value entry pairs.
        entries: Vec<(TdfValue, TdfValue)>,
    },
    /// Discriminated union.
    Union(TdfUnion),
    /// List of variable-length signed integers.
    VarIntList(Vec<i64>),
    /// `(component, entity_type)` pair.
    ObjectType(TdfObjectType),
    /// `(component, entity_type, entity_id)` triple.
    ObjectId(TdfObjectId),
    /// 32-bit IEEE 754 float.
    Float(f32),
    /// Generic dynamically-typed wrapper.
    Generic {
        /// Numeric TDF type identifier for the wrapped value.
        tdf_id: i64,
        /// Wrapped member tag and value, if present.
        value: Option<(TdfTag, Box<TdfValue>)>,
    },
}

impl TdfValue {
    /// Returns the Blaze wire type byte corresponding to this value.
    pub fn wire_type(&self) -> TdfType {
        match self {
            Self::VarInt(_) => TdfType::VarInt,
            Self::String(_) => TdfType::String,
            Self::Blob(_) => TdfType::Blob,
            Self::Group(_) => TdfType::Group,
            Self::List { .. } => TdfType::List,
            Self::Map { .. } => TdfType::Map,
            Self::Union(_) => TdfType::Union,
            Self::VarIntList(_) => TdfType::VarIntList,
            Self::ObjectType(_) => TdfType::ObjectType,
            Self::ObjectId(_) => TdfType::ObjectId,
            Self::Float(_) => TdfType::Float,
            Self::Generic { .. } => TdfType::Generic,
        }
    }

    /// Returns the inner integer if this value is a [`TdfValue::VarInt`].
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::VarInt(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the inner integer as `u64` if this value is a non-negative [`TdfValue::VarInt`].
    pub fn as_u64(&self) -> Option<u64> {
        self.as_i64().and_then(|v| u64::try_from(v).ok())
    }

    /// Returns the inner string slice if this value is a [`TdfValue::String`].
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns the inner field slice if this value is a [`TdfValue::Group`].
    pub fn as_group(&self) -> Option<&[(TdfTag, TdfValue)]> {
        match self {
            Self::Group(fields) => Some(fields.as_slice()),
            _ => None,
        }
    }

    /// Extracts string-to-string entries if this value is a [`TdfValue::Map`].
    pub fn as_string_map(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        if let Self::Map { entries, .. } = self {
            for (k, v) in entries {
                if let (Some(ks), Some(vs)) = (k.as_str(), v.as_str()) {
                    out.insert(ks.to_string(), vs.to_string());
                }
            }
        }
        out
    }

    /// Helper for building a string-to-string TDF map with sorted keys.
    pub fn string_map(map: &BTreeMap<String, String>) -> Self {
        Self::Map {
            key_type: TdfType::String,
            val_type: TdfType::String,
            entries: map
                .iter()
                .map(|(k, v)| (Self::String(k.clone()), Self::String(v.clone())))
                .collect(),
        }
    }

    /// Helper for building an unset union (`active_member = 0x7F`).
    pub fn unset_union() -> Self {
        Self::Union(TdfUnion {
            active_member: 0x7F,
            value: None,
        })
    }

    /// Helper for building a set union with standard `"VALU"` member tag.
    pub fn union_valu(active_member: u8, val: TdfValue) -> Self {
        Self::Union(TdfUnion {
            active_member,
            value: Some((TdfTag::from_str_lossy("VALU"), Box::new(val))),
        })
    }
}

/// Finds a tagged field in a slice of `(TdfTag, TdfValue)`.
pub fn find_field<'a>(fields: &'a [(TdfTag, TdfValue)], tag: &str) -> Option<&'a TdfValue> {
    let want = TdfTag::from_str_lossy(tag);
    fields.iter().find(|(t, _)| *t == want).map(|(_, v)| v)
}

/// Writes a signed Heat2 varint into `out`.
pub fn encode_varint(out: &mut Vec<u8>, value: i64) {
    if value == 0 {
        out.push(0);
        return;
    }
    let negative = value < 0;
    let mut mag = value.unsigned_abs();
    let mut first = (mag & 0x3F) as u8;
    if negative {
        first |= 0x40;
    }
    mag >>= 6;
    if mag > 0 {
        first |= 0x80;
    }
    out.push(first);
    while mag > 0 {
        let mut byte = (mag & 0x7F) as u8;
        mag >>= 7;
        if mag > 0 {
            byte |= 0x80;
        }
        out.push(byte);
    }
}

/// Reads a signed Heat2 varint from `buf` at `*pos`.
pub fn decode_varint(buf: &[u8], pos: &mut usize) -> Option<i64> {
    let first = *buf.get(*pos)?;
    *pos += 1;
    let negative = (first & 0x40) != 0;
    let mut mag = u64::from(first & 0x3F);
    let mut shift = 6u32;
    let mut cont = (first & 0x80) != 0;
    let mut count = 1usize;

    while cont {
        if count >= MAX_VARINT_BYTES || shift >= 64 {
            return None;
        }
        let b = *buf.get(*pos)?;
        *pos += 1;
        count += 1;
        if shift == 62 && (b & 0xFC) != 0 {
            return None;
        }
        mag |= u64::from(b & 0x7F).checked_shl(shift)?;
        shift += 7;
        cont = (b & 0x80) != 0;
    }

    if negative {
        if mag == (i64::MAX as u64) + 1 {
            Some(i64::MIN)
        } else {
            i64::try_from(mag).ok().map(|v| -v)
        }
    } else {
        i64::try_from(mag).ok()
    }
}

/// Builder for encoding Blaze TDF payloads.
#[derive(Default)]
pub struct TdfWriter {
    buf: Vec<u8>,
}

impl TdfWriter {
    /// Creates an empty TDF payload writer.
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Consumes the writer and returns the encoded TDF bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// Writes a tagged field `(tag, value)`.
    pub fn field(&mut self, tag: &str, value: &TdfValue) -> &mut Self {
        self.write_tagged(TdfTag::from_str_lossy(tag), value);
        self
    }

    /// Writes an integer field.
    pub fn int(&mut self, tag: &str, value: i64) -> &mut Self {
        self.field(tag, &TdfValue::VarInt(value))
    }

    /// Writes a string field.
    pub fn string(&mut self, tag: &str, value: &str) -> &mut Self {
        self.buf
            .extend_from_slice(&TdfTag::from_str_lossy(tag).encode());
        self.buf.push(TdfType::String as u8);
        self.write_str_bytes(value);
        self
    }

    fn write_str_bytes(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let len = i64::try_from(bytes.len().saturating_add(1)).unwrap_or(1);
        encode_varint(&mut self.buf, len);
        self.buf.extend_from_slice(bytes);
        self.buf.push(0);
    }

    fn write_tagged(&mut self, tag: TdfTag, value: &TdfValue) {
        self.buf.extend_from_slice(&tag.encode());
        self.buf.push(value.wire_type() as u8);
        self.write_value(value);
    }

    fn write_value(&mut self, value: &TdfValue) {
        match value {
            TdfValue::VarInt(v) => encode_varint(&mut self.buf, *v),
            TdfValue::String(s) => self.write_str_bytes(s),
            TdfValue::Blob(b) => {
                let len = i64::try_from(b.len()).unwrap_or(0);
                encode_varint(&mut self.buf, len);
                self.buf.extend_from_slice(b);
            }
            TdfValue::Group(fields) => {
                for (tag, val) in fields {
                    self.write_tagged(*tag, val);
                }
                self.buf.push(0x00);
            }
            TdfValue::List { elem_type, items } => {
                self.buf.push(*elem_type as u8);
                encode_varint(&mut self.buf, i64::try_from(items.len()).unwrap_or(0));
                for item in items {
                    self.write_value(item);
                }
            }
            TdfValue::Map {
                key_type,
                val_type,
                entries,
            } => {
                self.buf.push(*key_type as u8);
                self.buf.push(*val_type as u8);
                encode_varint(&mut self.buf, i64::try_from(entries.len()).unwrap_or(0));
                for (k, v) in entries {
                    self.write_value(k);
                    self.write_value(v);
                }
            }
            TdfValue::Union(u) => {
                self.buf.push(u.active_member);
                if u.active_member != 0x7F
                    && let Some((tag, val)) = &u.value
                {
                    self.write_tagged(*tag, val);
                }
            }
            TdfValue::VarIntList(items) => {
                encode_varint(&mut self.buf, i64::try_from(items.len()).unwrap_or(0));
                for &v in items {
                    encode_varint(&mut self.buf, v);
                }
            }
            TdfValue::ObjectType(ot) => {
                encode_varint(&mut self.buf, i64::from(ot.component));
                encode_varint(&mut self.buf, i64::from(ot.entity_type));
            }
            TdfValue::ObjectId(oid) => {
                encode_varint(&mut self.buf, i64::from(oid.component));
                encode_varint(&mut self.buf, i64::from(oid.entity_type));
                encode_varint(&mut self.buf, oid.entity_id);
            }
            TdfValue::Float(f) => {
                self.buf.extend_from_slice(&f.to_bits().to_be_bytes());
            }
            TdfValue::Generic { tdf_id, value } => {
                if let Some((tag, val)) = value {
                    self.buf.push(1);
                    encode_varint(&mut self.buf, *tdf_id);
                    self.write_tagged(*tag, val);
                    self.buf.push(0x00);
                } else {
                    self.buf.push(0);
                }
            }
        }
    }
}

/// Decodes a top-level Blaze TDF payload into a list of `(TdfTag, TdfValue)` fields.
pub fn decode_fields(buf: &[u8]) -> Option<Vec<(TdfTag, TdfValue)>> {
    let mut pos = 0usize;
    let mut fields = Vec::new();
    while pos < buf.len() {
        if fields.len() >= MAX_ITEMS {
            return None;
        }
        let (tag, val) = decode_tagged(buf, &mut pos, 0)?;
        fields.push((tag, val));
    }
    Some(fields)
}

fn decode_tagged(buf: &[u8], pos: &mut usize, depth: usize) -> Option<(TdfTag, TdfValue)> {
    if depth >= MAX_DEPTH {
        return None;
    }
    let b0 = *buf.get(*pos)?;
    let b1 = *buf.get(*pos + 1)?;
    let b2 = *buf.get(*pos + 2)?;
    let ty_byte = *buf.get(*pos + 3)?;
    *pos += 4;
    let tag = TdfTag::decode([b0, b1, b2]);
    let ty = TdfType::from_u8(ty_byte)?;
    let val = decode_value(buf, pos, ty, depth + 1)?;
    Some((tag, val))
}

fn decode_value(buf: &[u8], pos: &mut usize, ty: TdfType, depth: usize) -> Option<TdfValue> {
    if depth >= MAX_DEPTH {
        return None;
    }
    match ty {
        TdfType::VarInt => decode_varint(buf, pos).map(TdfValue::VarInt),
        TdfType::String => {
            let len = usize::try_from(decode_varint(buf, pos)?).ok()?;
            if len > MAX_BLOB {
                return None;
            }
            let end = pos.checked_add(len)?;
            let slice = buf.get(*pos..end)?;
            *pos = end;
            let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
            Some(TdfValue::String(
                String::from_utf8_lossy(trimmed).into_owned(),
            ))
        }
        TdfType::Blob => {
            let len = usize::try_from(decode_varint(buf, pos)?).ok()?;
            if len > MAX_BLOB {
                return None;
            }
            let end = pos.checked_add(len)?;
            let slice = buf.get(*pos..end)?;
            *pos = end;
            Some(TdfValue::Blob(slice.to_vec()))
        }
        TdfType::Group => {
            // Heat2 groups may begin with an optional 0x02 sub-struct marker.
            if buf.get(*pos) == Some(&0x02) {
                *pos += 1;
            }
            let mut fields = Vec::new();
            loop {
                let next = *buf.get(*pos)?;
                if next == 0x00 {
                    *pos += 1;
                    break;
                }
                if fields.len() >= MAX_ITEMS {
                    return None;
                }
                let field = decode_tagged(buf, pos, depth + 1)?;
                fields.push(field);
            }
            Some(TdfValue::Group(fields))
        }
        TdfType::List => {
            let elem_type = TdfType::from_u8(*buf.get(*pos)?)?;
            *pos += 1;
            let count = usize::try_from(decode_varint(buf, pos)?).ok()?;
            if count > MAX_ITEMS {
                return None;
            }
            let mut items = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                items.push(decode_value(buf, pos, elem_type, depth + 1)?);
            }
            Some(TdfValue::List { elem_type, items })
        }
        TdfType::Map => {
            let key_type = TdfType::from_u8(*buf.get(*pos)?)?;
            let val_type = TdfType::from_u8(*buf.get(*pos + 1)?)?;
            *pos += 2;
            let count = usize::try_from(decode_varint(buf, pos)?).ok()?;
            if count > MAX_ITEMS {
                return None;
            }
            let mut entries = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                let k = decode_value(buf, pos, key_type, depth + 1)?;
                let v = decode_value(buf, pos, val_type, depth + 1)?;
                entries.push((k, v));
            }
            Some(TdfValue::Map {
                key_type,
                val_type,
                entries,
            })
        }
        TdfType::Union => {
            let active_member = *buf.get(*pos)?;
            *pos += 1;
            if active_member == 0x7F {
                Some(TdfValue::Union(TdfUnion {
                    active_member,
                    value: None,
                }))
            } else {
                let (tag, val) = decode_tagged(buf, pos, depth + 1)?;
                Some(TdfValue::Union(TdfUnion {
                    active_member,
                    value: Some((tag, Box::new(val))),
                }))
            }
        }
        TdfType::VarIntList => {
            let count = usize::try_from(decode_varint(buf, pos)?).ok()?;
            if count > MAX_ITEMS {
                return None;
            }
            let mut items = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                items.push(decode_varint(buf, pos)?);
            }
            Some(TdfValue::VarIntList(items))
        }
        TdfType::ObjectType => {
            let component = u16::try_from(decode_varint(buf, pos)?).ok()?;
            let entity_type = u16::try_from(decode_varint(buf, pos)?).ok()?;
            Some(TdfValue::ObjectType(TdfObjectType {
                component,
                entity_type,
            }))
        }
        TdfType::ObjectId => {
            let component = u16::try_from(decode_varint(buf, pos)?).ok()?;
            let entity_type = u16::try_from(decode_varint(buf, pos)?).ok()?;
            let entity_id = decode_varint(buf, pos)?;
            Some(TdfValue::ObjectId(TdfObjectId {
                component,
                entity_type,
                entity_id,
            }))
        }
        TdfType::Float => {
            let end = pos.checked_add(4)?;
            let raw = buf.get(*pos..end)?;
            *pos = end;
            let bits = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
            Some(TdfValue::Float(f32::from_bits(bits)))
        }
        TdfType::Generic => {
            let present = *buf.get(*pos)?;
            *pos += 1;
            if present == 0 {
                return Some(TdfValue::Generic {
                    tdf_id: 0,
                    value: None,
                });
            }
            let tdf_id = decode_varint(buf, pos)?;
            let (tag, val) = decode_tagged(buf, pos, depth + 1)?;
            // Optional trailing 0x00 terminator on generic wrapper.
            if buf.get(*pos) == Some(&0x00) {
                *pos += 1;
            }
            Some(TdfValue::Generic {
                tdf_id,
                value: Some((tag, Box::new(val))),
            })
        }
    }
}
