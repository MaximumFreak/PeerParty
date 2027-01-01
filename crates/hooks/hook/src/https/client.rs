//! The client side of SChannel, for the few requests PeerParty passes on to a real
//! service (xboxlive/real.rs, steam/web.rs): `TlsStream::connect` checks the server's
//! chain and name with Windows' SSL policy, and never accepts PeerParty's own
//! certificate (a redirected lookup must not make PeerParty talk to itself). `pass_on`
//! sends a game's request on unchanged and reads the whole answer.

use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::ptr;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Security::Authentication::Identity::{
    AcquireCredentialsHandleW, DeleteSecurityContext, FreeContextBuffer, FreeCredentialsHandle,
    InitializeSecurityContextW, QueryContextAttributesW, SCHANNEL_CRED, SecPkgContext_StreamSizes,
    UNISP_NAME_W,
};
use windows_sys::Win32::Security::Credentials::SecHandle;
use windows_sys::Win32::Security::Cryptography::{
    CERT_CHAIN_PARA, CERT_CHAIN_POLICY_PARA, CERT_CHAIN_POLICY_STATUS, CERT_CONTEXT,
    CertFreeCertificateChain, CertFreeCertificateContext, CertGetCertificateChain,
    CertVerifyCertificateChainPolicy,
};

use super::server::Request;
use super::tls::{
    MAX_HANDSHAKE, SEC_E_INCOMPLETE_MESSAGE, SEC_E_OK, SEC_I_CONTINUE_NEEDED, SECBUFFER_EMPTY,
    SECBUFFER_EXTRA, SECBUFFER_TOKEN, SECPKG_ATTR_STREAM_SIZES, TlsStream, buf, desc, is_peerparty,
    os_error, read_more,
};
use crate::sys::win::wide;
use crate::util::http::Dechunk;

const SECPKG_ATTR_REMOTE_CERT_CONTEXT: u32 = 0x53;
const SECPKG_CRED_OUTBOUND: u32 = 2;
const SCH_CRED_NO_DEFAULT_CREDS: u32 = 0x10;
const SCH_USE_STRONG_CRYPTO: u32 = 0x0040_0000;
const ISC_FLAGS: u32 = 0x4 // replay detect
    | 0x8 // sequence detect
    | 0x10 // confidentiality
    | 0x100 // allocate memory
    | 0x4000 // extended error
    | 0x8000; // stream

