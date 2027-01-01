//! Fuzz helper entry points for the TLS 1.3 handshake and record layer.

use std::io;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use super::{
    TlsReadCounters, TrafficCipher, fill_tls_read_buf, hkdf_expand_label, parse_client_hello,
    read_encrypted_client_finished, read_plaintext_handshake,
};

/// Fuzz helper: parses a TLS 1.3 `ClientHello` handshake body.
pub fn fuzz_parse_client_hello(body: &[u8]) -> io::Result<()> {
    parse_client_hello(body).map(|_| ())
}

/// Fuzz helper: reads and reassembles plaintext TLS 1.3 handshake records from `data`.
pub fn fuzz_read_plaintext_handshake(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut cursor = io::Cursor::new(data);
    let deadline = Instant::now() + Duration::from_secs(1);
    read_plaintext_handshake(&mut cursor, deadline, &mut |_, _| {})
}

/// Fuzz helper: attempts to decrypt a single TLS 1.3 record using a traffic secret.
pub fn fuzz_decrypt_record(
    secret: &[u8; 32],
    hdr: &[u8; 5],
    payload: &mut [u8],
) -> io::Result<(u8, usize)> {
    let mut cipher = TrafficCipher::from_secret(secret)?;
    cipher.decrypt_record(hdr, payload)
}

/// Fuzz helper: reads and decrypts a client `Finished` flight from `data`.
pub fn fuzz_read_encrypted_client_finished(secret: &[u8; 32], data: &[u8]) -> io::Result<Vec<u8>> {
    let mut cipher = TrafficCipher::from_secret(secret)?;
    let mut cursor = io::Cursor::new(data);
    let deadline = Instant::now() + Duration::from_secs(1);
    read_encrypted_client_finished(&mut cursor, &mut cipher, deadline, &mut |_, _| {})
}

/// Fuzz helper: drives the TLS 1.3 post-handshake record loop (including `KeyUpdate`,
/// `ChangeCipherSpec`, alerts, and empty records) against `data`.
pub fn fuzz_fill_tls_read_buf(secret: &[u8; 32], data: &[u8]) -> io::Result<usize> {
    let mut cipher = TrafficCipher::from_secret(secret)?;
    let mut cursor = io::Cursor::new(data);
    let mut read_buf = Vec::new();
    let mut read_pos = 0usize;
    let mut eof = false;
    let mut counters = TlsReadCounters::default();
    let key_update_requested = AtomicBool::new(false);
    fill_tls_read_buf(
        &mut cursor,
        &mut cipher,
        &mut read_buf,
        &mut read_pos,
        &mut eof,
        &mut counters,
        &key_update_requested,
    )
}

/// Fuzz helper: runs RFC 8446 `HKDF-Expand-Label` with bounded `label` and `context`.
pub fn fuzz_hkdf_expand_label(
    secret: &[u8; 32],
    label: &[u8],
    context: &[u8],
    out: &mut [u8],
) -> io::Result<()> {
    if label.len() > 249 || context.len() > 255 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "hkdf label or context exceeds RFC 8446 u8 length",
        ));
    }
    hkdf_expand_label(secret, label, context, out)
}
