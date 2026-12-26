//! Zero-dependency deterministic property-based tests for `peerparty_protocol`.

use peerparty_protocol::frame_ring::{
    RingHeader, RingPerfSummary, SLOTS, bytes_per_pixel, pixels_size, slot_bytes,
};
use peerparty_protocol::input_shm::PaneProjection;
use peerparty_protocol::ipc::{HookMsg, HostMsg, InviteBlock, Notice, SurfaceMsg, WinInput};
use peerparty_protocol::json::Json;

const CASES: usize = if cfg!(miri) { 64 } else { 1_500 };

/// Minimal deterministic SplitMix64 PRNG (zero external dependencies).
#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn range_usize(&mut self, max: usize) -> usize {
        if max == 0 {
            0
        } else {
            (self.next_u64() as usize) % max
        }
    }

    fn gen_ascii_str(&mut self, max_len: usize) -> String {
        let len = self.range_usize(max_len + 1);
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            let b = match self.range_usize(10) {
                0 => b'"',
                1 => b'\\',
                2 => b'\n',
                3 => b'\t',
                4 => b'\r',
                5 => (self.next_u32() % 0x20) as u8,
                _ => b' ' + (self.next_u32() % 95) as u8,
            };
            s.push(char::from(b));
        }
        s
    }

    fn gen_unicode_str(&mut self, max_len: usize) -> String {
        let len = self.range_usize(max_len + 1);
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            let c = match self.range_usize(12) {
                0 => '"',
                1 => '\\',
                2 => '\n',
                3 => '\r',
                4 => '\t',
                5 => char::from_u32(self.next_u32() % 0x20).unwrap_or(' '),
                6 => 'é',
                7 => '中',
                8 => '😀',
                _ => char::from(b' ' + (self.next_u32() % 95) as u8),
            };
            s.push(c);
        }
        s
    }

    fn gen_json(&mut self, depth: usize) -> Json {
        let tag = if depth == 0 {
            self.range_usize(6)
        } else {
            self.range_usize(8)
        };
        match tag {
            0 => Json::Null,
            1 => Json::Bool(self.next_bool()),
            2 => {
                let n = self.next_u64() as i64;
                if n < 0 {
                    Json::Int(n)
                } else {
                    Json::U64(n as u64)
                }
            }
            3 => Json::U64(self.next_u64()),
            4 => {
                let raw = (self.next_u64() as i64 % 100_000) as f64 / 37.5;
                Json::Num(raw)
            }
            5 => Json::Str(self.gen_unicode_str(24)),
            6 => {
                let len = self.range_usize(5);
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(self.gen_json(depth - 1));
                }
                Json::Arr(items)
            }
            _ => {
                let len = self.range_usize(5);
                let mut pairs = Vec::with_capacity(len);
                for i in 0..len {
                    let key = format!("k{i}_{}", self.gen_ascii_str(6));
                    pairs.push((key, self.gen_json(depth - 1)));
                }
                Json::Obj(pairs)
            }
        }
    }

    fn gen_invite_block(&mut self) -> InviteBlock {
        match self.range_usize(7) {
            0 => InviteBlock::Official(self.gen_string_vec(4)),
            1 => InviteBlock::OfficialServers,
            2 => InviteBlock::PhotonRoom(self.gen_unicode_str(16)),
            3 => InviteBlock::LayersOff(self.gen_string_vec(4)),
            4 => InviteBlock::Unsupported(self.gen_string_vec(4)),
            5 => InviteBlock::LearnFirst,
            _ => InviteBlock::HostFirst,
        }
    }

    fn gen_string_vec(&mut self, max_len: usize) -> Vec<String> {
        let n = self.range_usize(max_len + 1);
        (0..n).map(|_| self.gen_unicode_str(12)).collect()
    }

    fn gen_notice(&mut self) -> Notice {
        match self.range_usize(10) {
            0 => Notice::invite_sent(&self.gen_string_vec(4)),
            1 => Notice::cant_invite(self.gen_invite_block()),
            2 => Notice::nobody_to_invite(),
            3 => Notice::join_asked(self.gen_invite_block()),
            4 => Notice::already_together(&self.gen_unicode_str(16)),
            5 => Notice::cant_join(&self.gen_unicode_str(16)),
            6 => Notice::join_in_browser(&self.gen_unicode_str(16)),
            7 => Notice::no_code_to_paste(),
            8 => Notice::achievement(&self.gen_unicode_str(16)),
            _ => Notice::text(&self.gen_unicode_str(16), &self.gen_unicode_str(32)),
        }
    }

    fn gen_win_input(&mut self) -> WinInput {
        match self.range_usize(4) {
            0 => WinInput::MouseMove {
                x: self.next_u32() as i32,
                y: self.next_u32() as i32,
                buttons: self.next_u32(),
            },
            1 => WinInput::MouseButton {
                x: self.next_u32() as i32,
                y: self.next_u32() as i32,
                bit: 1u32 << (self.next_u32() % 5),
                down: self.next_bool(),
                buttons: self.next_u32(),
            },
            2 => WinInput::MouseWheel {
                x: self.next_u32() as i32,
                y: self.next_u32() as i32,
                delta: (self.next_u32() as i32) % 1200,
                buttons: self.next_u32(),
            },
            _ => WinInput::Key {
                vk: self.next_u32() as u8,
                down: self.next_bool(),
            },
        }
    }

    fn gen_host_msg(&mut self) -> HostMsg {
        let opt_str = |rng: &mut Rng| rng.next_bool().then(|| rng.gen_unicode_str(16));
        match self.range_usize(20) {
            0 => HostMsg::Invite { to: opt_str(self) },
            1 => HostMsg::Accept {
                id: self.next_u64(),
            },
            2 => HostMsg::Decline {
                id: self.next_u64(),
            },
            3 => HostMsg::Paste,
            4 => HostMsg::Copy {
                text: self.gen_unicode_str(24),
            },
            5 => HostMsg::Join {
                peer: self.gen_ascii_str(16),
            },
            6 => HostMsg::Block {
                peer: self.gen_ascii_str(16),
            },
            7 => HostMsg::Unblock {
                peer: self.gen_ascii_str(16),
            },
            8 => HostMsg::Mic {
                on: self.next_bool(),
            },
            9 => HostMsg::Mute {
                peer: self.gen_ascii_str(16),
                on: self.next_bool(),
            },
            10 => HostMsg::Set {
                key: self.gen_ascii_str(12),
                value: self.gen_unicode_str(20),
            },
            11 => HostMsg::Overlay {
                visible: self.next_bool(),
                why: opt_str(self),
                pads_held: self.next_bool(),
            },
            12 => HostMsg::PadsHeld {
                on: self.next_bool(),
            },
            13 => HostMsg::Hotkeys {
                vks: (0..self.range_usize(6)).map(|_| self.next_u32()).collect(),
            },
            14 => HostMsg::Note {
                text: self.gen_unicode_str(24),
            },
            15 => HostMsg::Frame {
                name: self.gen_ascii_str(24),
            },
            16 => HostMsg::InputShm {
                name: self.gen_ascii_str(24),
            },
            17 => HostMsg::Capture {
                enabled: self.next_bool(),
                ring: opt_str(self),
                event: opt_str(self),
                pace: opt_str(self),
                pixels: self.next_bool(),
            },
            18 => HostMsg::DevicesChanged,
            _ => HostMsg::WinInput(self.gen_win_input()),
        }
    }

    fn gen_hook_msg(&mut self) -> HookMsg {
        let opt_str = |rng: &mut Rng| rng.next_bool().then(|| rng.gen_unicode_str(16));
        match self.range_usize(11) {
            0 => HookMsg::Open {
                page: self.gen_ascii_str(12),
                peer: opt_str(self),
            },
            1 => HookMsg::Note(self.gen_notice()),
            2 => HookMsg::LocalSaves {
                service: self.gen_ascii_str(10),
                path: self.gen_unicode_str(24),
            },
            3 => HookMsg::Close,
            4 => HookMsg::CursorLock {
                on: self.next_bool(),
            },
            5 => HookMsg::CursorHide {
                hidden: self.next_bool(),
            },
            6 => HookMsg::CursorShape {
                handle: self.next_u64(),
            },
            7 => HookMsg::Log(self.gen_unicode_str(32)),
            8 => HookMsg::Viewport {
                width: self.next_u32(),
                height: self.next_u32(),
                hwnd: self.next_u64(),
                api: self.gen_ascii_str(8),
            },
            9 => {
                let width = (self.next_u32() % 3840) + 1;
                let height = (self.next_u32() % 2160) + 1;
                let generation = (self.next_u32() % 1000) + 1;
                let use_pixels = self.next_bool();
                let (textures, content, release, format, pixels, stride) = if use_pixels {
                    let fmts = [28u32, 29, 87, 88, 91, 93, 24, 10];
                    let fmt = fmts[self.range_usize(fmts.len())];
                    let bpp = bytes_per_pixel(fmt).unwrap_or(4);
                    let stride = width
                        .saturating_mul(bpp)
                        .saturating_add(self.next_u32() % 64);
                    (
                        Vec::new(),
                        0,
                        0,
                        fmt,
                        Some(format!("px_{}", self.next_u32())),
                        stride,
                    )
                } else {
                    let textures = (0..SLOTS).map(|_| self.next_u64() | 1).collect();
                    (
                        textures,
                        self.next_u64() | 1,
                        self.next_u64() | 1,
                        self.next_u32() % 120,
                        None,
                        0,
                    )
                };
                HookMsg::Surface(SurfaceMsg {
                    pid: self.next_u32(),
                    generation,
                    textures,
                    content,
                    release,
                    width,
                    height,
                    format,
                    api: self.gen_ascii_str(8),
                    color_space: self.next_u32() % 16,
                    pixels,
                    stride,
                })
            }
            _ => HookMsg::SurfaceCleared,
        }
    }
}

