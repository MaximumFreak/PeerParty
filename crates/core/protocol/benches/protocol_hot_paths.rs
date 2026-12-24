//! Runnable zero-dependency micro-benchmarks for `peerparty_protocol` hot paths.
//!
//! Run with: `cargo bench --locked -p peerparty_protocol --bench protocol_hot_paths`

use std::hint::black_box;
use std::process::ExitCode;
use std::time::Instant;

use peerparty_protocol::frame_ring::RingPerfSummary;
use peerparty_protocol::input_shm::PaneProjection;
use peerparty_protocol::ipc::HookMsg;
use peerparty_protocol::json::Json;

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

fn bench_json() -> bool {
    let sample = r#"{"t":"state","id":76561198012345679,"ok":true,"name":"PlayerOne","players":[{"id":1,"name":"Alice"},{"id":2,"name":"Bob"}],"lobby":{"open":true,"max":4}}"#;
    let iters = 20_000u64;

    let t0 = Instant::now();
    for _ in 0..iters {
        let Some(v) = Json::parse(black_box(sample)) else {
            return false;
        };
        let _ = black_box(v);
    }
    report("json/parse", iters, sample.len(), t0.elapsed().as_nanos());

    let Some(doc) = Json::parse(sample) else {
        return false;
    };
    let t1 = Instant::now();
    for _ in 0..iters {
        let out = doc.to_string();
        let _ = black_box(out);
    }
    report("json/display", iters, sample.len(), t1.elapsed().as_nanos());
    true
}

fn bench_hook_msg() -> bool {
    let msg = HookMsg::Viewport {
        width: 1920,
        height: 1080,
        hwnd: 0x0012_3456,
        api: "d3d11".into(),
    };
    let line = msg.to_line();
    let iters = 25_000u64;

    let t0 = Instant::now();
    for _ in 0..iters {
        let encoded = black_box(&msg).to_line();
        let Some(decoded) = HookMsg::from_line(&encoded) else {
            return false;
        };
        let _ = black_box(decoded);
    }
    report(
        "ipc/hook_msg_round_trip",
        iters,
        line.len(),
        t0.elapsed().as_nanos(),
    );
    true
}

fn bench_pane_and_perf() {
    let proj = PaneProjection {
        dest_x: 0,
        dest_y: 0,
        dest_w: 1920,
        dest_h: 1080,
        uv_bits: PaneProjection::uv_to_bits([0.0, 0.0, 1.0, 1.0]),
        compositor_hwnd: 1,
        flags: PaneProjection::rotation_flags(1),
    };
    let iters = 500_000u64;

    let t0 = Instant::now();
    let mut acc = 0i32;
    for i in 0..iters {
        let sx = (i % 1920) as i32;
        let sy = (i % 1080) as i32;
        if let Some((gx, gy)) = proj.project_to_client(black_box(sx), black_box(sy), 1280, 720) {
            acc = acc.wrapping_add(gx ^ gy);
        }
    }
    let _ = black_box(acc);
    report("pane/project_to_client", iters, 0, t0.elapsed().as_nanos());

    let t1 = Instant::now();
    let mut sum = 0.0f32;
    for i in 0..iters {
        let base = 8_000u32 + (i % 20_000) as u32;
        let packed = RingPerfSummary::pack_us(
            black_box(base),
            black_box(base + 2_000),
            black_box(base + 6_000),
            black_box(500),
        );
        if let Some(s) = RingPerfSummary::unpack(packed) {
            sum += s.avg_ms;
        }
    }
    let _ = black_box(sum);
    report("ring_perf/pack_unpack", iters, 0, t1.elapsed().as_nanos());
}

fn main() -> ExitCode {
    if !bench_json() || !bench_hook_msg() {
        eprintln!("protocol_hot_paths benchmark failed");
        return ExitCode::FAILURE;
    }
    bench_pane_and_perf();
    ExitCode::SUCCESS
}
