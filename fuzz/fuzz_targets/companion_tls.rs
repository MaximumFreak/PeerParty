#![no_main]

use libfuzzer_sys::fuzz_target;
use peerparty_companion::tls;

fuzz_target!(|data: &[u8]| {
    // 1. Direct ClientHello body parser.
    let _ = tls::fuzz_parse_client_hello(data);

    // 2. Plaintext TLS record header + fragmented ClientHello reassembly.
    let _ = tls::fuzz_read_plaintext_handshake(data);

    // 3. Constant-time comparison.
    let mid = data.len() / 2;
    if let Some((lhs, rhs)) = data.split_at_checked(mid) {
        let _ = tls::constant_time_eq(lhs, rhs);
    }

    // 4. Encrypted record layer parsers using fuzz-supplied 32-byte traffic secret.
    if let Some((secret_slice, rest)) = data.split_at_checked(32) {
        let mut secret = [0u8; 32];
        secret.copy_from_slice(secret_slice);

        let _ = tls::fuzz_read_encrypted_client_finished(&secret, rest);
        let _ = tls::fuzz_fill_tls_read_buf(&secret, rest);

        if let Some((hdr_slice, payload_slice)) = rest.split_at_checked(5) {
            let mut hdr = [0u8; 5];
            hdr.copy_from_slice(hdr_slice);
            let mut payload = payload_slice.to_vec();
            let _ = tls::fuzz_decrypt_record(&secret, &hdr, &mut payload);
        }

        let label_end = rest.len().min(32);
        let mut out = [0u8; 32];
        if let Some(label) = rest.get(..label_end) {
            let _ = tls::fuzz_hkdf_expand_label(&secret, label, rest, &mut out);
        }
    }
});