impl TlsStream {
    /// Runs the client side of a handshake with `host` (its name goes out as SNI and is
    /// what the server's certificate must name).
    pub fn connect(mut sock: TcpStream, host: &str) -> io::Result<TlsStream> {
        // SAFETY: `SCHANNEL_CRED` is a plain Win32 C struct for which all-zeroes is valid.
        let mut sc: SCHANNEL_CRED = unsafe { std::mem::zeroed() };
        sc.dwVersion = 4;
        // No client certificate offered; the server's checked by Schannel and below.
        sc.dwFlags = SCH_CRED_NO_DEFAULT_CREDS | SCH_USE_STRONG_CRYPTO;
        let mut creds = SecHandle {
            dwLower: 0,
            dwUpper: 0,
        };
        // SAFETY: `UNISP_NAME_W` is a valid constant package name, `sc` is initialized, and `creds` is a valid local out-pointer.
        let rc = unsafe {
            AcquireCredentialsHandleW(
                ptr::null(),
                UNISP_NAME_W,
                SECPKG_CRED_OUTBOUND,
                ptr::null(),
                &sc as *const _ as *const _,
                None,
                ptr::null(),
                &mut creds,
                ptr::null_mut(),
            )
        };
        if rc != SEC_E_OK {
            return Err(io::Error::other(format!(
                "AcquireCredentialsHandle (client) {rc:#x}"
            )));
        }
        let target = wide(host);
        let mut ctx = SecHandle {
            dwLower: 0,
            dwUpper: 0,
        };
        let mut incoming = Vec::new();
        let done = client_handshake(&mut sock, &creds, &target, &mut ctx, false, &mut incoming)
            .and_then(|()| check_server(&ctx, host));
        let sizes = done.and_then(|()| {
            // SAFETY: `SecPkgContext_StreamSizes` is a plain Win32 C struct for which all-zeroes is valid.
            let mut sizes: SecPkgContext_StreamSizes = unsafe { std::mem::zeroed() };
            // SAFETY: `ctx` is an initialized SChannel context and `sizes` is a valid writable out-pointer.
            let rc = unsafe {
                QueryContextAttributesW(
                    &ctx,
                    SECPKG_ATTR_STREAM_SIZES,
                    &mut sizes as *mut _ as *mut _,
                )
            };
            if rc == SEC_E_OK {
                Ok(sizes)
            } else {
                Err(io::Error::other(format!("QueryContextAttributes {rc:#x}")))
            }
        });
        match sizes {
            Ok(sizes) => Ok(TlsStream {
                sock,
                ctx,
                sizes,
                incoming,
                plain: Vec::new(),
                outgoing: Vec::new(),
                outgoing_pos: 0,
                needs_more_input: false,
                nonblocking: false,
                eof: false,
                server_cert: None,
                client: Some((creds, target)),
            }),
            Err(e) => {
                if ctx.dwLower != 0 || ctx.dwUpper != 0 {
                    // SAFETY: `ctx` is an initialized owned SChannel context being cleaned up on error.
                    unsafe { DeleteSecurityContext(&ctx) };
                }
                // SAFETY: `creds` is an initialized owned credential handle being cleaned up on error.
                unsafe { FreeCredentialsHandle(&creds) };
                Err(e)
            }
        }
    }
}

/// The client side of a handshake on `ctx`: the first (`have_ctx` false), or one the
/// server starts later (TLS 1.3's tickets and key updates come as SEC_I_RENEGOTIATE).
pub(crate) fn client_handshake(
    sock: &mut TcpStream,
    creds: &SecHandle,
    target: &[u16],
    ctx: &mut SecHandle,
    mut have_ctx: bool,
    incoming: &mut Vec<u8>,
) -> io::Result<()> {
    // A later handshake with nothing read yet starts by reading what the server sent.
    let mut need_more = have_ctx && incoming.is_empty();
    loop {
        if need_more {
            read_more(sock, incoming)?;
        }
        if incoming.len() > MAX_HANDSHAKE {
            return Err(io::Error::other("handshake too long"));
        }
        let mut in_bufs = [
            buf(SECBUFFER_TOKEN, incoming.as_mut_ptr(), incoming.len()),
            buf(SECBUFFER_EMPTY, ptr::null_mut(), 0),
        ];
        let in_desc = desc(&mut in_bufs);
        let mut out_bufs = [buf(SECBUFFER_TOKEN, ptr::null_mut(), 0)];
        let mut out_desc = desc(&mut out_bufs);
        let mut attrs = 0u32;
        // SAFETY: `creds`, `target`, `ctx`, `in_desc`, `out_desc`, and `attrs` are valid for the duration of the call.
        let rc = unsafe {
            InitializeSecurityContextW(
                creds,
                if have_ctx { &*ctx } else { ptr::null() },
                target.as_ptr(),
                ISC_FLAGS,
                0,
                0,
                if have_ctx && !incoming.is_empty() {
                    &in_desc
                } else {
                    ptr::null()
                },
                0,
                &mut *ctx,
                &mut out_desc,
                &mut attrs,
                ptr::null_mut(),
            )
        };
        have_ctx = true;
        let out = out_bufs[0];
        if out.cbBuffer > 0 && !out.pvBuffer.is_null() {
            // SAFETY: SChannel allocated `out.pvBuffer` with `out.cbBuffer` initialized bytes.
            let token = unsafe {
                std::slice::from_raw_parts(out.pvBuffer as *const u8, out.cbBuffer as usize)
            };
            let sent = sock.write_all(token);
            // SAFETY: `out.pvBuffer` was allocated by `InitializeSecurityContextW` (`ISC_REQ_ALLOCATE_MEMORY`) and is freed once here.
            unsafe { FreeContextBuffer(out.pvBuffer) };
            sent?;
        }
        match rc {
            SEC_E_INCOMPLETE_MESSAGE => need_more = true,
            SEC_I_CONTINUE_NEEDED | SEC_E_OK => {
                if in_bufs[1].BufferType == SECBUFFER_EXTRA && in_bufs[1].cbBuffer > 0 {
                    let keep = in_bufs[1].cbBuffer as usize;
                    incoming.drain(..incoming.len().saturating_sub(keep));
                } else {
                    incoming.clear();
                }
                if rc == SEC_E_OK {
                    return Ok(());
                }
                need_more = incoming.is_empty();
            }
            other => {
                return Err(io::Error::other(format!(
                    "InitializeSecurityContext {other:#x}"
                )));
            }
        }
    }
}