#[test]
fn json_parse_display_round_trip() {
    let seed = 0x51a0_0001_cafe_babe;
    let mut rng = Rng::new(seed);
    for case in 0..CASES {
        let value = rng.gen_json(4);
        let text = value.to_string();
        let parsed = Json::parse(&text);
        assert_eq!(
            parsed.as_ref(),
            Some(&value),
            "seed={seed:#x} case={case} text={text:?}"
        );
    }

    // Panic-freedom on arbitrary strings (including truncation and nesting).
    for case in 0..CASES {
        let raw = rng.gen_unicode_str(80);
        let _ = Json::parse(&raw);
        let depth = rng.range_usize(96);
        let nested = "[".repeat(depth) + "1" + &"]".repeat(depth);
        let parsed = Json::parse(&nested);
        if depth >= peerparty_protocol::json::MAX_DEPTH {
            assert_eq!(parsed, None, "seed={seed:#x} case={case} depth={depth}");
        }
    }
}

#[test]
fn hook_msg_and_host_msg_round_trip() {
    let seed = 0x51a0_0002_dead_beef;
    let mut rng = Rng::new(seed);
    for case in 0..CASES {
        let host = rng.gen_host_msg();
        let line = host.to_line();
        assert_eq!(
            HostMsg::from_line(&line).as_ref(),
            Some(&host),
            "seed={seed:#x} case={case} host={host:?} line={line:?}"
        );

        let hook = rng.gen_hook_msg();
        let line = hook.to_line();
        assert_eq!(
            HookMsg::from_line(&line).as_ref(),
            Some(&hook),
            "seed={seed:#x} case={case} hook={hook:?} line={line:?}"
        );
    }
}

