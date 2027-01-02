//! Wire encoder (`W`), bounded decoder (`R`), and `WireField` implementations.

use crate::id::PeerId;
use crate::lobby::{Attr, Claim, Filter, Lobby, Member, Op, Permission, Query, Value};

/// Outcome of a lobby join request returned by the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinResult {
    /// The join succeeded.
    Ok,
    /// The lobby has no open member slots.
    Full,
    /// No lobby with the requested ID was found.
    NotFound,
    /// The lobby's permission or rules rejected the join.
    NotAllowed,
    /// The owner did not answer in time.
    TimedOut,
    /// The owner's front end refused the secret the join came with (a lobby's password).
    WrongSecret,
}

/// Room set aside for a list before its elements are read, at most. A count only has to
/// be no more than the bytes left in the frame (`R::count`), and an element in memory is
/// many times its smallest form on the wire: a frame that only claims millions of
/// lobbies must not get gigabytes set aside for them (a 32-bit game has no such room,
/// and running out ends the process). The list still grows as far as real elements come.
pub(super) const PREALLOC: usize = 256;
/// What a decoded message may take in memory, at most: this many times its frame (plus
/// a little). Each list element is charged ELEMENT_COST on top of its bytes: a frame of
/// tiny attributes or members costs many times its size once decoded, and a peer's
/// frame mustn't become a hundred megabytes of lobbies.
const DECODE_FACTOR: usize = 8;
const ELEMENT_COST: usize = 64;

#[derive(Default)]
pub struct W(pub Vec<u8>);

impl W {
    pub(super) fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    pub(super) fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(super) fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(super) fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub(super) fn count(&mut self, len: usize) {
        self.u32(u32::try_from(len).unwrap_or(u32::MAX));
    }
    pub(super) fn bytes(&mut self, b: &[u8]) {
        if let Ok(len) = u32::try_from(b.len()) {
            self.u32(len);
            self.0.extend_from_slice(b);
        } else {
            self.u32(u32::MAX);
            self.0
                .extend_from_slice(b.get(..u32::MAX as usize).unwrap_or_default());
        }
    }
    pub(super) fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    pub(super) fn id(&mut self, id: &PeerId) {
        self.0.extend_from_slice(&id.0);
    }
    fn value(&mut self, v: &Value) {
        match v {
            Value::Bool(b) => {
                self.u8(0);
                self.u8(*b as u8);
            }
            Value::Int(i) => {
                self.u8(1);
                self.u64(*i as u64);
            }
            Value::Double(d) => {
                self.u8(2);
                self.u64(d.to_bits());
            }
            Value::Str(s) => {
                self.u8(3);
                self.str(s);
            }
        }
    }
    fn attrs(&mut self, attrs: &[Attr]) {
        self.count(attrs.len());
        for a in attrs {
            self.str(&a.key);
            self.value(&a.value);
            self.u8(a.public as u8);
        }
    }
    pub(super) fn lobby(&mut self, l: &Lobby) {
        self.str(&l.id);
        self.str(&l.namespace);
        self.id(&l.owner);
        self.str(&l.bucket);
        self.u32(l.max_members);
        self.u8(l.permission as u8);
        self.u8(l.allow_invites as u8 | (l.host_migration as u8) << 1 | (l.join_by_id as u8) << 2);
        self.attrs(&l.attrs);
        self.count(l.members.len());
        for m in &l.members {
            self.id(&m.id);
            self.attrs(&m.attrs);
        }
        self.claim(&l.claim);
    }
    fn claim(&mut self, c: &Claim) {
        self.0.extend_from_slice(&c.key);
        self.u64(c.term);
        self.0.extend_from_slice(&c.sig);
    }
    fn query(&mut self, q: &Query) {
        self.str(&q.namespace);
        self.str(q.lobby_id.as_deref().unwrap_or(""));
        self.u8(q.member.is_some() as u8);
        self.id(&q.member.unwrap_or_default());
        self.u32(q.max_results);
        self.count(q.filters.len());
        for f in &q.filters {
            match f {
                Filter::Attr { key, op, value } => {
                    self.u8(0);
                    self.str(key);
                    self.u8(*op as u8);
                    self.value(value);
                }
                Filter::Bucket { op, value } => {
                    self.u8(1);
                    self.u8(*op as u8);
                    self.str(value);
                }
                Filter::MinMembers(n) => {
                    self.u8(2);
                    self.u64(*n as u64);
                }
                Filter::MinSlots(n) => {
                    self.u8(3);
                    self.u64(*n as u64);
                }
            }
        }
    }
}