/// The server's certificate chains to a trusted root and names `host` (Windows' SSL
/// policy, as .NET checks it), and isn't PeerParty's own.
fn check_server(ctx: &SecHandle, host: &str) -> io::Result<()> {
    let mut cert: *const CERT_CONTEXT = ptr::null();
    // SAFETY: `ctx` is an initialized SChannel context and `cert` is a valid writable out-pointer.
    let rc = unsafe {
        QueryContextAttributesW(
            ctx,
            SECPKG_ATTR_REMOTE_CERT_CONTEXT,
            &mut cert as *mut _ as *mut _,
        )
    };
    if rc != SEC_E_OK || cert.is_null() {
        return Err(io::Error::other(format!("no server certificate ({rc:#x})")));
    }
    // SAFETY: `cert` was checked non-null above and is freed after `verdict` is computed;
    // `pbCertEncoded` and `cbCertEncoded` are checked before forming the slice.
    let ours = unsafe {
        let c = &*cert;
        if c.pbCertEncoded.is_null() || c.cbCertEncoded == 0 {
            false
        } else {
            let der = std::slice::from_raw_parts(c.pbCertEncoded, c.cbCertEncoded as usize);
            is_peerparty(der)
        }
    };
    let verdict = if ours {
        Err(io::Error::other("the server is PeerParty's own"))
    } else {
        ssl_policy(cert, host)
    };
    // SAFETY: `cert` is an owned certificate context returned by `QueryContextAttributesW` and freed once here.
    unsafe { CertFreeCertificateContext(cert) };
    verdict
}

#[repr(C)]
struct SslPolicy {
    size: u32,
    auth_type: u32,
    checks: u32,
    server_name: *const u16,
}

/// Windows' SSL policy verdict on `cert` for `host`: chain built with the default
/// engine, then checked (0 = trusted).
fn ssl_policy(cert: *const CERT_CONTEXT, host: &str) -> io::Result<()> {
    // SAFETY: `CERT_CHAIN_PARA` is a plain Win32 C struct for which all-zeroes is valid before setting `cbSize`.
    let mut para: CERT_CHAIN_PARA = unsafe { std::mem::zeroed() };
    para.cbSize = std::mem::size_of::<CERT_CHAIN_PARA>() as u32;
    let mut chain = ptr::null_mut();
    // SAFETY: `cert` is a valid non-null certificate context, `para` is initialized, and `chain` is a valid out-pointer.
    let built = unsafe {
        CertGetCertificateChain(
            ptr::null_mut(),
            cert,
            ptr::null(),
            ptr::null_mut(),
            &para,
            0,
            ptr::null(),
            &mut chain,
        )
    };
    if built == 0 {
        return Err(io::Error::other(os_error("CertGetCertificateChain")));
    }
    let name = wide(host);
    let mut ssl = SslPolicy {
        size: std::mem::size_of::<SslPolicy>() as u32,
        auth_type: 2,
        checks: 0,
        server_name: name.as_ptr(),
    };
    let policy = CERT_CHAIN_POLICY_PARA {
        cbSize: std::mem::size_of::<CERT_CHAIN_POLICY_PARA>() as u32,
        dwFlags: 0,
        pvExtraPolicyPara: &mut ssl as *mut _ as *mut _,
    };
    // SAFETY: `CERT_CHAIN_POLICY_STATUS` is a plain Win32 C struct for which all-zeroes is valid before setting `cbSize`.
    let mut status: CERT_CHAIN_POLICY_STATUS = unsafe { std::mem::zeroed() };
    status.cbSize = std::mem::size_of::<CERT_CHAIN_POLICY_STATUS>() as u32;
    // SAFETY: `chain`, `policy`, `ssl`, `name`, and `status` are all valid and live for the duration of the call.
    let ok = unsafe { CertVerifyCertificateChainPolicy(4 as _, chain, &policy, &mut status) };
    // SAFETY: `chain` is an owned chain context returned by `CertGetCertificateChain` and freed once here.
    unsafe { CertFreeCertificateChain(chain) };
    match (ok, status.dwError) {
        (0, _) => Err(io::Error::other(os_error(
            "CertVerifyCertificateChainPolicy",
        ))),
        (_, 0) => Ok(()),
        (_, e) => Err(io::Error::other(format!(
            "the server's certificate isn't trusted for {host} ({e:#x})"
        ))),
    }
}

