//! Property-based (`proptest`) round-trip and malformed-input invariants for
//! `peerparty_protocol` wire codecs.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use peerparty_protocol::frame_ring::{RingPerfSummary, SLOTS, pixels_size, slot_bytes};
use peerparty_protocol::input_shm::PaneProjection;
use peerparty_protocol::ipc::{HookMsg, HostMsg, InviteBlock, Notice, SurfaceMsg, WinInput};
use peerparty_protocol::json::{Json, MAX_DEPTH};
use peerparty_protocol::session::{NormRect, PaneFit, PaneRect, PaneSlot, VirtualAspect};
use peerparty_protocol::transport::{IpcEndpoint, ShmBacking, token_from_bytes, valid_token};
use proptest::prelude::*;

fn arb_json(depth: u32) -> impl Strategy<Value = Json> {
    let leaf = prop_oneof![
        Just(Json::Null),
        any::<bool>().prop_map(Json::Bool),
        any::<i64>().prop_map(|n| if n < 0 {
            Json::Int(n)
        } else {
            Json::U64(n as u64)
        }),
        any::<u64>().prop_map(Json::U64),
        ".{0,24}".prop_map(Json::Str),
    ];
    leaf.prop_recursive(depth, 32, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..=4).prop_map(Json::Arr),
            prop::collection::vec(("[a-z0-9_]{1,8}", inner), 0..=4).prop_map(Json::Obj),
        ]
    })
}

fn arb_pane_fit() -> impl Strategy<Value = PaneFit> {
    prop_oneof![
        Just(PaneFit::Fit),
        Just(PaneFit::Fill),
        Just(PaneFit::Stretch),
    ]
}

fn arb_aspect() -> impl Strategy<Value = VirtualAspect> {
    prop_oneof![
        Just(VirtualAspect::MatchPane),
        (1u16..=64, 1u16..=64).prop_map(|(num, den)| VirtualAspect::Ratio { num, den }),
    ]
}

fn arb_norm_rect() -> impl Strategy<Value = NormRect> {
    (
        0u16..=10_000,
        0u16..=10_000,
        1_000u16..=10_000,
        1_000u16..=10_000,
    )
        .prop_map(|(x, y, w, h)| NormRect::clamped(x, y, w, h))
}

fn arb_pane_slot() -> impl Strategy<Value = PaneSlot> {
    (
        arb_norm_rect(),
        arb_pane_fit(),
        arb_aspect(),
        any::<u8>(),
        any::<bool>(),
        0u8..=8,
        0u8..=3,
    )
        .prop_map(
            |(rect, fit, aspect, z, keep_picture, monitor, rotation)| PaneSlot {
                rect,
                fit,
                aspect,
                z,
                keep_picture,
                monitor,
                rotation,
            },
        )
}

fn arb_win_input() -> impl Strategy<Value = WinInput> {
    prop_oneof![
        (any::<i32>(), any::<i32>(), any::<u32>())
            .prop_map(|(x, y, buttons)| { WinInput::MouseMove { x, y, buttons } }),
        (
            any::<i32>(),
            any::<i32>(),
            (0u32..5).prop_map(|b| 1u32 << b),
            any::<bool>(),
            any::<u32>()
        )
            .prop_map(|(x, y, bit, down, buttons)| WinInput::MouseButton {
                x,
                y,
                bit,
                down,
                buttons,
            }),
        (any::<i32>(), any::<i32>(), -1200i32..=1200, any::<u32>()).prop_map(
            |(x, y, delta, buttons)| WinInput::MouseWheel {
                x,
                y,
                delta,
                buttons,
            }
        ),
        (any::<u8>(), any::<bool>()).prop_map(|(vk, down)| WinInput::Key { vk, down }),
    ]
}

