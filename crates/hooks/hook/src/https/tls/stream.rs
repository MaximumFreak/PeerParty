use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::ptr;

use windows_sys::Win32::Security::Authentication::Identity::{
    AcceptSecurityContext, DecryptMessage, DeleteSecurityContext, EncryptMessage,
    FreeContextBuffer, FreeCredentialsHandle, QueryContextAttributesW, SecBuffer, SecBufferDesc,
    SecPkgContext_StreamSizes,
};
use windows_sys::Win32::Security::Credentials::SecHandle;

use super::{
    ASC_FLAGS, MAX_HANDSHAKE, SEC_E_INCOMPLETE_MESSAGE, SEC_E_OK, SEC_I_CONTEXT_EXPIRED,
    SEC_I_CONTINUE_NEEDED, SEC_I_RENEGOTIATE, SECBUFFER_DATA, SECBUFFER_EMPTY, SECBUFFER_EXTRA,
    SECBUFFER_STREAM_HEADER, SECBUFFER_STREAM_TRAILER, SECBUFFER_TOKEN, SECPKG_ATTR_STREAM_SIZES,
    cert, cert_for_host,
};

// ---- a server-side TLS stream ----

pub(crate) struct TlsStream {
    pub(in crate::https) sock: TcpStream,
    pub(in crate::https) ctx: SecHandle,
    pub(in crate::https) sizes: SecPkgContext_StreamSizes,
    /// Received bytes not yet decrypted.
    pub(in crate::https) incoming: Vec<u8>,
    /// Decrypted bytes not yet read.
    pub(in crate::https) plain: Vec<u8>,
    /// Encrypted record bytes awaiting socket writability (non-blocking mode).
    pub(in crate::https) outgoing: Vec<u8>,
    /// Read offset into `outgoing`.
    pub(in crate::https) outgoing_pos: usize,
    /// True after a non-blocking read hit `WouldBlock` on an incomplete TLS record.
    pub(in crate::https) needs_more_input: bool,
    /// Whether `sock` is currently in non-blocking mode.
    pub(in crate::https) nonblocking: bool,
    pub(in crate::https) eof: bool,
    /// A client stream's credentials and the server name it checks.
    pub(in crate::https) client: Option<(SecHandle, Vec<u16>)>,
}

pub(in crate::https) fn buf(kind: u32, data: *mut u8, len: usize) -> SecBuffer {
    SecBuffer {
        cbBuffer: len as u32,
        BufferType: kind,
        pvBuffer: data.cast(),
    }
}

pub(in crate::https) fn desc(bufs: &mut [SecBuffer]) -> SecBufferDesc {
    SecBufferDesc {
        ulVersion: 0,
        cBuffers: bufs.len() as u32,
        pBuffers: bufs.as_mut_ptr(),
    }
}