pub struct R<'a> {
    b: &'a [u8],
    pub(super) p: usize,
    /// What list elements may still cost (DECODE_FACTOR).
    budget: usize,
}

impl<'a> R<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        R {
            b,
            p: 0,
            budget: b.len().saturating_mul(DECODE_FACTOR).saturating_add(4096),
        }
    }
    pub(super) fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.p.checked_add(n)?;
        let s = self.b.get(self.p..end)?;
        self.p = end;
        Some(s)
    }
    pub(super) fn u8(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }
    pub(super) fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    pub(super) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    pub(super) fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    pub(super) fn bytes(&mut self) -> Option<Vec<u8>> {
        let n = self.u32()? as usize;
        Some(self.take(n)?.to_vec())
    }
    pub(super) fn str(&mut self) -> Option<String> {
        let n = self.u32()? as usize;
        std::str::from_utf8(self.take(n)?).ok().map(str::to_owned)
    }
    pub(super) fn id(&mut self) -> Option<PeerId> {
        Some(PeerId(self.take(16)?.try_into().ok()?))
    }
    fn count(&mut self) -> Option<usize> {
        let n = self.u32()? as usize;
        // Every element is at least a byte; a count beyond what's left is a lie.
        if n > self.b.len() - self.p {
            return None;
        }
        // And every element costs something in memory, over the decode's budget.
        self.budget = self.budget.checked_sub(n.saturating_mul(ELEMENT_COST))?;
        Some(n)
    }
    fn value(&mut self) -> Option<Value> {
        Some(match self.u8()? {
            0 => Value::Bool(self.u8()? != 0),
            1 => Value::Int(self.u64()? as i64),
            2 => Value::Double(f64::from_bits(self.u64()?)),
            3 => Value::Str(self.str()?),
            _ => return None,
        })
    }
    fn attrs(&mut self) -> Option<Vec<Attr>> {
        let n = self.count()?;
        let mut out = Vec::with_capacity(n.min(PREALLOC));
        for _ in 0..n {
            out.push(Attr {
                key: self.str()?,
                value: self.value()?,
                public: self.u8()? != 0,
            });
        }
        Some(out)
    }
    fn lobby(&mut self) -> Option<Lobby> {
        let id = self.str()?;
        let namespace = self.str()?;
        let owner = self.id()?;
        let bucket = self.str()?;
        let max_members = self.u32()?;
        let permission = Permission::from_u8(self.u8()?)?;
        let flags = self.u8()?;
        let attrs = self.attrs()?;
        let n = self.count()?;
        let mut members = Vec::with_capacity(n.min(PREALLOC));
        for _ in 0..n {
            members.push(Member {
                id: self.id()?,
                attrs: self.attrs()?,
            });
        }
        let claim = self.claim()?;
        Some(Lobby {
            id,
            namespace,
            owner,
            bucket,
            max_members,
            permission,
            allow_invites: flags & 1 != 0,
            host_migration: flags & 2 != 0,
            join_by_id: flags & 4 != 0,
            attrs,
            members,
            claim,
        })
    }
    fn claim(&mut self) -> Option<Claim> {
        Some(Claim {
            key: self.take(32)?.try_into().ok()?,
            term: self.u64()?,
            sig: self.take(64)?.try_into().ok()?,
        })
    }
    fn op(&mut self) -> Option<Op> {
        Some(match self.u8()? {
            0 => Op::Eq,
            1 => Op::Ne,
            2 => Op::Gt,
            3 => Op::Ge,
            4 => Op::Lt,
            5 => Op::Le,
            6 => Op::Distance,
            7 => Op::AnyOf,
            8 => Op::NotAnyOf,
            9 => Op::Contains,
            _ => return None,
        })
    }
    fn query(&mut self) -> Option<Query> {
        let namespace = self.str()?;
        let lobby_id = Some(self.str()?).filter(|s| !s.is_empty());
        let has_member = self.u8()? != 0;
        let member = self.id()?;
        let max_results = self.u32()?;
        let n = self.count()?;
        let mut filters = Vec::with_capacity(n.min(PREALLOC));
        for _ in 0..n {
            filters.push(match self.u8()? {
                0 => Filter::Attr {
                    key: self.str()?,
                    op: self.op()?,
                    value: self.value()?,
                },
                1 => Filter::Bucket {
                    op: self.op()?,
                    value: self.str()?,
                },
                2 => Filter::MinMembers(self.u64()? as i64),
                3 => Filter::MinSlots(self.u64()? as i64),
                _ => return None,
            });
        }
        Some(Query {
            namespace,
            lobby_id,
            member: has_member.then_some(member),
            filters,
            max_results,
        })
    }
}

