//! `peerparty_protocol` wire codecs.

use peerparty_protocol::input_shm::PaneProjection;
use peerparty_protocol::session::{NormRect, PaneFit, PaneRect, PaneSlot, VirtualAspect};
use proptest::prelude::*;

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

proptest! {
    #![proptest_config(ProptestConfig::with_cases(if cfg!(miri) { 16 } else { 256 }))]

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
}