pub(in crate::https) fn read_more(sock: &mut TcpStream, into: &mut Vec<u8>) -> io::Result<()> {
    let mut chunk = [0u8; 16384];
    loop {
        match sock.read(&mut chunk) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                into.extend_from_slice(chunk.get(..n).unwrap_or(&chunk));
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

impl TlsStream {
    /// Runs the server side of the handshake.
    pub fn accept(mut sock: TcpStream) -> io::Result<TlsStream> {
        let mut ctx = SecHandle {
            dwLower: 0,
            dwUpper: 0,
        };
        let mut incoming = Vec::new();
        if let Err(e) = handshake(&mut sock, &mut ctx, false, &mut incoming) {
            if ctx.dwLower != 0 || ctx.dwUpper != 0 {
                // SAFETY: `ctx` is an initialized owned SChannel context being cleaned up on error.
                unsafe { DeleteSecurityContext(&ctx) };
            }
            return Err(e);
        }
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
        if rc != SEC_E_OK {
            // SAFETY: `ctx` is an initialized owned SChannel context being cleaned up on error.
            unsafe { DeleteSecurityContext(&ctx) };
            return Err(io::Error::other(format!("QueryContextAttributes {rc:#x}")));
        }
        Ok(TlsStream {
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
            client: None,
        })
    }
}

/// Extracts the lowercase ASCII SNI hostname from a TLS ClientHello record, if present.
pub(super) fn parse_client_hello_sni(buf: &[u8]) -> Option<String> {
    let &[0x16, 0x03, _, rl0, rl1, ..] = buf else {
        return None;
    };
    if buf.len() < 9 {
        return None;
    }
    let rec_len = u16::from_be_bytes([rl0, rl1]) as usize;
    let rec_end = 5usize.checked_add(rec_len)?;
    let rec = buf.get(5..rec_end)?;
    let &[0x01, hl0, hl1, hl2, ..] = rec else {
        return None;
    };
    let hs_len = ((hl0 as usize) << 16) | ((hl1 as usize) << 8) | (hl2 as usize);
    let body = rec.get(4..4usize.checked_add(hs_len)?)?;

    // Skip client_version (2) + random (32).
    let mut pos = 34usize;
    let sid_len = *body.get(pos)? as usize;
    pos = pos.checked_add(1)?.checked_add(sid_len)?;

    let cs_hi = *body.get(pos)?;
    let cs_lo = *body.get(pos + 1)?;
    let cs_len = u16::from_be_bytes([cs_hi, cs_lo]) as usize;
    pos = pos.checked_add(2)?.checked_add(cs_len)?;

    let comp_len = *body.get(pos)? as usize;
    pos = pos.checked_add(1)?.checked_add(comp_len)?;

    let ext_hi = *body.get(pos)?;
    let ext_lo = *body.get(pos + 1)?;
    let ext_total = u16::from_be_bytes([ext_hi, ext_lo]) as usize;
    pos = pos.checked_add(2)?;
    let ext_end = pos.checked_add(ext_total)?;
    let exts = body.get(pos..ext_end)?;

    let mut epos = 0usize;
    while let Some(&[et0, et1, el0, el1]) = exts.get(epos..epos + 4) {
        let etype = u16::from_be_bytes([et0, et1]);
        let elen = u16::from_be_bytes([el0, el1]) as usize;
        epos += 4;
        let data = exts.get(epos..epos.checked_add(elen)?)?;
        epos += elen;
        if etype == 0x0000 {
            let &[ll0, ll1, ..] = data else {
                return None;
            };
            let list_len = u16::from_be_bytes([ll0, ll1]) as usize;
            let list = data.get(2..2usize.checked_add(list_len)?)?;
            let mut lpos = 0usize;
            while let Some(&[name_type, nl0, nl1]) = list.get(lpos..lpos + 3) {
                let name_len = u16::from_be_bytes([nl0, nl1]) as usize;
                lpos += 3;
                let name_bytes = list.get(lpos..lpos.checked_add(name_len)?)?;
                lpos += name_len;
                if name_type == 0x00 {
                    let s = std::str::from_utf8(name_bytes).ok()?;
                    return Some(s.trim_end_matches('.').to_ascii_lowercase());
                }
            }
            return None;
        }
    }
    None
}

/// The server side of a handshake on `ctx`: the first one (`have_ctx` false), or one
/// the client starts later (`SEC_I_RENEGOTIATE`). `incoming` holds what was read and
/// not used; what is left over after the handshake stays there.
fn handshake(
    sock: &mut TcpStream,
    ctx: &mut SecHandle,
    mut have_ctx: bool,
    incoming: &mut Vec<u8>,
) -> io::Result<()> {
    let cert = if !have_ctx {
        // Read the first TLS record so we can inspect SNI and serve a per-host leaf cert
        // signed by our session Root CA for probed or dynamically learned hosts.
        while incoming.len() < 5 {
            read_more(sock, incoming)?;
        }
        if let &[0x16, _, _, rl0, rl1, ..] = incoming.as_slice() {
            let rec_len = u16::from_be_bytes([rl0, rl1]) as usize;
            let need = 5usize.saturating_add(rec_len);
            if need > MAX_HANDSHAKE {
                return Err(io::Error::other("handshake too long"));
            }
            while incoming.len() < need {
                read_more(sock, incoming)?;
            }
        }
        match parse_client_hello_sni(incoming).as_deref() {
            Some(host) if crate::https::learn::needs_dynamic_cert(host) => cert_for_host(host),
            _ => cert(),
        }
    } else {
        cert()
    }
    .ok_or_else(|| io::Error::other("no certificate"))?;
    {
        loop {
            if incoming.is_empty() {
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
            // SAFETY: `cert.credentials`, `ctx`, `in_desc`, `out_desc`, and `attrs` are valid for the duration of the call.
            let rc = unsafe {
                AcceptSecurityContext(
                    &cert.credentials,
                    if have_ctx { &*ctx } else { ptr::null() },
                    &in_desc,
                    ASC_FLAGS,
                    0,
                    &mut *ctx,
                    &mut out_desc,
                    &mut attrs,
                    ptr::null_mut(),
                )
            };
            // A first call that wanted more input made no context yet: the next one
            // starts it again (passing the empty handle would fail it as invalid).
            if rc != SEC_E_INCOMPLETE_MESSAGE {
                have_ctx = true;
            }
            let out = out_bufs[0];
            if out.cbBuffer > 0 && !out.pvBuffer.is_null() {
                // SAFETY: SChannel allocated `out.pvBuffer` with `out.cbBuffer` initialized bytes.
                let token = unsafe {
                    std::slice::from_raw_parts(out.pvBuffer as *const u8, out.cbBuffer as usize)
                };
                let sent = sock.write_all(token);
                // SAFETY: `out.pvBuffer` was allocated by `AcceptSecurityContext` (`ASC_REQ_ALLOCATE_MEMORY`) and is freed once here.
                unsafe { FreeContextBuffer(out.pvBuffer) };
                sent?;
            }
            match rc {
                SEC_E_INCOMPLETE_MESSAGE => {
                    read_more(sock, incoming)?;
                    continue;
                }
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
                }
                other => {
                    return Err(io::Error::other(format!(
                        "AcceptSecurityContext {other:#x}"
                    )));
                }
            }
        }
    }
}

impl TlsStream {
    /// A read timeout on the socket underneath: a read that times out fails with
    /// WouldBlock / TimedOut and loses nothing (Wire polls its outbox between reads).
    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.sock.set_read_timeout(timeout)
    }

    /// The underlying TCP socket (for OS `WSAPoll` / `poll` readiness checks).
    pub fn socket(&self) -> &TcpStream {
        &self.sock
    }

    /// Switches the underlying socket between blocking and non-blocking mode.
    pub fn set_nonblocking(&mut self, nonblocking: bool) -> io::Result<()> {
        self.sock.set_nonblocking(nonblocking)?;
        self.nonblocking = nonblocking;
        Ok(())
    }

    /// True if buffered plaintext, unread ciphertext, or EOF can make immediate read
    /// progress without waiting on the socket.
    pub fn has_buffered_read(&self) -> bool {
        !self.plain.is_empty() || (!self.incoming.is_empty() && !self.needs_more_input) || self.eof
    }

    /// True if encrypted record bytes are queued waiting for socket writability.
    pub fn wants_write(&self) -> bool {
        self.outgoing_pos < self.outgoing.len()
    }

    /// Flushes any queued encrypted bytes to the underlying socket.
    pub fn flush_outgoing(&mut self) -> io::Result<()> {
        while let Some(rem) = self.outgoing.get(self.outgoing_pos..)
            && !rem.is_empty()
        {
            match self.sock.write(rem) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => self.outgoing_pos += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        self.outgoing.clear();
        self.outgoing_pos = 0;
        Ok(())
    }

    /// Decrypts at least one record into `plain`, or reports the end of the stream.
    fn fill(&mut self) -> io::Result<bool> {
        while self.plain.is_empty() && !self.eof {
            if self.incoming.is_empty() {
                match read_more(&mut self.sock, &mut self.incoming) {
                    Ok(()) => self.needs_more_input = false,
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                        self.eof = true;
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        self.needs_more_input = true;
                        return Err(e);
                    }
                    Err(e) => return Err(e),
                }
            }
            let mut bufs = [
                buf(
                    SECBUFFER_DATA,
                    self.incoming.as_mut_ptr(),
                    self.incoming.len(),
                ),
                buf(SECBUFFER_EMPTY, ptr::null_mut(), 0),
                buf(SECBUFFER_EMPTY, ptr::null_mut(), 0),
                buf(SECBUFFER_EMPTY, ptr::null_mut(), 0),
            ];
            let d = desc(&mut bufs);
            // SAFETY: `self.ctx` is an initialized SChannel context and `d` describes `self.incoming` for in-place decryption.
            let rc = unsafe { DecryptMessage(&self.ctx, &d, 0, ptr::null_mut()) };
            match rc {
                SEC_E_OK => {
                    self.needs_more_input = false;
                    // The next record's bytes (EXTRA) are moved to the front of the same
                    // buffer: one allocation for the connection, not one a record.
                    let mut extra = None;
                    for b in &bufs {
                        if b.BufferType == SECBUFFER_DATA && b.cbBuffer > 0 {
                            // SAFETY: `DecryptMessage` returned `SEC_E_OK` with a valid data slice inside `self.incoming`.
                            self.plain.extend_from_slice(unsafe {
                                std::slice::from_raw_parts(
                                    b.pvBuffer as *const u8,
                                    b.cbBuffer as usize,
                                )
                            });
                        } else if b.BufferType == SECBUFFER_EXTRA && b.cbBuffer > 0 {
                            extra = Some((b.pvBuffer as usize, b.cbBuffer as usize));
                        }
                    }
                    let base = self.incoming.as_ptr() as usize;
                    match extra {
                        Some((at, n)) if at >= base && at - base + n <= self.incoming.len() => {
                            self.incoming.copy_within(at - base..at - base + n, 0);
                            self.incoming.truncate(n);
                        }
                        Some((at, n)) => {
                            // SAFETY: SChannel returned an extra buffer of `n` valid bytes.
                            self.incoming =
                                unsafe { std::slice::from_raw_parts(at as *const u8, n) }.to_vec();
                        }
                        None => self.incoming.clear(),
                    }
                }
                SEC_E_INCOMPLETE_MESSAGE => {
                    if self.incoming.len() > MAX_HANDSHAKE {
                        return Err(io::Error::other("TLS record too long"));
                    }
                    match read_more(&mut self.sock, &mut self.incoming) {
                        Ok(()) => self.needs_more_input = false,
                        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => self.eof = true,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            self.needs_more_input = true;
                            return Err(e);
                        }
                        Err(e) => return Err(e),
                    }
                }
                SEC_I_CONTEXT_EXPIRED => self.eof = true,
                SEC_I_RENEGOTIATE => {
                    self.needs_more_input = false;
                    // The record's handshake message goes to AcceptSecurityContext (as
                    // the extra buffer); any data that came with it is kept.
                    let mut extra = Vec::new();
                    for b in &bufs {
                        if b.BufferType == SECBUFFER_DATA && b.cbBuffer > 0 {
                            // SAFETY: `DecryptMessage` returned a valid data slice inside `self.incoming`.
                            self.plain.extend_from_slice(unsafe {
                                std::slice::from_raw_parts(
                                    b.pvBuffer as *const u8,
                                    b.cbBuffer as usize,
                                )
                            });
                        } else if b.BufferType == SECBUFFER_EXTRA && b.cbBuffer > 0 {
                            // SAFETY: `DecryptMessage` returned a valid extra slice inside `self.incoming`.
                            extra = unsafe {
                                std::slice::from_raw_parts(
                                    b.pvBuffer as *const u8,
                                    b.cbBuffer as usize,
                                )
                            }
                            .to_vec();
                        }
                    }
                    self.incoming = extra;
                    if self.nonblocking {
                        let _ = self.sock.set_nonblocking(false);
                        let _ = self
                            .sock
                            .set_read_timeout(Some(std::time::Duration::from_secs(5)));
                        let _ = self
                            .sock
                            .set_write_timeout(Some(std::time::Duration::from_secs(5)));
                    }
                    let res = self.flush_outgoing().and_then(|()| match &self.client {
                        Some((creds, target)) => crate::https::client::client_handshake(
                            &mut self.sock,
                            creds,
                            target,
                            &mut self.ctx,
                            true,
                            &mut self.incoming,
                        ),
                        None => handshake(&mut self.sock, &mut self.ctx, true, &mut self.incoming),
                    });
                    if self.nonblocking {
                        let _ = self.sock.set_read_timeout(None);
                        let _ = self.sock.set_write_timeout(None);
                        let _ = self.sock.set_nonblocking(true);
                    }
                    res?;
                    // SAFETY: `SecPkgContext_StreamSizes` is a plain Win32 C struct for which all-zeroes is valid.
                    let mut sizes: SecPkgContext_StreamSizes = unsafe { std::mem::zeroed() };
                    // SAFETY: `self.ctx` is an initialized SChannel context and `sizes` is a valid writable out-pointer.
                    if unsafe {
                        QueryContextAttributesW(
                            &self.ctx,
                            SECPKG_ATTR_STREAM_SIZES,
                            &mut sizes as *mut _ as *mut _,
                        )
                    } == SEC_E_OK
                    {
                        self.sizes = sizes;
                    }
                }
                other => return Err(io::Error::other(format!("DecryptMessage {other:#x}"))),
            }
        }
        Ok(!self.plain.is_empty())
    }
}

