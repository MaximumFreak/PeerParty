//! `peerparty_protocol` wire codecs.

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

fn proptest_config() -> ProptestConfig {
    #[cfg(miri)]
    {
        ProptestConfig {
            cases: 16,
            failure_persistence: None,
            ..ProptestConfig::default()
        }
    }
    #[cfg(not(miri))]
    {
        ProptestConfig::with_cases(256)
    }
}

proptest! {
    #![proptest_config(proptest_config())]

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
}