fn join_result(v: u8) -> Option<JoinResult> {
    Some(match v {
        0 => JoinResult::Ok,
        1 => JoinResult::Full,
        2 => JoinResult::NotFound,
        3 => JoinResult::NotAllowed,
        4 => JoinResult::TimedOut,
        5 => JoinResult::WrongSecret,
        _ => return None,
    })
}

pub(super) trait WireField: Sized {
    fn enc(&self, w: &mut W);
    fn dec(r: &mut R<'_>) -> Option<Self>;
}

impl WireField for u8 {
    fn enc(&self, w: &mut W) {
        w.u8(*self);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        r.u8()
    }
}
impl WireField for u16 {
    fn enc(&self, w: &mut W) {
        w.u16(*self);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        r.u16()
    }
}
impl WireField for u64 {
    fn enc(&self, w: &mut W) {
        w.u64(*self);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        r.u64()
    }
}
impl WireField for bool {
    fn enc(&self, w: &mut W) {
        w.u8(*self as u8);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        Some(r.u8()? != 0)
    }
}
impl WireField for String {
    fn enc(&self, w: &mut W) {
        w.str(self);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        r.str()
    }
}
impl WireField for PeerId {
    fn enc(&self, w: &mut W) {
        w.id(self);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        r.id()
    }
}
impl WireField for Query {
    fn enc(&self, w: &mut W) {
        w.query(self);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        r.query()
    }
}
impl WireField for Lobby {
    fn enc(&self, w: &mut W) {
        w.lobby(self);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        r.lobby()
    }
}
impl WireField for Claim {
    fn enc(&self, w: &mut W) {
        w.claim(self);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        r.claim()
    }
}
impl WireField for JoinResult {
    fn enc(&self, w: &mut W) {
        w.u8(*self as u8);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        join_result(r.u8()?)
    }
}
impl<const N: usize> WireField for [u8; N] {
    fn enc(&self, w: &mut W) {
        w.0.extend_from_slice(self);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        r.take(N)?.try_into().ok()
    }
}
impl WireField for Vec<u8> {
    fn enc(&self, w: &mut W) {
        w.bytes(self);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        r.bytes()
    }
}
impl WireField for Vec<Lobby> {
    fn enc(&self, w: &mut W) {
        w.count(self.len());
        for l in self {
            w.lobby(l);
        }
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        let n = r.count()?;
        let mut out = Vec::with_capacity(n.min(PREALLOC));
        for _ in 0..n {
            out.push(r.lobby()?);
        }
        Some(out)
    }
}
impl WireField for Vec<Attr> {
    fn enc(&self, w: &mut W) {
        w.attrs(self);
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        r.attrs()
    }
}
impl WireField for Vec<(String, String)> {
    fn enc(&self, w: &mut W) {
        w.count(self.len());
        for (k, v) in self {
            w.str(k);
            w.str(v);
        }
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        let n = r.count()?;
        let mut out = Vec::with_capacity(n.min(PREALLOC));
        for _ in 0..n {
            out.push((r.str()?, r.str()?));
        }
        Some(out)
    }
}
impl WireField for Option<Lobby> {
    fn enc(&self, w: &mut W) {
        w.u8(self.is_some() as u8);
        if let Some(l) = self {
            w.lobby(l);
        }
    }
    fn dec(r: &mut R<'_>) -> Option<Self> {
        if r.u8()? != 0 {
            Some(Some(r.lobby()?))
        } else {
            Some(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_count_encodes_le_u32_and_clamps_overflow() {
        let mut w = W::default();
        w.count(0);
        w.count(42);
        w.count(u32::MAX as usize);
        let mut r = R::new(&w.0);
        assert_eq!(r.u32(), Some(0));
        assert_eq!(r.u32(), Some(42));
        assert_eq!(r.u32(), Some(u32::MAX));
        assert_eq!(r.p, w.0.len());

        #[cfg(target_pointer_width = "64")]
        {
            let mut w_over = W::default();
            w_over.count(u32::MAX as usize + 1);
            let mut r_over = R::new(&w_over.0);
            assert_eq!(r_over.u32(), Some(u32::MAX));
        }
    }
}
