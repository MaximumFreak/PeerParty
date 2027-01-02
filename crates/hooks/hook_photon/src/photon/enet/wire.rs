use crate::util::crypto::Aes;

use super::ct;

pub(super) const FLAG_RELIABLE: u8 = 1;
pub(super) const FLAG_UNSEQUENCED: u8 = 2;
pub const CONTROL: u8 = 0xFF;
pub(super) const HEADER: usize = 12;
pub(super) const ENCRYPTED_HEADER: usize = 7;
pub(super) const IV_LEN: usize = 16;
pub(super) const HMAC_LEN: usize = 32;
pub(super) const ENCRYPTED_TYPE: u8 = 1;
const CMD_HEADER: usize = 12;
pub(super) const MAX_CMDS: usize = 99;
const CRC_TYPE: u8 = 204;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cmd {
    pub ty: u8,
    pub ch: u8,
    pub flags: u8,
    pub reserved: u8,
    pub seq: u32,
    pub ack_seq: u32,
    pub ack_time: u32,
    pub unrel_seq: u32,
    pub group: u32,
    pub frag_start: u32,
    pub frag_count: u32,
    pub frag_no: u32,
    pub frag_total: u32,
    pub frag_off: u32,
    pub payload: Vec<u8>,
}

impl Cmd {
    pub(super) fn new(ty: u8, ch: u8, flags: u8) -> Cmd {
        Cmd {
            ty,
            ch,
            flags,
            reserved: 4,
            ..Cmd::default()
        }
    }

    fn extra(&self) -> usize {
        match self.ty {
            ct::ACK | ct::ACK_UNSEQUENCED => 8,
            ct::UNRELIABLE | ct::UNSEQUENCED => 4,
            ct::FRAGMENT | ct::FRAGMENT_UNSEQUENCED => 20,
            _ => 0,
        }
    }

    pub fn wire_len(&self) -> usize {
        CMD_HEADER + self.extra() + self.payload.len()
    }

    pub(super) fn reliable(&self) -> bool {
        self.flags & FLAG_RELIABLE != 0
    }

    /// Reliable-unsequenced commands have their own sequence space.
    pub(super) fn unsequenced(&self) -> bool {
        self.flags & FLAG_UNSEQUENCED != 0
    }

    pub(super) fn flags_match_type(&self) -> bool {
        match self.ty {
            ct::RELIABLE | ct::FRAGMENT => self.reliable() && !self.unsequenced(),
            ct::RELIABLE_UNSEQUENCED | ct::FRAGMENT_UNSEQUENCED => {
                self.reliable() && self.unsequenced()
            }
            ct::UNRELIABLE => !self.reliable() && !self.unsequenced(),
            ct::UNSEQUENCED => !self.reliable() && self.unsequenced(),
            _ => true,
        }
    }

    fn write(&self, w: &mut Vec<u8>) {
        w.extend_from_slice(&[self.ty, self.ch, self.flags, self.reserved]);
        w.extend_from_slice(&(self.wire_len() as u32).to_be_bytes());
        w.extend_from_slice(&self.seq.to_be_bytes());
        let fields: &[u32] = match self.ty {
            ct::ACK | ct::ACK_UNSEQUENCED => &[self.ack_seq, self.ack_time],
            ct::UNRELIABLE => &[self.unrel_seq],
            ct::UNSEQUENCED => &[self.group],
            ct::FRAGMENT | ct::FRAGMENT_UNSEQUENCED => &[
                self.frag_start,
                self.frag_count,
                self.frag_no,
                self.frag_total,
                self.frag_off,
            ],
            _ => &[],
        };
        for f in fields {
            w.extend_from_slice(&f.to_be_bytes());
        }
        w.extend_from_slice(&self.payload);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Header {
    pub peer_id: i16,
    pub crc: bool,
    pub sent_time: u32,
    pub challenge: u32,
}

fn be32(b: &[u8], at: usize) -> Result<u32, &'static str> {
    let end = at.checked_add(4).ok_or("truncated")?;
    let bytes: [u8; 4] = b
        .get(at..end)
        .and_then(|s| s.try_into().ok())
        .ok_or("truncated")?;
    Ok(u32::from_be_bytes(bytes))
}

fn crc_table() -> &'static [u32; 256] {
    use std::sync::OnceLock;
    static T: OnceLock<[u32; 256]> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, v) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    (c >> 1) ^ 0xEDB8_8320
                } else {
                    c >> 1
                };
            }
            *v = c;
        }
        t
    })
}