// ---- a game's request, passed on to the real host ----

/// Headers not passed on: about this connection, or ours to set.
const HOP: &[&str] = &[
    "host",
    "connection",
    "content-length",
    "transfer-encoding",
    "accept-encoding",
    "keep-alive",
    "te",
    "upgrade",
    "expect",
    "proxy-connection",
    "proxy-authorization",
];
/// The longest answer read.
const MAX_ANSWER: usize = 1 << 20;

/// How long a request passed on may take: to connect, and in all.
#[derive(Clone, Copy)]
pub struct Waits {
    pub connect: Duration,
    pub answer: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum HttpClientError {
    #[error("{0}")]
    Spawn(std::io::Error),
    #[error("no answer in {0} s")]
    Timeout(u64),
    #[error("lookup: {0}")]
    Lookup(std::io::Error),
    #[error("no IPv4 address")]
    NoIpv4,
    #[error("the name points at this PC")]
    LocalAddress,
    #[error("connect to {addr}: {err}")]
    Connect {
        addr: std::net::SocketAddr,
        err: std::io::Error,
    },
    #[error("TLS: {0}")]
    Tls(String),
    #[error("send: {0}")]
    Send(std::io::Error),
    #[error("receive: {0}")]
    Receive(std::io::Error),
    #[error("answer too long")]
    AnswerTooLong,
    #[error("not an HTTP answer")]
    NotHttp,
    #[error("truncated HTTP answer")]
    Truncated,
}

/// Maximum concurrent detached `peerparty-https-pass-on` threads so stalled hosts
/// cannot exhaust OS thread limits.
const MAX_PASS_ON_THREADS: usize = 32;
static ACTIVE_PASS_ON: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static DNS_BYPASS: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

pub(crate) fn register_dns_bypass(f: fn()) {
    if DNS_BYPASS.set(f).is_err() {
        crate::log!(
            "warning: https::client::register_dns_bypass called more than once; ignoring duplicate"
        );
    }
}

struct PassOnGuard;

impl Drop for PassOnGuard {
    fn drop(&mut self) {
        ACTIVE_PASS_ON.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// The game's request passed on to the real `host`, unchanged but for the headers about
/// the connection: (status, body). It runs on a thread of its own, whose lookups aren't
/// redirected (dns.rs), and the caller waits at most `waits.answer`.
pub fn pass_on(
    host: &'static str,
    req: &Request,
    waits: Waits,
) -> Result<(u16, String), HttpClientError> {
    ACTIVE_PASS_ON
        .try_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |n| (n < MAX_PASS_ON_THREADS).then_some(n + 1),
        )
        .map_err(|_| {
            HttpClientError::Spawn(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "too many concurrent pass_on requests",
            ))
        })?;
    let guard = PassOnGuard;
    let raw = request_bytes(host, req);
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("peerparty-https-pass-on".into())
        .spawn(move || {
            let _guard = guard;
            if let Some(bypass) = DNS_BYPASS.get() {
                bypass();
            }
            let _ = tx.send(exchange(host, &raw, waits));
        })
        .map_err(HttpClientError::Spawn)?;
    rx.recv_timeout(waits.answer)
        .unwrap_or(Err(HttpClientError::Timeout(waits.answer.as_secs())))
}

/// The game's request as it goes to `host`.
pub fn request_bytes(host: &str, req: &Request) -> Vec<u8> {
    use std::fmt::Write;
    let push_clean_token = |out: &mut String, s: &str| {
        for c in s.chars() {
            if !matches!(c, '\r' | '\n' | ' ' | '\t') {
                out.push(c);
            }
        }
    };
    let headers_cap: usize = req.headers.iter().map(|(k, v)| k.len() + v.len() + 4).sum();
    let mut head =
        String::with_capacity(req.method.len() + req.path.len() + host.len() + headers_cap + 96);
    push_clean_token(&mut head, &req.method);
    head.push(' ');
    push_clean_token(&mut head, &req.path);
    head.push_str(" HTTP/1.1\r\nHost: ");
    for c in host.chars() {
        if !matches!(c, '\r' | '\n') {
            head.push(c);
        }
    }
    head.push_str("\r\n");
    for (k, v) in &req.headers {
        if !k.is_empty()
            && !HOP.iter().any(|h| k.eq_ignore_ascii_case(h))
            && !k.contains([':', '\r', '\n'])
            && !v.contains(['\r', '\n'])
        {
            head.push_str(k);
            head.push_str(": ");
            head.push_str(v);
            head.push_str("\r\n");
        }
    }
    let _ = write!(
        head,
        "Content-Length: {}\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n",
        req.body.len()
    );
    let mut out = head.into_bytes();
    out.extend_from_slice(&req.body);
    out
}

/// Sends `raw` to `host` on port 443 and reads the whole answer: (status, body).
pub fn exchange(host: &str, raw: &[u8], waits: Waits) -> Result<(u16, String), HttpClientError> {
    let deadline = Instant::now() + waits.answer;
    let addr = (host, 443)
        .to_socket_addrs()
        .map_err(HttpClientError::Lookup)?
        .find(|a| a.is_ipv4())
        .ok_or(HttpClientError::NoIpv4)?;
    if addr.ip().is_loopback() || addr.ip().is_unspecified() {
        return Err(HttpClientError::LocalAddress);
    }
    let sock = TcpStream::connect_timeout(&addr, waits.connect)
        .map_err(|err| HttpClientError::Connect { addr, err })?;
    let rem = deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(HttpClientError::Timeout(waits.answer.as_secs()))?;
    let _ = sock.set_read_timeout(Some(rem));
    let _ = sock.set_write_timeout(Some(rem));
    let mut tls =
        TlsStream::connect(sock, host).map_err(|e| HttpClientError::Tls(e.to_string()))?;
    tls.write_all(raw).map_err(HttpClientError::Send)?;
    let head_request = raw
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"HEAD "));
    let mut got = Vec::new();
    let mut header_start = 0usize;
    let mut scan_from = 0usize;
    let mut chunked_state: Option<ChunkedState> = None;
    let mut chunk = [0u8; 16384];
    loop {
        let Some(rem) = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            return Err(HttpClientError::Timeout(waits.answer.as_secs()));
        };
        let _ = tls.set_read_timeout(Some(rem));
        match tls.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(chunk.get(..n).unwrap_or(&chunk)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e)
                if !got.is_empty()
                    && matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::UnexpectedEof
                    ) =>
            {
                // A close-delimited answer may end with a reset; a framed one is checked below.
                break;
            }
            Err(e) => return Err(HttpClientError::Receive(e)),
        }
        if got.len() > MAX_ANSWER {
            return Err(HttpClientError::AnswerTooLong);
        }
        if parse_response_framed_at(
            &got,
            head_request,
            &mut header_start,
            &mut scan_from,
            &mut chunked_state,
            false,
        )
        .is_some_and(|(_, _, complete, _)| complete)
        {
            break;
        }
    }
    let (status, body, complete, framed) = parse_response_framed_at(
        &got,
        head_request,
        &mut header_start,
        &mut scan_from,
        &mut chunked_state,
        true,
    )
    .ok_or(HttpClientError::NotHttp)?;
    if framed && !complete {
        return Err(HttpClientError::Truncated);
    }
    Ok((status, body))
}

