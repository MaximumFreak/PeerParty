//! Criterion microbenchmarks for `peerparty_core` wire framing and ChaCha20-Poly1305 crypto.
//!
//! Run with: `cargo bench --locked -p peerparty_core --bench wire_crypto`

use criterion::{Criterion, criterion_group, criterion_main};
use peerparty_core::crypto::{Ephemeral, Keys, Replay, random_array};
use peerparty_core::{PeerId, fuzz_wire_beacon, fuzz_wire_msg, test_beacon};
use std::hint::black_box;

fn make_chan_data_frame(socket: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 4 + socket.len() + 2 + 4 + payload.len());
    out.push(13); // Msg::ChanData
    out.extend_from_slice(&(socket.len() as u32).to_le_bytes());
    out.extend_from_slice(socket.as_bytes());
    out.push(0); // channel
    out.push(1); // reliable
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn bench_crypto(c: &mut Criterion) {
    let mut group = c.benchmark_group("crypto");

    let psk = random_array::<32>();
    let a = Ephemeral::new();
    let b = Ephemeral::new();
    let (Some(ka), Some(kb)) = (
        Keys::derive(&psk, &a, &b.blob),
        Keys::derive(&psk, &b, &a.blob),
    ) else {
        return;
    };

    let ad = b"peerparty-hdr";
    let plain = vec![0x5au8; 1200];

    let mut counter = 0u64;
    group.bench_function("seal_open_alloc_1200b", |bench| {
        bench.iter(|| {
            let n = counter;
            counter = counter.wrapping_add(1);
            let sealed = ka.seal(n, ad, black_box(&plain));
            let opened = kb.open(n, ad, black_box(&sealed));
            black_box(opened)
        });
    });

    let ad_len = ad.len();
    let plain_len = plain.len();
    let mut buf = vec![0u8; ad_len + plain_len + 16];
    buf[..ad_len].copy_from_slice(ad);
    let mut ip_counter = 0u64;
    group.bench_function("seal_open_inplace_1200b", |bench| {
        bench.iter(|| {
            let n = ip_counter;
            ip_counter = ip_counter.wrapping_add(1);
            buf[ad_len..ad_len + plain_len].copy_from_slice(&plain);
            let opened = ka
                .seal_in_place_slice(n, &mut buf, ad_len, plain_len)
                .and_then(|sealed_len| kb.open_in_place_slice(n, ad, &mut buf[ad_len..sealed_len]));
            black_box(opened.map(<[u8]>::len))
        });
    });

    let mut replay = Replay::default();
    let mut rc = 1u64;
    group.bench_function("replay_fresh_commit", |bench| {
        bench.iter(|| {
            let n = rc;
            rc = rc.wrapping_add(1);
            let ok = replay.fresh(black_box(n));
            if ok {
                replay.commit(n);
            }
            black_box(ok)
        });
    });

    group.finish();
}

fn bench_wire(c: &mut Criterion) {
    let mut group = c.benchmark_group("wire");

    let beacon = test_beacon("bench-game", PeerId::of_key(&[0x11; 32]), 7777);
    group.bench_function("beacon_round_trip", |bench| {
        bench.iter(|| fuzz_wire_beacon(black_box(&beacon)));
    });

    let small_payload = [0x3cu8; 64];
    let small_frame = make_chan_data_frame("game-main", &small_payload);
    group.bench_function("chan_data_round_trip_64b", |bench| {
        bench.iter(|| fuzz_wire_msg(black_box(&small_frame)));
    });

    let large_payload = vec![0x7eu8; 1200];
    let large_frame = make_chan_data_frame("game-main", &large_payload);
    group.bench_function("chan_data_round_trip_1200b", |bench| {
        bench.iter(|| fuzz_wire_msg(black_box(&large_frame)));
    });

    group.finish();
}

criterion_group!(benches, bench_crypto, bench_wire);
criterion_main!(benches);
