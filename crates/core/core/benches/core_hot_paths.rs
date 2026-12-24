//! Runnable zero-dependency micro-benchmarks for `peerparty_core` hot paths.
//!
//! Run with: `cargo bench --locked -p peerparty_core --bench core_hot_paths`

use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

use peerparty_core::crypto::{Ephemeral, Keys, random_array};
use peerparty_core::inet::dht::{B, dict};

fn report(name: &str, iters: u64, bytes_per_iter: usize, elapsed_ns: u128) {
    let ns_per_op = elapsed_ns as f64 / iters as f64;
    if bytes_per_iter > 0 && elapsed_ns > 0 {
        let total_bytes = (bytes_per_iter as f64) * (iters as f64);
        let mb_per_s = total_bytes / (elapsed_ns as f64 / 1_000.0);
        println!("{name:<36} {ns_per_op:9.1} ns/op  {mb_per_s:8.1} MB/s");
    } else {
        let mops = if elapsed_ns > 0 {
            (iters as f64) * 1_000.0 / (elapsed_ns as f64)
        } else {
            0.0
        };
        println!("{name:<36} {ns_per_op:9.1} ns/op  {mops:8.2} Mops/s");
    }
}

fn bench_crypto() -> bool {
    let psk = random_array::<32>();
    let a = Ephemeral::new();
    let b = Ephemeral::new();
    let (Some(ka), Some(kb)) = (
        Keys::derive(&psk, &a, &b.blob),
        Keys::derive(&psk, &b, &a.blob),
    ) else {
        return false;
    };

    let ad = b"peerparty-hdr";
    let plain = vec![0x5au8; 1200];
    let iters = 50_000u64;

    let t0 = Instant::now();
    for i in 0..iters {
        let sealed = ka.seal(i, ad, black_box(&plain));
        let Some(opened) = kb.open(i, ad, black_box(&sealed)) else {
            return false;
        };
        let _ = black_box(opened);
    }
    report(
        "crypto/seal_open_alloc_1200b",
        iters,
        plain.len(),
        t0.elapsed().as_nanos(),
    );

    let ad_len = ad.len();
    let plain_len = plain.len();
    let mut buf = vec![0u8; ad_len + plain_len + 16];
    buf[..ad_len].copy_from_slice(ad);

    let t1 = Instant::now();
    for i in 0..iters {
        buf[ad_len..ad_len + plain_len].copy_from_slice(&plain);
        let sealed_len = ka.seal_in_place_slice(i, &mut buf, ad_len, plain_len);
        let Some(opened) = kb.open_in_place_slice(i, ad, &mut buf[ad_len..sealed_len]) else {
            return false;
        };
        let _ = black_box(opened.len());
    }
    report(
        "crypto/seal_open_inplace_1200b",
        iters,
        plain_len,
        t1.elapsed().as_nanos(),
    );
    true
}

fn bench_bencode() -> bool {
    let msg = dict(vec![
        (
            "r",
            dict(vec![
                ("id", B::Bytes(vec![7u8; 20])),
                ("token", B::Bytes(b"tok".to_vec())),
                (
                    "values",
                    B::List(vec![
                        B::Bytes(vec![198, 51, 100, 1, 0x1a, 0xe1]),
                        B::Bytes(vec![198, 51, 100, 2, 0x1a, 0xe2]),
                    ]),
                ),
            ]),
        ),
        ("t", B::Bytes(b"ab".to_vec())),
        ("y", B::Bytes(b"r".to_vec())),
    ]);
    let encoded = msg.to_vec();
    let iters = 50_000u64;

    let t0 = Instant::now();
    let mut out = Vec::with_capacity(encoded.len());
    for _ in 0..iters {
        out.clear();
        black_box(&msg).encode(&mut out);
        let Some(decoded) = B::decode(black_box(&out)) else {
            return false;
        };
        let _ = black_box(decoded);
    }
    report(
        "dht/bencode_round_trip",
        iters,
        encoded.len(),
        t0.elapsed().as_nanos(),
    );
    true
}

fn main() -> ExitCode {
    if !bench_crypto() || !bench_bencode() {
        eprintln!("core_hot_paths benchmark failed");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
