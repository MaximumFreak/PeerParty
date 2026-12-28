//! Criterion microbenchmarks for `peerparty_hook` hot pure-Rust dispatch, routing,
//! HTTP/WebSocket framing, encoding, SDK classification, and save-path matching paths.
//!
//! Run with: `cargo bench --locked -p peerparty_hook --bench hook_hot_paths`

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use peerparty_hook_rt::util::{encoding, http, ws};
use peerparty_protocol::detect::classify_sdk_filename;
use peerparty_protocol::saves::{CompiledRoots, Roots};

fn bench_http_routing(c: &mut Criterion) {
    let mut group = c.benchmark_group("hook_http_routing");

    let clean_path = "/api/v1/sessions/active/rooms/list/player-status";
    group.bench_function("normalize_refusal_path_clean", |b| {
        b.iter(|| black_box(http::normalize_refusal_path(black_box(clean_path))));
    });

    let encoded_path = "/v1/play/health/%252e%252e/%62illing;v=1?x=1#frag";
    group.bench_function("normalize_refusal_path_encoded", |b| {
        b.iter(|| black_box(http::normalize_refusal_path(black_box(encoded_path))));
    });

    let target = "/v2/sessions?region=us-east&maxPlayers=4&mode=coop&public=true&build=12345";
    group.bench_function("split_path_query_and_lookup", |b| {
        b.iter(|| {
            let (path, pairs) = http::split_path_query(black_box(target));
            let mode_len = http::query_one_ignore_case(&pairs, "mode").map(str::len);
            black_box((path.len(), mode_len))
        });
    });

    let chunked = b"c\r\nhello world!\r\n12\r\npeerparty-chunk-01\r\n0\r\n\r\n";
    group.bench_function("dechunk_feed_multi", |b| {
        b.iter(|| {
            let mut dec = http::Dechunk::new(4096);
            let mut buf = chunked.to_vec();
            let done = dec.feed(&mut buf);
            black_box((done.ok(), dec.body().len()))
        });
    });

    group.finish();
}

fn bench_encodings_and_ws(c: &mut Criterion) {
    let mut group = c.benchmark_group("hook_encoding_ws");
    let payload: Vec<u8> = (0..128u8).collect();
    let b64 = encoding::base64(&payload);
    let uuid = "01020304-0506-0708-090a-0b0c0d0e0f10";

    group.bench_function("base64_encode_128b", |b| {
        b.iter(|| black_box(encoding::base64(black_box(&payload))));
    });

    group.bench_function("base64_decode_128b", |b| {
        b.iter(|| black_box(encoding::base64_decode(black_box(&b64))));
    });

    group.bench_function("peer_from_hex_uuid", |b| {
        b.iter(|| black_box(encoding::peer_from_hex(black_box(uuid))));
    });

    let ws_frame = ws::frame(ws::OP_BINARY, &payload);
    group.bench_function("ws_parse_frame_128b", |b| {
        b.iter(|| black_box(ws::parse_frame(black_box(&ws_frame))));
    });

    group.finish();
}

fn bench_matching(c: &mut Criterion) {
    let mut group = c.benchmark_group("hook_matching");

    let names = [
        "steam_api64.dll",
        "EOSSDK-Win64-Shipping.dll",
        "Galaxy64.dll",
        "PartyWin.dll",
        "kernel32.dll",
    ];
    group.bench_function("classify_sdk_filename_batch", |b| {
        b.iter(|| {
            let mut hits = 0usize;
            for name in names {
                if classify_sdk_filename(black_box(name)).is_some() {
                    hits += 1;
                }
            }
            black_box(hits)
        });
    });

    let roots = Roots {
        local_low: Some(r"C:\Users\Player\AppData\LocalLow".into()),
        local: Some(r"C:\Users\Player\AppData\Local".into()),
        roaming: Some(r"C:\Users\Player\AppData\Roaming".into()),
        documents: Some(r"C:\Users\Player\Documents".into()),
        saved_games: Some(r"C:\Users\Player\Saved Games".into()),
        game_dir: Some(r"C:\Games\ExampleGame".into()),
        extra: Vec::new(),
        shared: vec![r"C:\ProgramData\ExampleGame\Shared".into()],
    };
    let compiled = CompiledRoots::new(&roots);
    let save_path = r"C:\Users\Player\AppData\LocalLow\Studio\Title\slot0.sav";
    group.bench_function("compiled_roots_classify_hit", |b| {
        b.iter(|| black_box(compiled.classify_cow(black_box(save_path))));
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_http_routing,
    bench_encodings_and_ws,
    bench_matching
);
criterion_main!(benches);