/// Incremental state for chunked HTTP response bodies so each `read()` feeds only
/// newly arrived bytes into [`Dechunk`] instead of re-parsing the full buffer ($O(n^2)$).
struct ChunkedState {
    status: u16,
    dechunk: Dechunk,
    pending: Vec<u8>,
    fed_until: usize,
    complete: bool,
}

/// (status, body, whether the whole body is here) of an HTTP/1.1 answer read so far.
#[cfg(test)]
pub fn parse_response(got: &[u8]) -> Option<(u16, String, bool)> {
    let (mut header_start, mut scan_from, mut chunked_state) = (0usize, 0usize, None);
    let (status, body, complete, _) = parse_response_framed_at(
        got,
        false,
        &mut header_start,
        &mut scan_from,
        &mut chunked_state,
        true,
    )?;
    Some((status, body, complete))
}

/// Like `parse_response`, also reporting whether the response has explicit framing
/// (`framed == false` means close-delimited, so EOF completes it).
#[cfg(test)]
fn parse_response_framed(got: &[u8], head_request: bool) -> Option<(u16, String, bool, bool)> {
    let (mut header_start, mut scan_from, mut chunked_state) = (0usize, 0usize, None);
    parse_response_framed_at(
        got,
        head_request,
        &mut header_start,
        &mut scan_from,
        &mut chunked_state,
        true,
    )
}

