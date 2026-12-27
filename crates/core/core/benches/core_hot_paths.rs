//! Runnable zero-dependency micro-benchmarks for `peerparty_core` hot paths.
//!
//! Run with: `cargo bench --locked -p peerparty_core --bench core_hot_paths`

use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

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
    if !bench_bencode() {
        eprintln!("core_hot_paths benchmark failed");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
