//! Criterion microbenchmarks for `peerparty_gfx` / `peerparty_protocol` frame-ring hot paths.
//!
//! Run with: `cargo bench --locked -p peerparty_gfx --bench frame_ring`

use criterion::{Criterion, criterion_group, criterion_main};
use peerparty_gfx::ring::pixel_frames;
use peerparty_protocol::frame_ring::{
    BLOCK_SIZE, FLAG_COMPOSITOR_LIVE, FLAG_SYNC_WANTED, RingHeader, RingPerfSummary,
    bytes_per_pixel, pixels_size, slot_bytes,
};
use std::hint::black_box;

#[repr(C, align(64))]
struct AlignedBlock([u8; BLOCK_SIZE]);

fn bench_frame_ring(c: &mut Criterion) {
    let mut group = c.benchmark_group("frame_ring");

    let block = AlignedBlock([0u8; BLOCK_SIZE]);
    // SAFETY: `block.0` is 64-byte aligned, `BLOCK_SIZE` bytes long, and lives for the whole bench.
    let Some(hdr) = (unsafe { RingHeader::from_raw(block.0.as_ptr(), BLOCK_SIZE) }) else {
        return;
    };
    hdr.init();
    hdr.set_flag(FLAG_COMPOSITOR_LIVE, true);
    hdr.set_flag(FLAG_SYNC_WANTED, true);

    let generation = 1u32;
    let mut slot = 0usize;
    group.bench_function("publish_take_cycle", |b| {
        b.iter(|| {
            let next = hdr
                .pick_ready(generation, |_| true, |_| true, |_| false)
                .unwrap_or(slot);
            let seq = hdr.publish(generation, next, 0);
            let taken = hdr.take_ready(generation, |_| true);
            slot = next;
            black_box((seq, taken))
        });
    });

    let _ = hdr.publish(generation, 0, 0);
    group.bench_function("peek_ready", |b| {
        b.iter(|| black_box(hdr.peek_ready(generation, |_| true)));
    });

    group.bench_function("set_flag_noop", |b| {
        b.iter(|| black_box(hdr.set_flag(FLAG_COMPOSITOR_LIVE, true)));
    });

    group.bench_function("sync_active", |b| {
        b.iter(|| black_box(hdr.sync_active()));
    });

    group.bench_function("perf_summary_pack_unpack", |b| {
        b.iter(|| {
            let packed = RingPerfSummary::pack_us(
                black_box(16_667),
                black_box(19_400),
                black_box(24_200),
                black_box(850),
            );
            black_box(RingPerfSummary::unpack(packed))
        });
    });

    group.finish();
}

fn bench_pixel_layout(c: &mut Criterion) {
    let mut group = c.benchmark_group("frame_ring_layout");

    group.bench_function("bytes_per_pixel_bgra8", |b| {
        b.iter(|| black_box(bytes_per_pixel(black_box(87))));
    });

    group.bench_function("slot_bytes_1080p", |b| {
        b.iter(|| black_box(slot_bytes(black_box(1920 * 4), black_box(1080))));
    });

    group.bench_function("pixels_size_1080p", |b| {
        b.iter(|| black_box(pixels_size(black_box(1920 * 4), black_box(1080))));
    });

    group.bench_function("pixel_frames_mode", |b| {
        b.iter(|| black_box(pixel_frames(black_box(Some("pixels")))));
    });

    group.finish();
}

criterion_group!(benches, bench_frame_ring, bench_pixel_layout);
criterion_main!(benches);
