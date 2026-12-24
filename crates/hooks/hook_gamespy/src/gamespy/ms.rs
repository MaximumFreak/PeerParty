//! GameSpy Master Server Browser (`ms` / `enctypex` TCP 28910 and legacy V1 TCP 28900).
//!
//! Serves local and PeerParty-LAN-discovered game servers registered via QR2 / QR1
//! (`qr::ServerRegistry`) to in-game server browsers.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use super::crypto::{self, EnctypeX, KvBuilder};
use super::qr::{self, GameServer};

/// Standard GameSpy Server Browsing V2 (`enctypex`) TCP port.
pub(crate) const MS_V2_PORT_DEFAULT: u16 = 28910;
/// Standard GameSpy Server Browsing V1 (`enctype 0`/`2`) TCP port.
pub(crate) const MS_V1_PORT_DEFAULT: u16 = 28900;

const MAX_V2_REQ_LEN: usize = 8192;
const MAX_V1_REQ_LEN: usize = 4096;

/// V2 server entry flags.
const FLAG_PRIVATE_IP: u8 = 0x02;
const FLAG_NONSTANDARD_PORT: u8 = 0x10;
const FLAG_NONSTANDARD_PRIVATE_PORT: u8 = 0x20;
const FLAG_HAS_KEYS: u8 = 0x40;

static MS_V2_PORT: AtomicU16 = AtomicU16::new(MS_V2_PORT_DEFAULT);
static MS_V1_PORT: AtomicU16 = AtomicU16::new(MS_V1_PORT_DEFAULT);

/// Parsed Server Browsing V2 (`enctypex`) client list request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MsV2Request {
    /// Protocol list format version requested by the client.
    pub list_version: u8,
    /// `enctypex` encoding version (`0` for plaintext).
    pub encoding_version: u8,
    /// Client-reported game build version.
    pub game_version: u32,
    /// Target GameSpy game name identifier.
    pub gamename: String,
    /// Game name used for authentication/encryption lookup.
    pub gamename_for: String,
    /// 8-byte client challenge token used to seed `enctypex`.
    pub validate: [u8; 8],
    /// Server browser filter expression.
    pub filter: String,
    /// Requested server info field names.
    pub fields: Vec<String>,
    /// Bitmask of server list request options.
    pub options: u32,
}

fn read_cstr(data: &[u8], pos: &mut usize) -> Option<String> {
    if *pos >= data.len() {
        return None;
    }
    let rel = data[*pos..].iter().position(|&b| b == 0)?;
    let s = String::from_utf8_lossy(&data[*pos..*pos + rel]).into_owned();
    *pos += rel + 1;
    Some(s)
}

/// Parses a Server Browsing V2 request body (after the 2-byte big-endian length prefix).
pub fn parse_v2_request(body: &[u8]) -> Option<MsV2Request> {
    if body.len() < 18 || body.len() > MAX_V2_REQ_LEN {
        return None;
    }
    let list_version = body[0];
    let encoding_version = body[1];
    let game_version = u32::from_be_bytes([body[2], body[3], body[4], body[5]]);
    let mut pos = 6usize;
    let gamename = read_cstr(body, &mut pos)?;
    let gamename_for = read_cstr(body, &mut pos)?;
    if pos + 8 > body.len() {
        return None;
    }
    let mut validate = [0u8; 8];
    validate.copy_from_slice(&body[pos..pos + 8]);
    pos += 8;
    let filter = read_cstr(body, &mut pos)?;
    let field_raw = read_cstr(body, &mut pos)?;
    let options = if pos + 4 <= body.len() {
        u32::from_be_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]])
    } else {
        0
    };
    let fields: Vec<String> = field_raw
        .split('\\')
        .filter(|s| !s.is_empty())
        .take(64)
        .map(String::from)
        .collect();
    Some(MsV2Request {
        list_version,
        encoding_version,
        game_version,
        gamename,
        gamename_for,
        validate,
        filter,
        fields,
        options,
    })
}