fn crc_update(crc: u32, data: &[u8]) -> u32 {
    let t = crc_table();
    data.iter().fold(crc, |c, b| {
        let idx = ((c as u8) ^ b) as usize;
        (c >> 8) ^ t.get(idx).copied().unwrap_or(0)
    })
}

/// Photon's CRC: CRC-32 table, start 0xFFFFFFFF, no final xor, CRC field zeroed.
pub fn crc(data: &[u8]) -> u32 {
    crc_update(0xFFFF_FFFFu32, data)
}

fn parse_cmds(data: &[u8], count: usize) -> Result<Vec<Cmd>, &'static str> {
    if count > MAX_CMDS {
        return Err("too many commands");
    }
    let mut off = 0;
    let mut cmds = Vec::with_capacity(count);
    for _ in 0..count {
        if off + CMD_HEADER > data.len() {
            return Err("truncated command header");
        }
        let len = be32(data, off + 4)? as usize;
        // Not `off + len`: on 32-bit a length near 4 GiB would wrap past the check.
        if len < CMD_HEADER || len > data.len() - off {
            return Err("bad command length");
        }
        let mut c = Cmd {
            ty: *data.get(off).ok_or("truncated command header")?,
            ch: *data.get(off + 1).ok_or("truncated command header")?,
            flags: *data.get(off + 2).ok_or("truncated command header")?,
            reserved: *data.get(off + 3).ok_or("truncated command header")?,
            seq: be32(data, off + 8)?,
            ..Cmd::default()
        };
        let extra = c.extra();
        if len < CMD_HEADER + extra {
            return Err("command missing fields");
        }
        let f = off + CMD_HEADER;
        match c.ty {
            ct::ACK | ct::ACK_UNSEQUENCED => {
                c.ack_seq = be32(data, f)?;
                c.ack_time = be32(data, f + 4)?;
            }
            ct::UNRELIABLE => c.unrel_seq = be32(data, f)?,
            ct::UNSEQUENCED => c.group = be32(data, f)?,
            ct::FRAGMENT | ct::FRAGMENT_UNSEQUENCED => {
                c.frag_start = be32(data, f)?;
                c.frag_count = be32(data, f + 4)?;
                c.frag_no = be32(data, f + 8)?;
                c.frag_total = be32(data, f + 12)?;
                c.frag_off = be32(data, f + 16)?;
            }
            _ => {}
        }
        c.payload = data
            .get(f + extra..off + len)
            .ok_or("bad command length")?
            .to_vec();
        cmds.push(c);
        off += len;
    }
    Ok(cmds)
}

pub fn parse(data: &[u8]) -> Result<(Header, Vec<Cmd>), &'static str> {
    if data.len() < HEADER {
        return Err("datagram too short");
    }
    let (&b0, &b1, &ty, &count_b) = (
        data.first().ok_or("datagram too short")?,
        data.get(1).ok_or("datagram too short")?,
        data.get(2).ok_or("datagram too short")?,
        data.get(3).ok_or("datagram too short")?,
    );
    if ty != 0 && ty != CRC_TYPE {
        return Err("unsupported datagram type");
    }
    let hdr = Header {
        peer_id: i16::from_be_bytes([b0, b1]),
        crc: ty == CRC_TYPE,
        sent_time: be32(data, 4)?,
        challenge: be32(data, 8)?,
    };
    let count = count_b as usize;
    let mut off = HEADER;
    if hdr.crc {
        if data.len() < HEADER + 4 {
            return Err("CRC flag without a CRC");
        }
        let got = be32(data, HEADER)?;
        let head = data.get(..HEADER).ok_or("CRC flag without a CRC")?;
        let tail = data.get(HEADER + 4..).ok_or("CRC flag without a CRC")?;
        let mut c = crc_update(0xFFFF_FFFFu32, head);
        c = crc_update(c, &[0u8; 4]);
        c = crc_update(c, tail);
        if c != got {
            return Err("CRC mismatch");
        }
        off += 4;
    }
    let cmds = parse_cmds(data.get(off..).ok_or("datagram too short")?, count)?;
    Ok((hdr, cmds))
}