fn arb_host_msg() -> impl Strategy<Value = HostMsg> {
    prop_oneof![
        prop::option::of(".{0,16}").prop_map(|to| HostMsg::Invite { to }),
        any::<u64>().prop_map(|id| HostMsg::Accept { id }),
        any::<u64>().prop_map(|id| HostMsg::Decline { id }),
        Just(HostMsg::Paste),
        ".{0,24}".prop_map(|text| HostMsg::Copy { text }),
        "[a-zA-Z0-9_-]{0,16}".prop_map(|peer| HostMsg::Join { peer }),
        any::<bool>().prop_map(|on| HostMsg::Mic { on }),
        ("[a-zA-Z0-9_-]{0,12}", ".{0,20}").prop_map(|(key, value)| HostMsg::Set { key, value }),
        (any::<bool>(), prop::option::of(".{0,12}"), any::<bool>()).prop_map(
            |(visible, why, pads_held)| HostMsg::Overlay {
                visible,
                why,
                pads_held,
            }
        ),
        prop::collection::vec(any::<u32>(), 0..=6).prop_map(|vks| HostMsg::Hotkeys { vks }),
        (
            any::<bool>(),
            prop::option::of("[a-zA-Z0-9_]{1,12}"),
            prop::option::of("[a-zA-Z0-9_]{1,12}"),
            prop::option::of("[a-zA-Z0-9_]{1,12}"),
            any::<bool>(),
        )
            .prop_map(|(enabled, ring, event, pace, pixels)| HostMsg::Capture {
                enabled,
                ring,
                event,
                pace,
                pixels,
            }),
        Just(HostMsg::DevicesChanged),
        arb_win_input().prop_map(HostMsg::WinInput),
    ]
}