/// Parses an HTTP/1.1 response incrementally, advancing `header_start` past interim 1xx
/// headers and `scan_from` to the end of already-scanned bytes so repeated calls on a
/// growing buffer scan for `\r\n\r\n` and decode chunked bodies in O(n) total time.
fn parse_response_framed_at(
    got: &[u8],
    head_request: bool,
    header_start: &mut usize,
    scan_from: &mut usize,
    chunked_state: &mut Option<ChunkedState>,
    decode_body: bool,
) -> Option<(u16, String, bool, bool)> {
    if let Some(st) = chunked_state.as_mut() {
        if let Some(tail) = got.get(st.fed_until..)
            && !tail.is_empty()
        {
            st.pending.extend_from_slice(tail);
            st.fed_until = got.len();
            st.complete = st.dechunk.feed(&mut st.pending).ok()?;
        }
        let body = if decode_body {
            String::from_utf8_lossy(st.dechunk.body()).into()
        } else {
            String::new()
        };
        return Some((st.status, body, st.complete, true));
    }
    let (end, head, status) = loop {
        let start = (*scan_from).max(*header_start);
        let Some(rel) = got
            .get(start..)
            .and_then(|s| s.windows(4).position(|w| w == b"\r\n\r\n"))
        else {
            *scan_from = got.len().saturating_sub(3).max(*header_start);
            return None;
        };
        let end = start + rel;
        let head = std::str::from_utf8(got.get(*header_start..end)?).ok()?;
        let status: u16 = head.split("\r\n").next()?.split(' ').nth(1)?.parse().ok()?;
        // Skip interim 1xx responses (e.g. 100 Continue, 103 Early Hints), keeping 101.
        if (100..200).contains(&status) && status != 101 {
            *header_start = end + 4;
            *scan_from = *header_start;
            continue;
        }
        *scan_from = end;
        break (end, head, status);
    };
    if head_request || status == 101 || status == 204 || status == 304 {
        return Some((status, String::new(), true, true));
    }
    let is_chunked = head
        .split("\r\n")
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .filter(|(k, _)| k.trim().eq_ignore_ascii_case("Transfer-Encoding"))
        .flat_map(|(_, v)| v.split(','))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .last()
        .is_some_and(|t| t.eq_ignore_ascii_case("chunked"));
    let rest = got.get(end + 4..)?;
    if is_chunked {
        // The sizes are the server's: one past anything read so far is "not yet" (the
        // read stops at MAX_ANSWER), never a sum that wraps.
        let mut dechunk = Dechunk::new(MAX_ANSWER);
        let mut pending = rest.to_vec();
        let complete = dechunk.feed(&mut pending).ok()?;
        let body = if decode_body {
            String::from_utf8_lossy(dechunk.body()).into()
        } else {
            String::new()
        };
        *chunked_state = Some(ChunkedState {
            status,
            dechunk,
            pending,
            fed_until: got.len(),
            complete,
        });
        return Some((status, body, complete, true));
    }
    let content_length = head
        .split("\r\n")
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("Content-Length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok());
    match content_length {
        Some(n) => {
            let body = if decode_body {
                String::from_utf8_lossy(rest.get(..rest.len().min(n)).unwrap_or(rest)).into()
            } else {
                String::new()
            };
            Some((status, body, rest.len() >= n, true))
        }
        None => {
            let body = if decode_body {
                String::from_utf8_lossy(rest).into()
            } else {
                String::new()
            };
            Some((status, body, false, false))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn the_games_request_goes_on_as_it_came() {
        let r = req(
            "POST",
            "/users/xuid(1)/permission/validate",
            &[
                ("Host", "privacy.xboxlive.com"),
                ("Authorization", "XBL3.0 x=1;tok"),
                ("Signature", "AAAA"),
                ("x-xbl-contract-version", "3"),
                ("Accept-Encoding", "gzip"),
                ("Connection", "keep-alive"),
                ("Content-Length", "2"),
            ],
            "{}",
        );
        let text = String::from_utf8(request_bytes("privacy.xboxlive.com", &r)).unwrap();
        assert!(
            text.starts_with(
                "POST /users/xuid(1)/permission/validate HTTP/1.1\r\nHost: privacy.xboxlive.com\r\n"
            ),
            "{text}"
        );
        for kept in [
            "Authorization: XBL3.0 x=1;tok\r\n",
            "Signature: AAAA\r\n",
            "x-xbl-contract-version: 3\r\n",
            "Content-Length: 2\r\n",
            "Accept-Encoding: identity\r\n",
            "Connection: close\r\n",
        ] {
            assert!(text.contains(kept), "{kept} in {text}");
        }
        assert!(!text.contains("gzip") && !text.contains("keep-alive"));
        assert!(text.ends_with("\r\n\r\n{}"));
    }

    #[test]
    fn answers_are_read_whole_plain_or_chunked() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        assert_eq!(parse_response(plain), Some((200, "hello".into(), true)));
        assert_eq!(
            parse_response(&plain[..plain.len() - 2]).map(|r| r.2),
            Some(false)
        );
        let chunked = b"HTTP/1.1 403 Forbidden\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x=y\r\nde\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked), Some((403, "abcde".into(), true)));
        assert_eq!(parse_response(&chunked[..60]).map(|r| r.2), Some(false));
        assert_eq!(
            parse_response(&chunked[..30]),
            None,
            "headers not all here yet"
        );
        assert_eq!(parse_response(b"garbage"), None);
    }

    #[test]
    fn request_bytes_strips_crlf_from_request_line_and_host() {
        let r = req(
            "GET\r\nX-Bad: 1",
            "/ok HTTP/1.1\r\nEvil: yes",
            &[("Bad:Name", "v"), ("X-Ok", "1")],
            "",
        );
        let text = String::from_utf8(request_bytes("example.com\r\nInjected: 1", &r)).unwrap();
        assert!(!text.contains("\r\nEvil:"), "{text}");
        assert!(!text.contains("\r\nInjected:"), "{text}");
        assert!(!text.contains("Bad:Name"), "{text}");
        assert!(text.contains("X-Ok: 1\r\n"), "{text}");
    }

    #[test]
    fn handles_multi_value_chunked_and_bodiless_statuses() {
        let multi =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n";
        assert_eq!(parse_response(multi), Some((200, "hi".into(), true)));
        let no_content = b"HTTP/1.1 204 No Content\r\n\r\n";
        assert_eq!(parse_response(no_content), Some((204, String::new(), true)));
        let truncated = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhi";
        assert_eq!(
            parse_response_framed(truncated, false),
            Some((200, "hi".into(), false, true))
        );
        // HEAD responses carry Content-Length / Transfer-Encoding metadata with no body.
        let head_cl = b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\n\r\n";
        assert_eq!(
            parse_response_framed(head_cl, true),
            Some((200, String::new(), true, true))
        );
        let head_chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert_eq!(
            parse_response_framed(head_chunked, true),
            Some((200, String::new(), true, true))
        );
        let head_interim =
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 512\r\n\r\n";
        assert_eq!(
            parse_response_framed(head_interim, true),
            Some((200, String::new(), true, true))
        );
        // Interim 1xx responses are skipped so the final response is parsed instead.
        let interim_only = b"HTTP/1.1 100 Continue\r\n\r\n";
        assert_eq!(parse_response(interim_only), None);
        let interim_then_ok =
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
        assert_eq!(
            parse_response(interim_then_ok),
            Some((200, "ok".into(), true))
        );
        // Expect is hop-by-hop and never forwarded with an already-complete request body.
        let r = req(
            "POST",
            "/test",
            &[("Expect", "100-continue"), ("X-Ok", "1")],
            "{}",
        );
        let text = String::from_utf8(request_bytes("example.com", &r)).unwrap();
        assert!(!text.to_ascii_lowercase().contains("expect:"), "{text}");
    }

    #[test]
    fn chunked_response_parses_incrementally_across_split_reads() {
        let full = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let (mut header_start, mut scan_from, mut state) = (0usize, 0usize, None);
        let mut got = Vec::new();
        let mut last = None;
        for b in full.iter().copied() {
            got.push(b);
            last = parse_response_framed_at(
                &got,
                false,
                &mut header_start,
                &mut scan_from,
                &mut state,
                true,
            );
            if last.as_ref().is_some_and(|(_, _, done, _)| *done) {
                break;
            }
        }
        assert_eq!(last, Some((200, "hello world".into(), true, true)));
        assert_eq!(got.len(), full.len());

        // When decode_body is false during read loop, body stays empty until final decode.
        let (mut hs, mut sf, mut st) = (0usize, 0usize, None);
        let partial =
            parse_response_framed_at(&full[..60], false, &mut hs, &mut sf, &mut st, false);
        assert_eq!(partial, Some((200, String::new(), false, true)));
        let done = parse_response_framed_at(full, false, &mut hs, &mut sf, &mut st, false);
        assert_eq!(done, Some((200, String::new(), true, true)));
        let final_decoded = parse_response_framed_at(full, false, &mut hs, &mut sf, &mut st, true);
        assert_eq!(final_decoded, Some((200, "hello world".into(), true, true)));
    }

    #[test]
    fn request_bytes_exact_wire_output_and_sanitization() {
        let r = req(
            "PO\rST ",
            "/a\tb\n?x=1",
            &[
                ("X-Custom", "val1"),
                ("Connection", "keep-alive"),
                ("Bad:Name", "drop"),
                ("X-Bad-Val", "line1\r\nline2"),
                ("X-Empty", ""),
            ],
            "body!",
        );
        let raw = request_bytes("api.example\r\n.com", &r);
        let expected = b"POST /ab?x=1 HTTP/1.1\r\nHost: api.example.com\r\nX-Custom: val1\r\nX-Empty: \r\nContent-Length: 5\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\nbody!";
        assert_eq!(raw.as_slice(), expected.as_slice());
    }
}