/// Encodes a Server Browsing V2 server-list payload (plaintext before optional `enctypex`).
pub(crate) fn encode_v2_server_list(
    client_ip: Ipv4Addr,
    fields: &[String],
    servers: &[GameServer],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + servers.len() * 64);
    out.extend_from_slice(&client_ip.octets());
    // Default query port (0 means every entry carries its explicit port).
    out.extend_from_slice(&0u16.to_be_bytes());
    let field_count = fields.len().min(64) as u8;
    out.push(field_count);
    for f in fields.iter().take(usize::from(field_count)) {
        out.push(0x00); // string field
        out.extend_from_slice(f.as_bytes());
        out.push(0);
    }
    // Popular values table count = 0.
    out.push(0);

    for s in servers {
        let mut flags = FLAG_NONSTANDARD_PORT;
        if field_count > 0 {
            flags |= FLAG_HAS_KEYS;
        }
        let has_priv = s.local_ip.is_some_and(|lip| lip != s.public_ip);
        if has_priv {
            flags |= FLAG_PRIVATE_IP | FLAG_NONSTANDARD_PRIVATE_PORT;
        }
        out.push(flags);
        out.extend_from_slice(&s.public_ip.octets());
        out.extend_from_slice(&s.query_port.to_be_bytes());
        if has_priv {
            let lip = s.local_ip.unwrap_or(s.public_ip);
            out.extend_from_slice(&lip.octets());
            out.extend_from_slice(&s.local_port.unwrap_or(s.query_port).to_be_bytes());
        }
        if field_count > 0 {
            for f in fields.iter().take(usize::from(field_count)) {
                out.push(0xFF); // inline string value
                if let Some(val) = s.field_value(f) {
                    out.extend_from_slice(val.as_bytes());
                }
                out.push(0);
            }
        }
    }

    // End-of-list sentinel: flags=0, ip=255.255.255.255.
    out.push(0x00);
    out.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    out
}

/// Wraps a V2 server-list payload with `enctypex` header + encryption when `encoding_version != 0`.
pub(crate) fn wrap_v2_response(req: &MsV2Request, payload: &[u8], game_key: &[u8]) -> Vec<u8> {
    if req.encoding_version == 0 {
        return payload.to_vec();
    }
    // Header: byte 0 = (pad_len ^ 0xEC), followed by pad_len bytes, then
    // (salt_len ^ 0xEA), followed by salt_len bytes. Using pad_len=0, salt_len=8.
    let salt: [u8; 8] = [0x41, 0x52, 0x63, 0x74, 0x85, 0x96, 0xA7, 0xB8];
    let mut out = Vec::with_capacity(2 + salt.len() + payload.len());
    out.push(0xEC); // pad_len = 0 (0 ^ 0xEC)
    out.push((salt.len() as u8) ^ 0xEA);
    out.extend_from_slice(&salt);
    let mut cipher_buf = payload.to_vec();
    let mut cipher = EnctypeX::init(game_key, &req.validate, &salt);
    cipher.encrypt(&mut cipher_buf);
    out.extend_from_slice(&cipher_buf);
    out
}

fn serve_v2_conn(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let client_ip = match stream.peer_addr() {
        Ok(std::net::SocketAddr::V4(a)) => *a.ip(),
        _ => Ipv4Addr::LOCALHOST,
    };

    let mut len_buf = [0u8; 2];
    if stream.read_exact(&mut len_buf).is_err() {
        return;
    }
    let total_len = usize::from(u16::from_be_bytes(len_buf));
    if !(20..=MAX_V2_REQ_LEN + 2).contains(&total_len) {
        return;
    }
    let body_len = total_len - 2;
    let mut body = vec![0u8; body_len];
    if stream.read_exact(&mut body).is_err() {
        return;
    }
    let Some(req) = parse_v2_request(&body) else {
        return;
    };

    let servers = qr::registry().list_for_game(&req.gamename);
    let payload = encode_v2_server_list(client_ip, &req.fields, &servers);
    let resp = wrap_v2_response(&req, &payload, &[]);
    let _ = stream.write_all(&resp);
    let _ = stream.flush();
}