#[test]
fn pane_projection_geometry_invariants() {
    let seed = 0x51a0_0003_1234_5678;
    let mut rng = Rng::new(seed);
    for case in 0..CASES {
        let dest_x = match rng.range_usize(8) {
            0 => i32::MAX - 5,
            1 => i32::MIN / 2,
            2 => -(rng.next_u32() as i32 % 4096),
            _ => (rng.next_u32() % 4096) as i32,
        };
        let dest_y = match rng.range_usize(8) {
            0 => i32::MAX - 5,
            1 => i32::MIN / 2,
            2 => -(rng.next_u32() as i32 % 4096),
            _ => (rng.next_u32() % 4096) as i32,
        };
        let dest_w = if rng.range_usize(20) == 0 {
            0
        } else {
            (rng.next_u32() % 8192) + 1
        };
        let dest_h = if rng.range_usize(20) == 0 {
            0
        } else {
            (rng.next_u32() % 8192) + 1
        };
        let u0 = (rng.next_u32() % 40) as f32 / 100.0;
        let v0 = (rng.next_u32() % 40) as f32 / 100.0;
        let u1 = (u0 + 0.05 + (rng.next_u32() % 55) as f32 / 100.0).min(1.0);
        let v1 = (v0 + 0.05 + (rng.next_u32() % 55) as f32 / 100.0).min(1.0);
        let rot = (rng.next_u32() % 4) as u8;
        let proj = PaneProjection {
            dest_x,
            dest_y,
            dest_w,
            dest_h,
            uv_bits: if rng.next_bool() {
                [0; 4]
            } else {
                PaneProjection::uv_to_bits([u0, v0, u1, v1])
            },
            compositor_hwnd: rng.next_u64(),
            flags: PaneProjection::rotation_flags(rot),
        };
        assert_eq!(proj.rotation(), rot, "seed={seed:#x} case={case}");

        let cw = if rng.range_usize(20) == 0 {
            0
        } else {
            (rng.next_u32() % 7680) + 1
        };
        let ch = if rng.range_usize(20) == 0 {
            0
        } else {
            (rng.next_u32() % 4320) + 1
        };
        let sx = (rng.next_u32() as i32) % 10_000;
        let sy = (rng.next_u32() as i32) % 10_000;
        let projected = proj.project_to_client(sx, sy, cw, ch);
        if dest_w == 0 || dest_h == 0 || cw == 0 || ch == 0 {
            assert_eq!(projected, None, "seed={seed:#x} case={case}");
        } else if let Some((gx, gy)) = projected {
            assert!(
                gx >= 0 && gx < cw as i32 && gy >= 0 && gy < ch as i32,
                "seed={seed:#x} case={case} gx={gx} gy={gy} cw={cw} ch={ch} proj={proj:?}"
            );
        }

        let gx = (rng.next_u32() as i32) % 10_000;
        let gy = (rng.next_u32() as i32) % 10_000;
        if let Some((ux, uy)) = proj.unproject_from_client(gx, gy, cw, ch) {
            assert!(
                ux >= dest_x && uy >= dest_y,
                "seed={seed:#x} case={case} ux={ux} uy={uy} proj={proj:?}"
            );
            let max_x = i64::from(dest_x) + i64::from(dest_w.saturating_sub(1));
            let max_y = i64::from(dest_y) + i64::from(dest_h.saturating_sub(1));
            if max_x <= i64::from(i32::MAX) {
                assert!(
                    ux <= max_x as i32,
                    "seed={seed:#x} case={case} ux={ux} max_x={max_x}"
                );
            }
            if max_y <= i64::from(i32::MAX) {
                assert!(
                    uy <= max_y as i32,
                    "seed={seed:#x} case={case} uy={uy} max_y={max_y}"
                );
            }
        }

        let norm = [
            (rng.next_u32() % 100) as f32 / 100.0,
            (rng.next_u32() % 100) as f32 / 100.0,
            (rng.next_u32() % 100) as f32 / 100.0,
            (rng.next_u32() % 100) as f32 / 100.0,
        ];
        if let Some([l, t, r, b]) = proj.project_clip_rect(norm) {
            let max_r = (i64::from(dest_x) + i64::from(dest_w)).min(i64::from(i32::MAX)) as i32;
            let max_b = (i64::from(dest_y) + i64::from(dest_h)).min(i64::from(i32::MAX)) as i32;
            assert!(
                dest_x <= l && l < r && r <= max_r && dest_y <= t && t < b && b <= max_b,
                "seed={seed:#x} case={case} clip={:?} max_r={max_r} max_b={max_b} proj={proj:?}",
                [l, t, r, b]
            );
        }
    }
}