fn arb_hook_msg() -> impl Strategy<Value = HookMsg> {
    prop_oneof![
        ("[a-z]{0,12}", prop::option::of(".{0,12}"))
            .prop_map(|(page, peer)| HookMsg::Open { page, peer }),
        (".{0,12}", ".{0,24}").prop_map(|(k, v)| HookMsg::Note(Notice::text(&k, &v))),
        Just(HookMsg::Close),
        any::<bool>().prop_map(|on| HookMsg::CursorLock { on }),
        any::<bool>().prop_map(|hidden| HookMsg::CursorHide { hidden }),
        any::<u64>().prop_map(|handle| HookMsg::CursorShape { handle }),
        ".{0,32}".prop_map(HookMsg::Log),
        (any::<u32>(), any::<u32>(), any::<u64>(), "[a-z0-9]{0,8}").prop_map(
            |(width, height, hwnd, api)| HookMsg::Viewport {
                width,
                height,
                hwnd,
                api,
            }
        ),
        (
            any::<u32>(),
            1u32..=10_000,
            1u32..=3840,
            1u32..=2160,
            prop::collection::vec(1u64..=u64::MAX, SLOTS..=SLOTS),
            1u64..=u64::MAX,
            1u64..=u64::MAX,
        )
            .prop_map(
                |(pid, generation, width, height, textures, content, release)| {
                    HookMsg::Surface(SurfaceMsg {
                        pid,
                        generation,
                        textures,
                        content,
                        release,
                        width,
                        height,
                        format: 87,
                        api: "d3d11".into(),
                        color_space: 0,
                        pixels: None,
                        stride: 0,
                    })
                }
            ),
        Just(HookMsg::SurfaceCleared),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(if cfg!(miri) { 16 } else { 256 }))]

    #[test]
    fn json_round_trip_and_depth_guard(v in arb_json(3), depth in 0usize..96) {
        let encoded = v.to_string();
        prop_assert_eq!(Json::parse(&encoded), Some(v));

        let nested = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
        let parsed = Json::parse(&nested);
        if depth >= MAX_DEPTH {
            prop_assert_eq!(parsed, None);
        }
    }

    #[test]
    fn json_never_panics_on_arbitrary_input(raw in "\\PC{0,96}") {
        let _ = Json::parse(&raw);
    }

    #[test]
    fn host_and_hook_ipc_round_trip(host in arb_host_msg(), hook in arb_hook_msg()) {
        let host_line = host.to_line();
        prop_assert_eq!(HostMsg::from_line(&host_line), Some(host));

        let hook_line = hook.to_line();
        prop_assert_eq!(HookMsg::from_line(&hook_line), Some(hook));
    }

    #[test]
    fn ipc_never_panics_on_malformed_lines(raw in "\\PC{0,128}") {
        let _ = HostMsg::from_line(&raw);
        let _ = HookMsg::from_line(&raw);
        if let Some(doc) = Json::parse(&raw) {
            let _ = InviteBlock::from_json(&doc);
            let _ = Notice::from_json(&doc);
        }
    }

    #[test]
    fn pane_rect_and_slot_round_trip(
        x in any::<i32>(),
        y in any::<i32>(),
        width in any::<u32>(),
        height in any::<u32>(),
        slot in arb_pane_slot(),
    ) {
        let rect = PaneRect { x, y, width, height };
        prop_assert_eq!(PaneRect::from_json(&rect.to_json()), Some(rect));

        let wire = slot.encode();
        prop_assert_eq!(PaneSlot::decode(&wire), Some(slot));
        prop_assert_eq!(PaneSlot::from_json(&slot.to_json()), Some(slot));
    }

    #[test]
    fn pane_slot_decode_never_panics(raw in "\\PC{0,64}") {
        let _ = PaneSlot::decode(&raw);
    }

    #[test]
    fn ring_perf_summary_invariants(
        avg_us in any::<u32>(),
        p99_us in any::<u32>(),
        max_us in any::<u32>(),
        jitter_us in any::<u32>(),
    ) {
        let packed = RingPerfSummary::pack_us(avg_us, p99_us, max_us, jitter_us);
        prop_assert_ne!(packed, 0);
        let unpacked = RingPerfSummary::unpack(packed);
        prop_assert!(unpacked.is_some());
        if let Some(s) = unpacked {
            prop_assert!(s.avg_ms >= 0.09);
            prop_assert!(s.p99_ms + 1e-4 >= s.avg_ms);
            prop_assert!(s.max_ms + 1e-4 >= s.p99_ms);
        }
    }

    #[test]
    fn slot_bytes_and_pixels_size_are_page_aligned(stride in any::<u32>(), height in any::<u32>()) {
        let sb = slot_bytes(stride, height);
        let ps = pixels_size(stride, height);
        if stride == 0 || height == 0 {
            prop_assert_eq!(sb, None);
            prop_assert_eq!(ps, None);
        } else if let Some(b) = sb {
            prop_assert_eq!(b % 4096, 0);
            prop_assert!((b as u64) >= u64::from(stride) * u64::from(height));
            if let Some(p) = ps {
                prop_assert_eq!(p, b * SLOTS);
                prop_assert_eq!(p % 4096, 0);
            }
        }
    }

    #[test]
    fn pane_projection_invariants(
        dest_x in -4096i32..=4096,
        dest_y in -4096i32..=4096,
        dest_w in 0u32..=4096,
        dest_h in 0u32..=4096,
        rot in 0u8..=3,
        sx in -1000i32..=5000,
        sy in -1000i32..=5000,
        cw in 0u32..=3840,
        ch in 0u32..=2160,
    ) {
        let proj = PaneProjection {
            dest_x,
            dest_y,
            dest_w,
            dest_h,
            uv_bits: PaneProjection::uv_to_bits([0.0, 0.0, 1.0, 1.0]),
            compositor_hwnd: 1,
            flags: PaneProjection::rotation_flags(rot),
        };
        prop_assert_eq!(proj.rotation(), rot);
        let out = proj.project_to_client(sx, sy, cw, ch);
        if dest_w == 0 || dest_h == 0 || cw == 0 || ch == 0 {
            prop_assert_eq!(out, None);
        } else if let Some((gx, gy)) = out {
            prop_assert!(gx >= 0 && gx < cw as i32);
            prop_assert!(gy >= 0 && gy < ch as i32);
        }
    }

    #[test]
    fn transport_endpoint_and_backing_round_trip(
        tok_bytes in prop::collection::vec(any::<u8>(), 16..=64),
        port in 1u16..=65535,
        use_v6 in any::<bool>(),
        pid in 1u32..=1_000_000,
    ) {
        let token = token_from_bytes(&tok_bytes);
        prop_assert!(valid_token(&token));
        let addr = if use_v6 {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port)
        } else {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
        };
        let ep = IpcEndpoint::TcpToken { addr, token };
        prop_assert_eq!(IpcEndpoint::parse(&ep.to_env_string()), Some(ep));

        let backing = ShmBacking::FileMmap {
            path: format!("/run/user/1000/peerparty/f-{pid}.bin"),
        };
        prop_assert_eq!(ShmBacking::parse(&backing.to_env_string()), Some(backing));
    }
}
