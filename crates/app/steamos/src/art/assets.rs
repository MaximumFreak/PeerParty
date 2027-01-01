//! Per-asset renderers for SteamOS Library poster, wide tile, hero banner, and logo.

use super::sdf::{
    Canvas, EmblemStyle, draw_accent_bar, draw_backdrop, draw_border, draw_emblem, draw_split_cards,
};
use super::text::{TextStyle, draw_text, wordmark_color};
use super::{CAPSULE_SIZE, HERO_SIZE, LOGO_SIZE, WIDE_SIZE};

/// Renders the vertical SteamOS Library poster (600x900 RGBA).
pub fn render_capsule() -> Vec<u8> {
    let (w, h) = CAPSULE_SIZE;
    let mut buf = vec![0u8; (w * h * 4) as usize];
    draw_backdrop(&mut buf, w, h, w as f32 * 0.5, h as f32 * 0.37);
    draw_split_cards(&mut buf, w, h, w as f32 * 0.5, h as f32 * 0.37, 470.0);
    let mut canvas = Canvas {
        buf: &mut buf,
        w,
        h,
    };
    draw_emblem(
        &mut canvas,
        EmblemStyle {
            cx: w as f32 * 0.5,
            cy: h as f32 * 0.37,
            size: 300.0,
            opacity: 1.0,
            ring_boost: 1.0,
        },
    );
    draw_text(
        &mut canvas,
        "PEERPARTY",
        TextStyle {
            cx: w as f32 * 0.5,
            cy: 678.0,
            height: 68.0,
            stroke_ratio: 0.095,
            tracking: 7.0,
            shadow: true,
        },
        wordmark_color,
    );
    draw_accent_bar(canvas.buf, w, h, w as f32 * 0.5, 738.0, 130.0, 2.5);
    draw_text(
        &mut canvas,
        "CO-OP · SPLIT SCREEN · LAN",
        TextStyle {
            cx: w as f32 * 0.5,
            cy: 782.0,
            height: 20.0,
            stroke_ratio: 0.085,
            tracking: 5.5,
            shadow: false,
        },
        |_, _, _| [184.0, 198.0, 232.0],
    );
    draw_border(&mut buf, w, h);
    buf
}

/// Renders the wide SteamOS Home recent-play capsule (920x430 RGBA).
pub fn render_wide() -> Vec<u8> {
    let (w, h) = WIDE_SIZE;
    let mut buf = vec![0u8; (w * h * 4) as usize];
    draw_backdrop(&mut buf, w, h, 240.0, h as f32 * 0.5);
    draw_split_cards(&mut buf, w, h, 240.0, h as f32 * 0.5, 310.0);
    let mut canvas = Canvas {
        buf: &mut buf,
        w,
        h,
    };
    draw_emblem(
        &mut canvas,
        EmblemStyle {
            cx: 240.0,
            cy: h as f32 * 0.5,
            size: 225.0,
            opacity: 1.0,
            ring_boost: 1.0,
        },
    );
    draw_text(
        &mut canvas,
        "PEERPARTY",
        TextStyle {
            cx: 625.0,
            cy: 182.0,
            height: 64.0,
            stroke_ratio: 0.095,
            tracking: 6.5,
            shadow: true,
        },
        wordmark_color,
    );
    draw_accent_bar(canvas.buf, w, h, 625.0, 238.0, 140.0, 2.5);
    draw_text(
        &mut canvas,
        "CO-OP · SPLIT SCREEN · LAN",
        TextStyle {
            cx: 625.0,
            cy: 278.0,
            height: 19.0,
            stroke_ratio: 0.085,
            tracking: 5.0,
            shadow: false,
        },
        |_, _, _| [184.0, 198.0, 232.0],
    );
    draw_border(&mut buf, w, h);
    buf
}

/// Renders the widescreen SteamOS detail-page hero banner (1920x620 RGBA).
pub fn render_hero() -> Vec<u8> {
    let (w, h) = HERO_SIZE;
    let mut buf = vec![0u8; (w * h * 4) as usize];
    draw_backdrop(&mut buf, w, h, w as f32 * 0.72, h as f32 * 0.48);
    draw_split_cards(&mut buf, w, h, w as f32 * 0.72, h as f32 * 0.48, 520.0);
    let mut canvas = Canvas {
        buf: &mut buf,
        w,
        h,
    };
    draw_emblem(
        &mut canvas,
        EmblemStyle {
            cx: w as f32 * 0.72,
            cy: h as f32 * 0.48,
            size: 340.0,
            opacity: 0.42,
            ring_boost: 1.0,
        },
    );
    buf
}

/// Renders the transparent SteamOS detail-page logo (800x240 RGBA).
pub fn render_logo() -> Vec<u8> {
    let (w, h) = LOGO_SIZE;
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas {
        buf: &mut buf,
        w,
        h,
    };
    draw_emblem(
        &mut canvas,
        EmblemStyle {
            cx: 128.0,
            cy: h as f32 * 0.5,
            size: 168.0,
            opacity: 1.0,
            ring_boost: 1.45,
        },
    );
    draw_text(
        &mut canvas,
        "PEERPARTY",
        TextStyle {
            cx: 495.0,
            cy: 102.0,
            height: 68.0,
            stroke_ratio: 0.095,
            tracking: 6.5,
            shadow: true,
        },
        wordmark_color,
    );
    draw_accent_bar(canvas.buf, w, h, 495.0, 156.0, 130.0, 2.5);
    draw_text(
        &mut canvas,
        "CO-OP · SPLIT SCREEN · LAN",
        TextStyle {
            cx: 495.0,
            cy: 192.0,
            height: 18.0,
            stroke_ratio: 0.085,
            tracking: 4.5,
            shadow: true,
        },
        |_, _, _| [218.0, 228.0, 250.0],
    );
    buf
}