#[test]
fn ring_perf_summary_pack_unpack_round_trip() {
    let seed = 0x51a0_0004_9876_5432;
    let mut rng = Rng::new(seed);
    assert_eq!(RingPerfSummary::unpack(0), None);
    for case in 0..CASES {
        let (avg_us, p99_us, max_us, jitter_us) = if rng.range_usize(10) == 0 {
            (
                rng.next_u32(),
                rng.next_u32(),
                rng.next_u32(),
                rng.next_u32(),
            )
        } else {
            let a = (rng.next_u32() % 500_000) + 100;
            let p = a + (rng.next_u32() % 500_000);
            let m = p + (rng.next_u32() % 500_000);
            let j = rng.next_u32() % 200_000;
            (a, p, m, j)
        };
        let packed = RingPerfSummary::pack_us(avg_us, p99_us, max_us, jitter_us);
        assert_ne!(packed, 0, "seed={seed:#x} case={case}");
        let unpacked = RingPerfSummary::unpack(packed);
        let Some(u) = unpacked else {
            panic!("seed={seed:#x} case={case} failed to unpack {packed:#x}");
        };
        assert!(
            u.avg_ms >= 0.09 && u.p99_ms + 1e-4 >= u.avg_ms && u.max_ms + 1e-4 >= u.p99_ms,
            "seed={seed:#x} case={case} avg_us={avg_us} p99_us={p99_us} max_us={max_us} u={u:?}"
        );
        if avg_us <= 6_553_500
            && p99_us <= 6_553_500
            && max_us <= 6_553_500
            && jitter_us <= 6_553_500
        {
            let expected_avg = ((avg_us + 50) / 100).max(1) as f32 * 0.1;
            let expected_jit = ((jitter_us + 50) / 100) as f32 * 0.1;
            assert!(
                (u.avg_ms - expected_avg).abs() < 1e-3,
                "seed={seed:#x} case={case} got={} want={expected_avg}",
                u.avg_ms
            );
            assert!(
                (u.jitter_ms - expected_jit).abs() < 1e-3,
                "seed={seed:#x} case={case} got={} want={expected_jit}",
                u.jitter_ms
            );
        }
    }
}