/// Parses an encrypted Photon ENet datagram (`ty == 1`):
/// `[peer_id: i16 BE][0x01][challenge: u32 BE][iv: 16][AES-256-CBC ciphertext][HMAC-SHA256: 32]`.
pub fn parse_encrypted(
    data: &[u8],
    aes: &Aes,
    hmac_key: &[u8; 32],
) -> Result<(Header, Vec<Cmd>), &'static str> {
    if data.len() < ENCRYPTED_HEADER + IV_LEN + 16 + HMAC_LEN {
        return Err("encrypted datagram too short");
    }
    if data.get(2) != Some(&ENCRYPTED_TYPE) {
        return Err("not an encrypted datagram");
    }
    let (body, mac) = data.split_at(data.len() - HMAC_LEN);
    let want = crate::util::crypto::hmac_sha256(hmac_key, body);
    if want.iter().zip(mac).fold(0u8, |a, (x, y)| a | (x ^ y)) != 0 {
        return Err("HMAC mismatch");
    }
    let (Some(&b0), Some(&b1)) = (body.first(), body.get(1)) else {
        return Err("encrypted datagram too short");
    };
    let peer_id = i16::from_be_bytes([b0, b1]);
    let challenge = be32(body, 3)?;
    let iv: [u8; IV_LEN] = body
        .get(ENCRYPTED_HEADER..ENCRYPTED_HEADER + IV_LEN)
        .and_then(|s| s.try_into().ok())
        .ok_or("encrypted datagram too short")?;
    let ct = body
        .get(ENCRYPTED_HEADER + IV_LEN..)
        .ok_or("encrypted datagram too short")?;
    let pt = aes
        .decrypt_cbc_iv(&iv, ct)
        .ok_or("encrypted datagram decrypt failed")?;
    if pt.len() < 5 {
        return Err("encrypted datagram plaintext too short");
    }
    let count = *pt.first().ok_or("encrypted datagram plaintext too short")? as usize;
    let sent_time = be32(&pt, 1)?;
    let cmds = parse_cmds(
        pt.get(5..)
            .ok_or("encrypted datagram plaintext too short")?,
        count,
    )?;
    Ok((
        Header {
            peer_id,
            crc: false,
            sent_time,
            challenge,
        },
        cmds,
    ))
}

/// Builds an encrypted Photon ENet datagram (`ty == 1`).
pub fn build_encrypted(
    hdr: &Header,
    cmds: &[Cmd],
    aes: &Aes,
    hmac_key: &[u8; 32],
    iv: &[u8; IV_LEN],
) -> Vec<u8> {
    let cmds = cmds.get(..cmds.len().min(u8::MAX as usize)).unwrap_or(cmds);
    let count = u8::try_from(cmds.len()).unwrap_or(u8::MAX);
    let mut pt = Vec::with_capacity(5 + cmds.iter().map(Cmd::wire_len).sum::<usize>());
    pt.push(count);
    pt.extend_from_slice(&hdr.sent_time.to_be_bytes());
    for c in cmds {
        c.write(&mut pt);
    }
    let ct = aes.encrypt_cbc_iv(iv, &pt);
    let mut out = Vec::with_capacity(ENCRYPTED_HEADER + IV_LEN + ct.len() + HMAC_LEN);
    out.extend_from_slice(&hdr.peer_id.to_be_bytes());
    out.push(ENCRYPTED_TYPE);
    out.extend_from_slice(&hdr.challenge.to_be_bytes());
    out.extend_from_slice(iv);
    out.extend_from_slice(&ct);
    let tag = crate::util::crypto::hmac_sha256(hmac_key, &out);
    out.extend_from_slice(&tag);
    out
}

pub fn build(hdr: &Header, cmds: &[Cmd]) -> Vec<u8> {
    let cmds = cmds.get(..cmds.len().min(u8::MAX as usize)).unwrap_or(cmds);
    let count = u8::try_from(cmds.len()).unwrap_or(u8::MAX);
    let mut w = Vec::with_capacity(HEADER + 4 + cmds.iter().map(Cmd::wire_len).sum::<usize>());
    w.extend_from_slice(&hdr.peer_id.to_be_bytes());
    w.push(if hdr.crc { CRC_TYPE } else { 0 });
    w.push(count);
    w.extend_from_slice(&hdr.sent_time.to_be_bytes());
    w.extend_from_slice(&hdr.challenge.to_be_bytes());
    if hdr.crc {
        w.extend_from_slice(&[0; 4]);
    }
    for c in cmds {
        c.write(&mut w);
    }
    if hdr.crc {
        let v = crc(&w);
        if let Some(slot) = w.get_mut(HEADER..HEADER + 4) {
            slot.copy_from_slice(&v.to_be_bytes());
        }
    }
    w
}
