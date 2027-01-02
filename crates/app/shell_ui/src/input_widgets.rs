//! Shared input-device UI helpers used by both the in-game `Inputs` tab (`inputs.rs`)
//! and the desktop/embedded Input Stage modal (`desktop/input_stage/`).

use eframe::egui::{self, Color32, Rect, RichText, Sense, pos2, vec2};

use peerparty_input::input_hub::{KbmDeviceInfo, KbmKind};
use peerparty_input::pad::{DeviceInfo, DevicePin};
use peerparty_input::stage::StageDevice;
use peerparty_layout::PLAYER_COLORS;
use peerparty_rt::t;
use peerparty_ui_kit::fx;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::input_stage::{
    DeviceCardFrame, draw_drag_grip, paint_device_card_frame, paint_owner_badge,
    paint_truncated_text,
};
use peerparty_ui_kit::theme::{self, ACCENT_HI, GOOD, TEXT, TEXT2, TEXT3};

/// Returns the player accent color for `index`, wrapping cleanly over `PLAYER_COLORS`.
pub(crate) fn player_color(index: usize) -> Color32 {
    PLAYER_COLORS
        .get(index % PLAYER_COLORS.len())
        .copied()
        .unwrap_or(ACCENT_HI)
}

/// Converts a live keyboard or mouse `KbmDeviceInfo` into a `StageDevice`.
pub(crate) fn stage_device_for_kbm(dev: &KbmDeviceInfo) -> StageDevice {
    match dev.kind {
        KbmKind::Keyboard => StageDevice::Keyboard {
            key: dev.key,
            label: dev.label.clone(),
        },
        KbmKind::Mouse => StageDevice::Mouse {
            key: dev.key,
            label: dev.label.clone(),
        },
    }
}

/// Converts a live controller `DeviceInfo` into a `StageDevice` when its ID parses as a `DevicePin`.
pub(crate) fn stage_device_for_pad(dev: &DeviceInfo) -> Option<StageDevice> {
    let pin = DevicePin::parse(&dev.id)?;
    Some(StageDevice::Pad {
        pin,
        token: dev.id.clone(),
        label: dev.label.clone(),
    })
}

/// Returns the `(Icon, localized section title)` pair for a keyboard or mouse section.
pub(crate) fn kbm_section_meta(kind: KbmKind) -> (Icon, &'static str) {
    match kind {
        KbmKind::Keyboard => (Icon::Keyboard, t!("input_stage.sec_keyboards")),
        KbmKind::Mouse => (Icon::Mouse, t!("input_stage.sec_mice")),
    }
}

/// Formats the hover tooltip for a hardware device card.
pub(crate) fn device_card_tooltip(label: &str, badge: &str) -> String {
    if badge.is_empty() {
        label.to_string()
    } else {
        format!("{label}\n{badge}")
    }
}

fn draw_uppercase_header(ui: &mut egui::Ui, label: &str) {
    if label.is_ascii() {
        let mut buf = [0u8; 64];
        if let Some(dst) = buf.get_mut(..label.len()) {
            dst.copy_from_slice(label.as_bytes());
            dst.make_ascii_uppercase();
            if let Ok(s) = std::str::from_utf8(dst) {
                ui.label(RichText::new(s).font(theme::strong(10.5)).color(TEXT3));
                return;
            }
        }
    }
    ui.label(
        RichText::new(label.to_uppercase())
            .font(theme::strong(10.5))
            .color(TEXT3),
    );
}