/// Builds a legacy V1 Master Server response (`cmp` compact binary 6-byte entries or text).
pub(crate) fn encode_v1_server_list(compact: bool, servers: &[GameServer]) -> Vec<u8> {
    if compact {
        let mut out = Vec::with_capacity(servers.len() * 6 + 7);
        for s in servers {
            out.extend_from_slice(&s.public_ip.octets());
            out.extend_from_slice(&s.query_port.to_be_bytes());
        }
        out.extend_from_slice(b"\\final\\");
        out
    } else {
        let mut kv = KvBuilder::new();
        for s in servers {
            kv.pair("ip", &format!("{}:{}", s.public_ip, s.query_port));
        }
        kv.finish()
    }
}

fn serve_v1_conn(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut hello = KvBuilder::new();
    hello.flag("basic").pair("secure", "ABCDEF");
    if stream.write_all(&hello.finish()).is_err() {
        return;
    }

    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 1024];
    let mut gamename = String::new();

    for _ in 0..8 {
        match stream.read(&mut tmp) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() + n > MAX_V1_REQ_LEN {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                let (msgs, consumed) = crypto::extract_kv_messages(&buf);
                if consumed > 0 {
                    buf.drain(..consumed);
                }
                for msg in msgs {
                    if let Some(gn) = crypto::kv_get(&msg, "gamename") {
                        gamename = gn.to_string();
                    }
                    if let Some(list_mode) = crypto::kv_get(&msg, "list") {
                        let compact = list_mode.eq_ignore_ascii_case("cmp");
                        let servers = qr::registry().list_for_game(&gamename);
                        let resp = encode_v1_server_list(compact, &servers);
                        let _ = stream.write_all(&resp);
                        let _ = stream.flush();
                        return;
                    }
                }
            }
        }
    }
}

/// Returns the bound Master Server V2 TCP port.
#[cfg(test)]
#[expect(dead_code, reason = "test-only port helper")]
pub(crate) fn ms_v2_port() -> u16 {
    MS_V2_PORT.load(Ordering::Relaxed)
}

/// Returns the bound Master Server V1 TCP port.
#[cfg(test)]
#[expect(dead_code, reason = "test-only port helper")]
pub(crate) fn ms_v1_port() -> u16 {
    MS_V1_PORT.load(Ordering::Relaxed)
}

/// Starts Master Server Browser V2 (TCP 28910) and V1 (TCP 28900) on `ip`.
pub(crate) fn ensure_tcp_servers(ip: Ipv4Addr) {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        if let Ok(listener) = TcpListener::bind(SocketAddrV4::new(ip, MS_V2_PORT_DEFAULT))
            .or_else(|_| TcpListener::bind(SocketAddrV4::new(ip, 0)))
        {
            let port = listener
                .local_addr()
                .map_or(MS_V2_PORT_DEFAULT, |a| a.port());
            if crate::https::spawn_accept_loop(
                listener,
                "peerparty-gamespy-ms2-accept",
                "peerparty-gamespy-ms2-conn",
                serve_v2_conn,
            ) {
                MS_V2_PORT.store(port, Ordering::Relaxed);
                peerparty_core::own::tcp(port).forever();
                crate::log!("gamespy master v2 on {ip}:{port}");
            }
        }

        if let Ok(listener) = TcpListener::bind(SocketAddrV4::new(ip, MS_V1_PORT_DEFAULT))
            .or_else(|_| TcpListener::bind(SocketAddrV4::new(ip, 0)))
        {
            let port = listener
                .local_addr()
                .map_or(MS_V1_PORT_DEFAULT, |a| a.port());
            if crate::https::spawn_accept_loop(
                listener,
                "peerparty-gamespy-ms1-accept",
                "peerparty-gamespy-ms1-conn",
                serve_v1_conn,
            ) {
                MS_V1_PORT.store(port, Ordering::Relaxed);
                peerparty_core::own::tcp(port).forever();
                crate::log!("gamespy master v1 on {ip}:{port}");
            }
        }
    });
}