impl Read for TlsStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if !self.fill()? {
            return Ok(0);
        }
        let n = out.len().min(self.plain.len());
        if let (Some(dst), Some(src)) = (out.get_mut(..n), self.plain.get(..n)) {
            dst.copy_from_slice(src);
        }
        self.plain.drain(..n);
        Ok(n)
    }
}

impl Write for TlsStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.wants_write() {
            self.flush_outgoing()?;
        }
        if data.is_empty() {
            return Ok(0);
        }
        let max = (self.sizes.cbMaximumMessage as usize).max(1);
        let header = self.sizes.cbHeader as usize;
        let trailer = self.sizes.cbTrailer as usize;
        let chunk = data.get(..data.len().min(max)).unwrap_or(data);
        self.outgoing.resize(header + chunk.len() + trailer, 0);
        if let Some(dst) = self.outgoing.get_mut(header..header + chunk.len()) {
            dst.copy_from_slice(chunk);
        }
        let base = self.outgoing.as_mut_ptr();
        let mut bufs = [
            buf(SECBUFFER_STREAM_HEADER, base, header),
            // SAFETY: `self.outgoing` was resized to `header + chunk.len() + trailer`, so `header` is in bounds.
            buf(SECBUFFER_DATA, unsafe { base.add(header) }, chunk.len()),
            buf(
                SECBUFFER_STREAM_TRAILER,
                // SAFETY: `self.outgoing` was resized to `header + chunk.len() + trailer`, so `header + chunk.len()` is in bounds.
                unsafe { base.add(header + chunk.len()) },
                trailer,
            ),
            buf(SECBUFFER_EMPTY, ptr::null_mut(), 0),
        ];
        let d = desc(&mut bufs);
        // SAFETY: `self.ctx` is an initialized SChannel context and `d` describes disjoint writable regions of `self.outgoing`.
        let rc = unsafe { EncryptMessage(&self.ctx, 0, &d, 0) };
        if rc != SEC_E_OK {
            self.outgoing.clear();
            self.outgoing_pos = 0;
            return Err(io::Error::other(format!("EncryptMessage {rc:#x}")));
        }
        let len = (bufs[0].cbBuffer + bufs[1].cbBuffer + bufs[2].cbBuffer) as usize;
        self.outgoing.truncate(len);
        self.outgoing_pos = 0;
        match self.flush_outgoing() {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        Ok(chunk.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_outgoing()?;
        self.sock.flush()
    }
}

impl crate::service_types::WsTlsStream for TlsStream {
    fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        TlsStream::set_read_timeout(self, timeout)
    }

    fn socket(&self) -> &TcpStream {
        TlsStream::socket(self)
    }

    fn set_nonblocking(&mut self, nonblocking: bool) -> io::Result<()> {
        TlsStream::set_nonblocking(self, nonblocking)
    }

    fn has_buffered_read(&self) -> bool {
        TlsStream::has_buffered_read(self)
    }

    fn wants_write(&self) -> bool {
        TlsStream::wants_write(self)
    }

    fn flush_write(&mut self) -> io::Result<()> {
        TlsStream::flush_outgoing(self)
    }
}

impl Drop for TlsStream {
    fn drop(&mut self) {
        // SAFETY: `self.ctx` is owned by this `TlsStream` and deleted once on drop.
        unsafe { DeleteSecurityContext(&self.ctx) };
        if let Some((creds, _)) = &self.client {
            // SAFETY: `creds` is owned by this `TlsStream` and freed once on drop.
            unsafe { FreeCredentialsHandle(creds) };
        }
    }
}