/// Draws a compact uppercase section header with optional leading icon and count pill.
pub(crate) fn draw_device_section_header(
    ui: &mut egui::Ui,
    icon: Option<Icon>,
    label: &str,
    count: Option<usize>,
) {
    if icon.is_none() && count.is_none() {
        draw_uppercase_header(ui, label);
        ui.add_space(3.0);
        return;
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if let Some(ic) = icon {
            let (ir, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
            ic.paint(ui.painter(), ir.center(), 12.5, TEXT3);
        }
        draw_uppercase_header(ui, label);
        if let Some(n) = count {
            let ppp_bits = ui.ctx().pixels_per_point().to_bits();
            let font_gen = theme::font_gen();
            let cache_id = egui::Id::unique("input-section-count-galleys");
            type CountCache = (
                u32,
                u64,
                std::collections::HashMap<usize, std::sync::Arc<egui::Galley>>,
            );
            let gal = match ui.ctx().data_mut(|d| {
                let c = d.get_temp_mut_or_insert_with::<CountCache>(cache_id, || {
                    (ppp_bits, font_gen, std::collections::HashMap::new())
                });
                if c.0 != ppp_bits || c.1 != font_gen {
                    c.0 = ppp_bits;
                    c.1 = font_gen;
                    c.2.clear();
                }
                c.2.get(&n).cloned()
            }) {
                Some(g) => g,
                None => {
                    let g = ui.painter().layout_no_wrap(
                        format!("{n}"),
                        theme::strong(9.5),
                        Color32::PLACEHOLDER,
                    );
                    let saved = std::sync::Arc::clone(&g);
                    ui.ctx().data_mut(|d| {
                        let c = d.get_temp_mut_or_insert_with::<CountCache>(cache_id, || {
                            (ppp_bits, font_gen, std::collections::HashMap::new())
                        });
                        if c.2.len() >= 64 {
                            c.2.clear();
                        }
                        c.2.insert(n, saved);
                    });
                    g
                }
            };
            let (br, _) = ui.allocate_exact_size(vec2(gal.size().x + 8.0, 15.0), Sense::hover());
            ui.painter()
                .rect_filled(br, 4.0, Color32::from_white_alpha(12));
            ui.painter()
                .galley(br.center() - gal.size() * 0.5, gal, TEXT2);
        }
    });
    ui.add_space(4.0);
}

/// Visual parameters for painting a shared hardware device card body (frame, optional
/// 6-dot drag grip, device icon + active indicator, owner badge, hardware name, and
/// activity sub-row clipped ahead of the quick-assign `P1..PN` pills).
pub(crate) struct DeviceCardBody<'a> {
    pub icon: Icon,
    pub label: &'a str,
    pub sub_text: &'a str,
    pub active: bool,
    pub owner: Option<(usize, Option<usize>)>,
    pub selected: bool,
    pub dimmed: bool,
    pub hot: f32,
    pub pills_left: f32,
    pub show_grip: bool,
    pub pulse_active_dot: bool,
    pub active_border_w: f32,
}

/// Paints the shared device card visual body inside `rect`.
pub(crate) fn paint_device_card_body(ui: &egui::Ui, rect: Rect, body: &DeviceCardBody<'_>) {
    let p = ui.painter();
    paint_device_card_frame(
        p,
        rect,
        DeviceCardFrame {
            active: body.active,
            selected: body.selected,
            dimmed: body.dimmed,
            hot: body.hot,
            active_border_w: body.active_border_w,
        },
    );

    let (icon_x, icon_y, dot_x, text_left, sub_top_off, sub_bot_off) = if body.show_grip {
        let grip_col = theme::mix(TEXT3.gamma_multiply(0.55), TEXT, body.hot);
        draw_drag_grip(p, pos2(rect.left() + 10.0, rect.center().y), grip_col);
        (28.0, 17.0, 36.0, 44.0, 22.0, 4.0)
    } else {
        (18.0, 16.0, 26.0, 34.0, 21.0, 3.0)
    };

    body.icon.paint(
        p,
        pos2(rect.left() + icon_x, rect.top() + icon_y),
        14.0,
        if body.active {
            GOOD
        } else if body.selected {
            ACCENT_HI
        } else {
            TEXT2
        },
    );
    if body.active {
        let radius = if body.pulse_active_dot {
            let pulse =
                ((ui.ctx().input(|i| i.time) * 7.0).sin() as f32 * 0.25 + 0.75).clamp(0.45, 1.0);
            3.2 * pulse
        } else {
            3.0
        };
        fx::dot(
            p,
            pos2(rect.left() + dot_x, rect.top() + 10.0),
            radius,
            GOOD,
        );
    }

    let orect = paint_owner_badge(p, rect, body.owner, &PLAYER_COLORS);

    let name_rect = Rect::from_min_max(
        pos2(rect.left() + text_left, rect.top() + 5.0),
        pos2(
            (orect.left() - 6.0).max(rect.left() + text_left + 20.0),
            rect.top() + 25.0,
        ),
    );
    paint_truncated_text(p, name_rect, body.label, theme::strong(12.0), TEXT);

    let sub_col = if body.active { GOOD } else { TEXT3 };
    let sub_right = (body.pills_left - 6.0).max(rect.left() + text_left);
    if sub_right > rect.left() + text_left + 10.0 {
        let sub_rect = Rect::from_min_max(
            pos2(rect.left() + text_left, rect.bottom() - sub_top_off),
            pos2(sub_right, rect.bottom() - sub_bot_off),
        );
        paint_truncated_text(p, sub_rect, body.sub_text, theme::font(10.5), sub_col);
    }
}