#[test]
fn frame_ring_math_and_state_invariants() {
    let seed = 0x51a0_0005_abcd_ef01;
    let mut rng = Rng::new(seed);
    for case in 0..CASES {
        let stride = rng.next_u32();
        let height = rng.next_u32();
        let sb = slot_bytes(stride, height);
        let ps = pixels_size(stride, height);
        if stride == 0 || height == 0 {
            assert_eq!(sb, None, "seed={seed:#x} case={case}");
            assert_eq!(ps, None, "seed={seed:#x} case={case}");
        } else if let Some(b) = sb {
            assert_eq!(b % 4096, 0, "seed={seed:#x} case={case} sb={b}");
            assert!(
                u64::try_from(b).unwrap() >= u64::from(stride) * u64::from(height),
                "seed={seed:#x} case={case}"
            );
            if let Some(p) = ps {
                assert_eq!(p, b * SLOTS, "seed={seed:#x} case={case}");
                assert_eq!(p % 4096, 0, "seed={seed:#x} case={case}");
            }
        }
        let fmt = rng.next_u32() % 130;
        let bpp = bytes_per_pixel(fmt);
        let expected = match fmt {
            28 | 29 | 87 | 88 | 91 | 93 | 24 => Some(4),
            10 => Some(8),
            _ => None,
        };
        assert_eq!(bpp, expected, "seed={seed:#x} case={case} fmt={fmt}");
    }

    // Ring header publish/take/pick/release safety invariants.
    let mut raw = [0u64; peerparty_protocol::frame_ring::BLOCK_SIZE / 8];
    let len = peerparty_protocol::frame_ring::BLOCK_SIZE;
    // SAFETY: `raw` is 8-byte aligned, zero-initialized, mutable, and `BLOCK_SIZE` bytes long.
    let hdr = unsafe { RingHeader::from_raw(raw.as_mut_ptr().cast::<u8>(), len).unwrap() };
    hdr.init();
    assert!(hdr.valid());
    let mut fence = 1u64;
    let mut last_seq: Option<u32> = None;
    let mut active_gen = 1u32;
    let mut sampling: Option<(u32, usize)> = None;
    let mut newest_pub: Option<(u32, usize)> = None;
    for step in 0..CASES {
        match rng.range_usize(4) {
            0 => {
                if let Some(s) = hdr.pick(active_gen, |v| v <= fence) {
                    assert!(s < SLOTS, "seed={seed:#x} step={step}");
                    if let Some((sg, ss)) = sampling
                        && sg == active_gen
                    {
                        assert_ne!(s, ss, "seed={seed:#x} step={step} picked reading slot");
                    }
                    if let Some((ng, ns)) = newest_pub
                        && ng == active_gen
                    {
                        assert_ne!(s, ns, "seed={seed:#x} step={step} picked newest slot");
                    }
                    let seq = hdr.publish(active_gen, s, 0);
                    assert!(seq < (1 << 24), "seed={seed:#x} step={step}");
                    if let Some(prev) = last_seq {
                        assert_eq!(seq, prev.wrapping_add(1) & 0xff_ffff);
                    }
                    last_seq = Some(seq);
                    newest_pub = Some((active_gen, s));
                }
            }
            1 => {
                if let Some(p) = hdr.take(active_gen) {
                    assert_eq!(p.generation, active_gen);
                    assert!(p.slot < SLOTS);
                    sampling = Some((active_gen, p.slot));
                }
            }
            2 => {
                if let Some((sg, ss)) = sampling {
                    fence += 1;
                    hdr.release(sg, ss, fence);
                }
            }
            _ => {
                if rng.range_usize(16) == 0 {
                    active_gen = active_gen.wrapping_add(1).max(1);
                    hdr.stop_reading();
                    sampling = None;
                }
            }
        }
    }
}

