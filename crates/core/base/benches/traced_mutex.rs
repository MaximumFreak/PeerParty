//! Criterion microbenchmarks for `peerparty_base` hot paths:
//! uncontended `traced::Mutex::lock` vs `std::sync::Mutex::lock`, `redact`, and `hash`.
//!
//! Run with: `cargo bench --locked -p peerparty_base --bench traced_mutex`

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use criterion::{Criterion, criterion_group, criterion_main};
use peerparty_base::hash::{Fnv1a64, fnv1a32, fnv1a64};
use peerparty_base::redact;
use peerparty_base::sync::traced::Mutex as TracedMutex;
use std::hint::black_box;

fn bench_mutex(c: &mut Criterion) {
    let mut group = c.benchmark_group("mutex_uncontended");

    let traced = TracedMutex::new("bench", 0u64);
    group.bench_function("traced_mutex_lock", |b| {
        b.iter(|| {
            let mut g = traced.lock();
            *g = g.wrapping_add(1);
            black_box(*g)
        });
    });

    let std_mutex = std::sync::Mutex::new(0u64);
    group.bench_function("std_mutex_lock", |b| {
        b.iter(|| {
            let mut g = std_mutex.lock().unwrap_or_else(|e| e.into_inner());
            *g = g.wrapping_add(1);
            black_box(*g)
        });
    });

    group.finish();
}

fn bench_redact(c: &mut Criterion) {
    let mut group = c.benchmark_group("redact");
    let repl = Ipv4Addr::new(198, 18, 4, 9);
    let public_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 5)), 7777);
    let local_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20));

    group.bench_function("scrub_clean_str", |b| {
        b.iter(|| {
            black_box(redact::scrub(
                black_box("name"),
                black_box("player_one"),
                repl,
            ))
        });
    });

    group.bench_function("scrub_ipv4_port", |b| {
        b.iter(|| {
            black_box(redact::scrub(
                black_box("server_addr"),
                black_box("host=203.0.113.5:7777"),
                repl,
            ))
        });
    });

    group.bench_function("has_address_clean", |b| {
        b.iter(|| black_box(redact::has_address(black_box("ordinary lobby name"))));
    });

    group.bench_function("has_address_ipv4", |b| {
        b.iter(|| black_box(redact::has_address(black_box("join 203.0.113.5 now"))));
    });

    group.bench_function("is_local_v4", |b| {
        b.iter(|| black_box(redact::is_local(black_box(local_ip))));
    });

    group.bench_function("addr_tag", |b| {
        b.iter(|| black_box(redact::addr(black_box(public_addr))));
    });

    group.bench_function("log_line_clean", |b| {
        b.iter(|| {
            black_box(redact::log_line(black_box(
                "peerparty: session started ok with 2 panes",
            )))
        });
    });

    group.finish();
}

fn bench_hash(c: &mut Criterion) {
    let mut group = c.benchmark_group("hash");
    let small = b"peerparty-channel-key";
    let large = [0x5au8; 1024];

    group.bench_function("fnv1a64_21b", |b| {
        b.iter(|| black_box(fnv1a64(black_box(small))));
    });

    group.bench_function("fnv1a64_1024b", |b| {
        b.iter(|| black_box(fnv1a64(black_box(&large))));
    });

    group.bench_function("fnv1a32_21b", |b| {
        b.iter(|| black_box(fnv1a32(black_box(small))));
    });

    group.bench_function("fnv1a64_stream_1024b", |b| {
        b.iter(|| {
            let mut h = Fnv1a64::new();
            h.write_bytes(black_box(&large));
            black_box(h.finish_u64())
        });
    });

    group.finish();
}

criterion_group!(benches, bench_mutex, bench_redact, bench_hash);
criterion_main!(benches);