#[test]
fn transport_endpoint_and_backing_round_trip_and_panic_freedom() {
    use peerparty_protocol::transport::{
        IpcEndpoint, ShmBacking, ct_eq, host_pid, token_from_bytes, valid_token,
    };
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    let seed = 0x51a0_0006_f00d_cafe;
    let mut rng = Rng::new(seed);
    for case in 0..CASES {
        let tok_bytes_len = 16 + rng.range_usize(49); // 32..=128 hex chars
        let raw_tok: Vec<u8> = (0..tok_bytes_len).map(|_| rng.next_u32() as u8).collect();
        let token = token_from_bytes(&raw_tok);
        assert!(valid_token(&token), "seed={seed:#x} case={case}");
        assert!(ct_eq(token.as_bytes(), token.as_bytes()));

        let port = (rng.next_u32() % 65535 + 1) as u16;
        let addr = if rng.next_bool() {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
        } else {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port)
        };
        let ep = IpcEndpoint::TcpToken { addr, token };
        let env = ep.to_env_string();
        assert_eq!(
            IpcEndpoint::parse(&env).as_ref(),
            Some(&ep),
            "seed={seed:#x} case={case} env={env:?}"
        );

        let pid = (rng.next_u32() % 1_000_000) + 1;
        let pipe = peerparty_protocol::transport::pipe_name(pid, &raw_tok[..8]);
        assert_eq!(host_pid(&pipe), Some(pid), "seed={seed:#x} case={case}");
        let pipe_ep = IpcEndpoint::WinPipe { name: pipe.clone() };
        assert_eq!(
            IpcEndpoint::parse(&pipe_ep.to_env_string()).as_ref(),
            Some(&pipe_ep),
            "seed={seed:#x} case={case}"
        );

        let backing = if rng.next_bool() {
            ShmBacking::WinMapping {
                name: peerparty_protocol::transport::frame_mapping_name(pid, &raw_tok[..8]),
            }
        } else {
            ShmBacking::FileMmap {
                path: format!("/run/user/1000/peerparty/f-{pid}-{}.bin", rng.next_u32()),
            }
        };
        let back_env = backing.to_env_string();
        assert_eq!(
            ShmBacking::parse(&back_env).as_ref(),
            Some(&backing),
            "seed={seed:#x} case={case} back_env={back_env:?}"
        );

        // Arbitrary, truncated, and malformed strings must never panic.
        let junk = rng.gen_unicode_str(160);
        let _ = IpcEndpoint::parse(&junk);
        let _ = ShmBacking::parse(&junk);
        let _ = host_pid(&junk);
        let _ = valid_token(&junk);
        if !env.is_empty() {
            let cut = rng.range_usize(env.len());
            if let Some(prefix) = env.get(..cut) {
                let _ = IpcEndpoint::parse(prefix);
            }
        }
    }
}

#[test]
fn ipc_notice_and_messages_never_panic_on_malformed_lines() {
    let seed = 0x51a0_0007_beef_1234;
    let mut rng = Rng::new(seed);
    for case in 0..CASES {
        let notice = rng.gen_notice();
        let json = notice.to_json();
        let decoded = Notice::from_json(&json);
        assert_eq!(
            decoded.code, notice.code,
            "seed={seed:#x} case={case} json={json}"
        );

        // Truncated valid HookMsg/HostMsg lines never panic.
        let hook_line = rng.gen_hook_msg().to_line();
        if !hook_line.is_empty() {
            let cut = rng.range_usize(hook_line.len());
            if let Some(prefix) = hook_line.get(..cut) {
                let _ = HookMsg::from_line(prefix);
            }
        }
        let host_line = rng.gen_host_msg().to_line();
        if !host_line.is_empty() {
            let cut = rng.range_usize(host_line.len());
            if let Some(prefix) = host_line.get(..cut) {
                let _ = HostMsg::from_line(prefix);
            }
        }

        // Arbitrary strings never panic.
        let raw = rng.gen_unicode_str(120);
        let _ = HookMsg::from_line(&raw);
        let _ = HostMsg::from_line(&raw);
        let _ = InviteBlock::from_json(&rng.gen_json(3));
        let _ = Notice::from_json(&rng.gen_json(3));
    }
}
