//! Local players on this PC: player count, split-screen layout and live multi-monitor
//! preview, primary monitor selection, per-display audio (Linux), second-instance delay,
//! and per-player names.

use crate::backend::AppBackend;
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, Rect, Sense, pos2, vec2};

use super::widgets::{choice, label_tip, stacked};
use crate::desktop::DesktopState;
use peerparty_rt::store::{self, GameOptions};
use peerparty_rt::t;
use peerparty_ui_kit::theme::{self, ACCENT_HI, TEXT, TEXT2, TEXT3};
use peerparty_ui_kit::widgets::{self, Kind};

impl DesktopState {
    /// Players on this PC: how many, and with two or more how they share it (split
    /// screen's layout, monitor and inputs, or when a second instance starts) and their
    /// names. One player sees the count alone.
    pub(super) fn local_players(&mut self, ui: &mut egui::Ui, key: &str, o: &mut GameOptions) {
        local_player_count_row(ui, o);
        if o.players >= 2 {
            widgets::divider(ui);
            let mut split = o.split_screen;
            stacked(
                ui,
                t!("game.split_screen"),
                t!("game.split_screen_sub"),
                |ui| {
                    if widgets::switch(ui, &mut split).changed() {
                        o.split_screen = split;
                        // Turned on again later, two players start side by side
                        // rather than in the grid three or four had.
                        if !split {
                            o.split_layout.clear();
                        }
                        if !split && o.players > 2 {
                            o.players = 2;
                        }
                    }
                },
            );
            if o.split_screen {
                self.split_screen_section(ui, key, o);
            } else {
                self.second_instance_delay_section(ui);
            }
            self.local_player_names_section(ui, o);
        }
    }

    fn split_screen_section(&mut self, ui: &mut egui::Ui, key: &str, o: &mut GameOptions) {
        let physical_monitors = monitors(ui.ctx(), &self.backend);
        let preview_monitors: std::borrow::Cow<'_, [peerparty_rt::display::MonitorInfo]> =
            if o.split_companion {
                let mut m = physical_monitors.to_vec();
                m.push(peerparty_rt::display::MonitorInfo {
                    bounds: peerparty_rt::display::MonitorBounds {
                        x: 16_384,
                        y: 0,
                        width: 1920,
                        height: 1080,
                        dpi: 96,
                    },
                    name: t!("companion.title").to_string(),
                    refresh_hz: 60,
                    primary: false,
                });
                std::borrow::Cow::Owned(m)
            } else {
                std::borrow::Cow::Borrowed(&*physical_monitors)
            };
        let monitors_layout = split_layout_selector(ui, o, &preview_monitors);
        split_layout_preview(ui, o, &preview_monitors, monitors_layout);
        #[cfg(unix)]
        split_gamescope_note(ui, physical_monitors.len(), &self.backend);
        ui.add_space(4.0);
        let mut companion_on = o.split_companion;
        stacked(
            ui,
            t!("game.companion_screen"),
            t!("game.companion_screen_sub"),
            |ui| {
                if widgets::switch(ui, &mut companion_on).changed() {
                    o.split_companion = companion_on;
                    if companion_on && o.split_layout.is_empty() && physical_monitors.len() <= 1 {
                        o.split_layout = "monitors".into();
                    } else if !companion_on
                        && o.split_layout == "monitors"
                        && physical_monitors.len() <= 1
                    {
                        o.split_layout.clear();
                    }
                }
            },
        );
        // Primary anchor picker only lists physical displays (never the virtual Companion screen).
        if physical_monitors.len() >= 2 || o.split_monitor >= 2 {
            self.split_monitor_picker(ui, o, &physical_monitors);
        }
        widgets::divider(ui);
        self.player_devices(ui, key, o);
        ui.add_space(4.0);
        let kbm_forced = o.has_kbm_player();
        let mut kbm_on = !o.split.split_no_kbm || kbm_forced;
        ui.add_enabled_ui(!kbm_forced, |ui| {
            stacked(ui, t!("game.split_kbm"), t!("game.split_kbm_sub"), |ui| {
                if widgets::switch(ui, &mut kbm_on).changed() {
                    o.split.split_no_kbm = !kbm_on;
                }
            });
        });
    }

    /// Which monitor (primary anchor), once there's more than one, plus Linux per-display audio.
    fn split_monitor_picker(
        &self,
        ui: &mut egui::Ui,
        o: &mut GameOptions,
        monitors: &[peerparty_rt::display::MonitorInfo],
    ) {
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(t!("game.monitor"))
                .size(13.5)
                .color(TEXT),
        );
        let want = usize::from(o.split_monitor.max(1));
        let lang = peerparty_rt::i18n::code();
        let cache_id = egui::Id::unique("split-monitor-picker-labels");
        type MonitorLabelsKey = (Vec<(i32, i32, u32, u32, u32)>, usize, &'static str);
        type MonitorLabelsCache = Option<(MonitorLabelsKey, std::sync::Arc<Vec<String>>)>;
        let labels = {
            let matches_key = |k: &MonitorLabelsKey| {
                k.1 == want
                    && k.2 == lang
                    && k.0.len() == monitors.len()
                    && k.0.iter().zip(monitors.iter()).all(|(a, m)| {
                        let b = m.bounds;
                        *a == (b.x, b.y, b.width, b.height, m.refresh_hz)
                    })
            };
            let hit = ui.ctx().data_mut(|d| {
                let slot = d.get_temp_mut_or_insert_with::<MonitorLabelsCache>(cache_id, || None);
                slot.as_ref()
                    .filter(|(k, _)| matches_key(k))
                    .map(|(_, v)| std::sync::Arc::clone(v))
            });
            match hit {
                Some(v) => v,
                None => {
                    let mut built: Vec<String> = monitors
                        .iter()
                        .enumerate()
                        .map(|(i, m)| {
                            let b = m.bounds;
                            let hz = if m.refresh_hz > 0 {
                                format!(" {}Hz", m.refresh_hz)
                            } else {
                                String::new()
                            };
                            let size = format!("{}×{}{hz}", b.width, b.height);
                            if i == 0 {
                                t!("game.monitor_main", size = size)
                            } else {
                                t!("game.monitor_n", n = i + 1, size = size)
                            }
                        })
                        .collect();
                    // One chosen that isn't plugged in now stays chosen.
                    while built.len() < want {
                        built.push(t!("game.monitor_gone", n = built.len() + 1));
                    }
                    let key: MonitorLabelsKey = (
                        monitors
                            .iter()
                            .map(|m| {
                                let b = m.bounds;
                                (b.x, b.y, b.width, b.height, m.refresh_hz)
                            })
                            .collect(),
                        want,
                        lang,
                    );
                    let arc = std::sync::Arc::new(built);
                    let ins = std::sync::Arc::clone(&arc);
                    ui.ctx().data_mut(|d| {
                        let slot =
                            d.get_temp_mut_or_insert_with::<MonitorLabelsCache>(cache_id, || None);
                        *slot = Some((key, ins));
                    });
                    arc
                }
            }
        };
        let mut i = want - 1;
        if widgets::stepper(ui, "split-monitor", &labels, &mut i, ui.available_width()).changed() {
            o.split_monitor = if i == 0 { 0 } else { (i + 1) as u8 };
        }
        #[cfg(unix)]
        {
            ui.add_space(6.0);
            let mut per_disp = o
                .split_audio_per_display
                .unwrap_or(self.settings.prefs.ui.audio_per_display);
            stacked(
                ui,
                t!("game.audio_per_display"),
                t!("game.audio_per_display_sub"),
                |ui| {
                    if widgets::switch(ui, &mut per_disp).changed() {
                        o.split_audio_per_display = Some(per_disp);
                    }
                },
            );
            if per_disp && let Some(preview) = cached_display_audio_preview(ui.ctx()) {
                ui.add(
                    egui::Label::new(egui::RichText::new(preview).size(11.5).color(TEXT3)).wrap(),
                );
            }
        }
    }

    fn second_instance_delay_section(&mut self, ui: &mut egui::Ui) {
        ui.add(
            egui::Label::new(
                egui::RichText::new(t!("game.players_two_note"))
                    .size(12.0)
                    .color(TEXT3),
            )
            .wrap(),
        );
        // The label wraps beside the stepper rather than running under it.
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 168.0).max(80.0);
            ui.vertical(|ui| {
                ui.set_width(w);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(t!("game.second_after"))
                            .size(13.5)
                            .color(TEXT),
                    )
                    .wrap(),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let opts = store::SECOND_DELAYS;
                let labels: Vec<String> =
                    opts.iter().map(|s| t!("common.seconds", n = s)).collect();
                let mut i = opts
                    .iter()
                    .position(|s| *s >= self.settings.second_delay)
                    .unwrap_or(4);
                if widgets::stepper(ui, "delay", &labels, &mut i, 160.0).changed()
                    && let Some(&delay) = opts.get(i)
                {
                    self.settings.second_delay = delay;
                    self.save_settings();
                }
            });
        });
    }

    /// Names: only when more than one player is set on this PC.
    fn local_player_names_section(&mut self, ui: &mut egui::Ui, o: &GameOptions) {
        widgets::divider(ui);
        let main = match self.settings.prefs.name.trim() {
            "" => self.backend.user_name(),
            n => n.to_string(),
        };
        // Players 3..N: split screen alone starts them.
        let max_n = peerparty_rt::launch_types::SplitScreen::MAX_INSTANCES as u8;
        let last = if o.uses_split_screen() {
            o.players.clamp(2, max_n)
        } else {
            2
        };
        for n in 2..=last {
            let slot = u32::from(n - 1);
            let saved = self.settings.prefs.local_name(slot).to_string();
            let mut name = saved.clone();
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(t!("game.player_name", n = n))
                        .size(13.0)
                        .color(TEXT2),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let w = ui.available_width().clamp(120.0, 180.0);
                    let field = ui
                        .push_id(("player-name", n), |ui| {
                            widgets::text_field(ui, &mut name, &format!("{main} ({n})"), w, 32)
                        })
                        .inner;
                    if n == 2 {
                        // Your own name stays as it is; only a second instance takes this one.
                        field.on_hover_text(t!("game.other_name_sub"));
                    }
                });
            });
            if name != saved {
                self.settings.prefs.set_local_name(slot, name);
                self.save_settings();
            }
        }
    }
}

fn local_player_count_row(ui: &mut egui::Ui, o: &mut GameOptions) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(t!("game.players_here"))
                .size(13.5)
                .color(if o.players >= 2 { TEXT } else { TEXT2 }),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let max_n = peerparty_rt::launch_types::SplitScreen::MAX_INSTANCES as u8;
            let mut n = o.players.clamp(1, max_n);
            let mut changed = false;
            if n > 4 {
                // Compact stepper for 5..16 players with quick return to 1..4.
                if widgets::button(ui, None, "+", Kind::Secondary).clicked() && n < max_n {
                    n += 1;
                    changed = true;
                }
                ui.label(
                    egui::RichText::new(format!("{n}"))
                        .font(theme::strong(13.5))
                        .color(ACCENT_HI),
                );
                if widgets::button(ui, None, "−", Kind::Secondary).clicked() && n > 1 {
                    n -= 1;
                    changed = true;
                }
            } else {
                if widgets::button(ui, None, "+", Kind::Ghost)
                    .on_hover_text("5–16")
                    .clicked()
                {
                    n = 5;
                    changed = true;
                }
                if widgets::segmented(
                    ui,
                    &mut n,
                    &[(1u8, "1"), (2u8, "2"), (3u8, "3"), (4u8, "4")],
                ) {
                    changed = true;
                }
            }
            if changed {
                let was = o.players;
                o.players = n;
                if n == 1 {
                    o.split_screen = false;
                    o.split_layout.clear();
                } else {
                    if was <= 1 || n >= 3 {
                        o.split_screen = true;
                    }
                    if n != 3 && matches!(o.split_layout.as_str(), "top2" | "bottom2") {
                        o.split_layout.clear();
                    }
                }
            }
        });
    });
}

fn split_layout_selector(
    ui: &mut egui::Ui,
    o: &mut GameOptions,
    monitors: &[peerparty_rt::display::MonitorInfo],
) -> bool {
    ui.add_space(8.0);
    label_tip(ui, t!("game.split_layout"), t!("game.split_screen_note"));
    let mut layout = o.effective_split_layout();
    let mut layout_opts: Vec<(&str, &str)> = if o.players == 3 {
        vec![
            ("top2", t!("game.layout_top2")),
            ("bottom2", t!("game.layout_bottom2")),
            ("horizontal", t!("game.layout_horizontal")),
            ("grid", t!("game.layout_grid")),
        ]
    } else {
        vec![
            ("horizontal", t!("game.layout_horizontal")),
            ("vertical", t!("game.layout_vertical")),
            ("grid", t!("game.layout_grid")),
        ]
    };
    if monitors.len() >= 2 || layout == "monitors" {
        layout_opts.push(("monitors", t!("game.layout_monitors")));
    }
    if o.has_custom_layout() {
        layout_opts.push(("custom", t!("game.layout_custom")));
    }
    if choice(
        ui,
        "split-layout",
        &mut layout,
        &layout_opts,
        ui.available_width(),
    ) {
        o.split_layout = layout.to_string();
    }
    layout == "monitors"
}

/// Live Visual Layout & Multi-Monitor Preview: shows every player's pane across connected
/// monitor(s) in the exact anchor order `initial_session_monitors` uses at launch; when
/// at least 2 monitors exist, clicking any player tile moves them to the next monitor and saves
/// the arrangement.
fn split_layout_preview(
    ui: &mut egui::Ui,
    o: &mut GameOptions,
    monitors: &[peerparty_rt::display::MonitorInfo],
    monitors_layout: bool,
) {
    let player_count = usize::from(o.players.clamp(
        2,
        peerparty_rt::launch_types::SplitScreen::MAX_INSTANCES as u8,
    ));
    let mon_count = monitors.len().max(1);
    let mon_order = ordered_monitor_indices(monitors.len(), o.split_monitor);
    let preview_preset = resolve_layout_preset(o);
    let mut preview_slots = preview_preset.to_slots_for(player_count, mon_count);
    let show_mon_count = if preview_slots.iter().any(|s| s.monitor > 0) || monitors_layout {
        mon_count
    } else {
        1
    };
    ui.add_space(6.0);
    let avail_w = ui.available_width();
    let gap = 8.0;
    let mon_w = ((avail_w - gap * (show_mon_count.saturating_sub(1) as f32))
        / show_mon_count as f32)
        .max(96.0);
    let mon_h = (mon_w * 9.0 / 16.0).clamp(58.0, 108.0);
    let mut clicked_move: Option<usize> = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for m in 0..show_mon_count {
            let phys_idx = mon_order.get(m).copied().unwrap_or(m);
            let (mrect, _) = ui.allocate_exact_size(vec2(mon_w, mon_h + 16.0), Sense::hover());
            let screen_r = Rect::from_min_size(mrect.min, vec2(mon_w, mon_h));
            let p = ui.painter();
            p.rect_filled(screen_r, 6.0, theme::FIELD);
            peerparty_ui_kit::fx::paint_top_hairline(p, screen_r, 6.0, 18);
            p.rect_stroke(
                screen_r,
                6.0,
                egui::Stroke::new(1.0, theme::line()),
                egui::StrokeKind::Inside,
            );
            let cap_gal = {
                let ppp_bits = ui.ctx().pixels_per_point().to_bits();
                let font_gen = theme::font_gen();
                let cap_key = (
                    phys_idx,
                    monitors
                        .get(phys_idx)
                        .map(|mi| (mi.bounds.width, mi.bounds.height)),
                );
                let cache_id = egui::Id::unique("layout-preview-cap-galleys");
                type CapCache = (
                    u32,
                    u64,
                    std::collections::HashMap<
                        (usize, Option<(u32, u32)>),
                        std::sync::Arc<egui::Galley>,
                    >,
                );
                let hit = ui.ctx().data_mut(|d| {
                    let c = d.get_temp_mut_or_insert_with::<CapCache>(cache_id, || {
                        (ppp_bits, font_gen, std::collections::HashMap::new())
                    });
                    if c.0 != ppp_bits || c.1 != font_gen {
                        c.0 = ppp_bits;
                        c.1 = font_gen;
                        c.2.clear();
                    }
                    c.2.get(&cap_key).cloned()
                });
                match hit {
                    Some(g) => g,
                    None => {
                        let cap = if let Some(mi) = monitors.get(phys_idx) {
                            format!(
                                "M{} · {}×{}",
                                phys_idx + 1,
                                mi.bounds.width,
                                mi.bounds.height
                            )
                        } else {
                            format!("M{}", phys_idx + 1)
                        };
                        let g =
                            p.layout_no_wrap(cap, theme::font(10.5), egui::Color32::PLACEHOLDER);
                        let saved = std::sync::Arc::clone(&g);
                        ui.ctx().data_mut(|d| {
                            let c = d.get_temp_mut_or_insert_with::<CapCache>(cache_id, || {
                                (ppp_bits, font_gen, std::collections::HashMap::new())
                            });
                            if c.2.len() >= 32 {
                                c.2.clear();
                            }
                            c.2.insert(cap_key, saved);
                        });
                        g
                    }
                }
            };
            p.galley(
                pos2(
                    screen_r.center().x - cap_gal.size().x * 0.5,
                    screen_r.bottom() + 9.0 - cap_gal.size().y * 0.5,
                ),
                cap_gal,
                TEXT3,
            );
            let norm = f32::from(peerparty_protocol::session::NORM_SCALE);
            for (idx, s) in preview_slots.iter().enumerate() {
                if usize::from(s.monitor).min(mon_count - 1) != m {
                    continue;
                }
                let pr = Rect::from_min_max(
                    pos2(
                        screen_r.left() + f32::from(s.rect.x) / norm * screen_r.width(),
                        screen_r.top() + f32::from(s.rect.y) / norm * screen_r.height(),
                    ),
                    pos2(
                        screen_r.left() + f32::from(s.rect.right()) / norm * screen_r.width(),
                        screen_r.top() + f32::from(s.rect.bottom()) / norm * screen_r.height(),
                    ),
                )
                .shrink(2.0);
                let col = crate::input_widgets::player_color(idx);
                let id = ui.make_persistent_id(("layout-prev", m, idx));
                let mut resp = ui.interact(
                    pr,
                    id,
                    if mon_count > 1 {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                );
                if mon_count > 1 {
                    resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                }
                let hot = theme::anim(
                    ui.ctx(),
                    id.with("hot"),
                    mon_count > 1 && (resp.hovered() || widgets::is_focused(&resp)),
                );
                let fill = col.gamma_multiply(0.22 + 0.16 * hot);
                p.rect_filled(pr, 4.0, fill);
                p.rect_stroke(
                    pr,
                    4.0,
                    egui::Stroke::new(1.2 + 0.4 * hot, col),
                    egui::StrokeKind::Inside,
                );
                const PLAYER_TAGS: [&str; 16] = [
                    "P1", "P2", "P3", "P4", "P5", "P6", "P7", "P8", "P9", "P10", "P11", "P12",
                    "P13", "P14", "P15", "P16",
                ];
                let tag_gal = {
                    let ppp_bits = ui.ctx().pixels_per_point().to_bits();
                    let font_gen = theme::font_gen();
                    let cache_id = egui::Id::unique("layout-preview-player-tag-galleys");
                    type TagCache = (
                        u32,
                        u64,
                        std::collections::HashMap<usize, std::sync::Arc<egui::Galley>>,
                    );
                    let hit = ui.ctx().data_mut(|d| {
                        let c = d.get_temp_mut_or_insert_with::<TagCache>(cache_id, || {
                            (ppp_bits, font_gen, std::collections::HashMap::new())
                        });
                        if c.0 != ppp_bits || c.1 != font_gen {
                            c.0 = ppp_bits;
                            c.1 = font_gen;
                            c.2.clear();
                        }
                        c.2.get(&idx).cloned()
                    });
                    match hit {
                        Some(g) => g,
                        None => {
                            let label = PLAYER_TAGS
                                .get(idx)
                                .map(|s| (*s).to_owned())
                                .unwrap_or_else(|| format!("P{}", idx + 1));
                            let g = p.layout_no_wrap(
                                label,
                                theme::strong(11.5),
                                egui::Color32::PLACEHOLDER,
                            );
                            let saved = std::sync::Arc::clone(&g);
                            ui.ctx().data_mut(|d| {
                                let c = d.get_temp_mut_or_insert_with::<TagCache>(cache_id, || {
                                    (ppp_bits, font_gen, std::collections::HashMap::new())
                                });
                                if c.2.len() >= 32 {
                                    c.2.clear();
                                }
                                c.2.insert(idx, saved);
                            });
                            g
                        }
                    }
                };
                p.galley(pr.center() - tag_gal.size() * 0.5, tag_gal, TEXT);
                widgets::ring(ui, &resp, 4.0);
                if mon_count > 1 {
                    let next_slot_m = (m + 1) % mon_count;
                    let next_phys = mon_order.get(next_slot_m).copied().unwrap_or(next_slot_m) + 1;
                    let tip = t!("game.layout_move_tip", p = idx + 1, m = next_phys);
                    if resp.on_hover_text(tip).clicked() {
                        clicked_move = Some(idx);
                    }
                }
            }
        }
    });
    if let Some(idx) = clicked_move
        && let Some(slot) = preview_slots.get(idx)
    {
        let cur_m = usize::from(slot.monitor).min(mon_count - 1);
        let next_m = (cur_m + 1) % mon_count;
        peerparty_layout::move_pane_to_monitor(&mut preview_slots, idx, next_m, mon_count);
        o.split_custom_layout =
            peerparty_protocol::session::LayoutPreset::format_slots(&preview_slots);
        o.split_layout = "custom".into();
    }
}

#[cfg(unix)]
fn split_gamescope_note(ui: &mut egui::Ui, monitor_count: usize, backend: &Arc<dyn AppBackend>) {
    if !backend.linux_in_gamescope() {
        return;
    }
    if monitor_count >= 2 && backend.linux_can_handoff_to_plasma() {
        ui.add_space(6.0);
        widgets::note(
            ui,
            peerparty_ui_kit::icons::Icon::Info,
            ACCENT_HI,
            &t!("game.gamescope_handoff_ready", n = monitor_count),
        );
    } else if monitor_count < 2
        && let Some(drm_n) = gamescope_hidden_displays(ui.ctx(), backend)
    {
        ui.add_space(6.0);
        widgets::note(
            ui,
            peerparty_ui_kit::icons::Icon::Info,
            ACCENT_HI,
            &t!("game.gamescope_multi_display", n = drm_n),
        );
    }
}

struct TtlCacheState<T> {
    value: T,
    updated_at: Option<std::time::Instant>,
    in_flight: bool,
}

struct TtlCache<T>(crate::sync::Mutex<TtlCacheState<T>>);

impl<T> TtlCache<T> {
    const TTL: Duration = Duration::from_secs(5);

    const fn new(value: T) -> Self {
        Self(crate::sync::Mutex::new(TtlCacheState {
            value,
            updated_at: None,
            in_flight: false,
        }))
    }

    fn get_or_refresh<F>(&'static self, ctx: &egui::Context, thread_name: &str, refresh: F) -> T
    where
        T: Clone + PartialEq + Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let (cached, spawn) = {
            let mut g = self.0.lock();
            let stale = g.updated_at.is_none_or(|at| at.elapsed() >= Self::TTL);
            let should_spawn = stale && !g.in_flight;
            if should_spawn {
                g.in_flight = true;
            }
            (g.value.clone(), should_spawn)
        };
        if spawn {
            let ctx = ctx.clone();
            if std::thread::Builder::new()
                .name(thread_name.into())
                .spawn(move || {
                    let next = refresh();
                    let changed = {
                        let mut g = self.0.lock();
                        let changed = g.value != next || g.updated_at.is_none();
                        g.value = next;
                        g.updated_at = Some(std::time::Instant::now());
                        g.in_flight = false;
                        changed
                    };
                    if changed {
                        ctx.request_repaint();
                    }
                })
                .is_err()
            {
                self.0.lock().in_flight = false;
            }
        }
        cached
    }
}

/// This PC's monitors, as `--monitor` numbers them, refreshed off the UI thread every few
/// seconds (one plugged in while the page shows is listed soon after without ever stalling
/// the UI thread on Windows `EnumDisplayDevicesW`/`EnumDisplaySettingsW` or Linux XRandR/DRM).
///
/// Inside SteamOS Gaming Mode (Gamescope), when 2+ physical DRM displays are connected
/// and `steamos-session-select` is available, surfaces the physical DRM displays (with
/// EDID friendly names) so players can configure multi-monitor split-screen directly in
/// Gaming Mode and trigger an automatic one-button handoff on Play.
pub(super) fn monitors(
    ctx: &egui::Context,
    backend: &Arc<dyn AppBackend>,
) -> Arc<[peerparty_rt::display::MonitorInfo]> {
    static EMPTY: std::sync::OnceLock<Arc<[peerparty_rt::display::MonitorInfo]>> =
        std::sync::OnceLock::new();
    static CACHE: TtlCache<Option<Arc<[peerparty_rt::display::MonitorInfo]>>> = TtlCache::new(None);
    #[cfg_attr(
        not(unix),
        expect(unused_variables, reason = "used only on Unix targets")
    )]
    let backend = Arc::clone(backend);
    CACHE
        .get_or_refresh(ctx, "peerparty-monitors", move || {
            #[cfg_attr(not(unix), expect(unused_mut, reason = "mutated only on Unix targets"))]
            let mut v = peerparty_rt::display::MonitorBounds::all_info();
            #[cfg(unix)]
            if v.len() < 2 && backend.linux_in_gamescope() && backend.linux_can_handoff_to_plasma()
            {
                let drm = backend.linux_connected_drm_displays();
                if drm.len() >= 2 {
                    v = drm;
                }
            }
            Some(Arc::from(v))
        })
        .unwrap_or_else(|| Arc::clone(EMPTY.get_or_init(|| Arc::from(Vec::new()))))
}

/// Caches a compact live PipeWire display-to-sink preview line off the UI thread.
#[cfg(unix)]
fn cached_display_audio_preview(ctx: &egui::Context) -> Option<String> {
    static CACHE: TtlCache<Option<String>> = TtlCache::new(None);
    CACHE.get_or_refresh(ctx, "peerparty-audio-preview", || {
        let snap = peerparty_sys::linux_audio_map::resolve_live_snapshot();
        let parts: Vec<String> = snap
            .routes
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let target = r
                    .sink_index
                    .and_then(|idx| snap.sinks.iter().find(|s| s.index == idx))
                    .map(peerparty_sys::linux_audio_map::short_sink_label)
                    .unwrap_or_else(|| t!("game.audio_no_device").to_string());
                format!("M{} ({}) → {target}", i + 1, r.connector)
            })
            .collect();
        let line = parts.join(" · ");
        (!line.is_empty()).then_some(line)
    })
}

/// When running inside SteamOS Gaming Mode (Gamescope) with 2+ physically connected
/// displays, returns the DRM display count (refreshed off the UI thread every 5s) so Game
/// Options can explain why Gamescope only exposes 1 virtual screen.
#[cfg(unix)]
fn gamescope_hidden_displays(ctx: &egui::Context, backend: &Arc<dyn AppBackend>) -> Option<usize> {
    if !backend.linux_in_gamescope() {
        return None;
    }
    static CACHE: TtlCache<usize> = TtlCache::new(0);
    let backend = Arc::clone(backend);
    let n = CACHE.get_or_refresh(ctx, "peerparty-drm-count", move || {
        backend.linux_connected_drm_count()
    });
    (n >= 2).then_some(n)
}

/// Maps session monitor slot indices (`0..count`) to 0-based indices into `monitors()`,
/// matching `host::session_launch::initial_session_monitors(Some(split_monitor))` where
/// the chosen 1-based anchor monitor moves to index 0 and the rest keep their order.
fn ordered_monitor_indices(count: usize, split_monitor: u8) -> Vec<usize> {
    if count == 0 {
        return Vec::new();
    }
    let anchor = usize::from(split_monitor)
        .checked_sub(1)
        .filter(|&i| i < count)
        .unwrap_or(0);
    let mut out = Vec::with_capacity(count);
    out.push(anchor);
    for i in 0..count {
        if i != anchor {
            out.push(i);
        }
    }
    out
}

fn resolve_layout_preset(o: &GameOptions) -> peerparty_protocol::session::LayoutPreset {
    let layout = o.effective_split_layout();
    if layout == "custom"
        && let Some(slots) =
            peerparty_protocol::session::LayoutPreset::parse_slots(&o.split_custom_layout)
    {
        return peerparty_protocol::session::LayoutPreset::Slots(slots);
    }
    peerparty_rt::launch_types::SplitScreen::layout_named(layout)
        .unwrap_or(peerparty_protocol::session::LayoutPreset::Horizontal)
}

/// True when a multi-player managed session places every active player on their
/// own dedicated monitor (no monitor is split between 2+ players).
pub(super) fn is_one_player_per_monitor(o: &GameOptions, mon_count: usize) -> bool {
    let player_count = usize::from(o.players.clamp(
        2,
        peerparty_rt::launch_types::SplitScreen::MAX_INSTANCES as u8,
    ));
    if mon_count < player_count {
        return false;
    }
    let preset = resolve_layout_preset(o);
    let slots = preset.to_slots_for(player_count, mon_count);
    if slots.len() < player_count {
        return false;
    }
    if mon_count <= 32 {
        let mut seen_mask = 0u32;
        return slots.iter().take(player_count).all(|s| {
            let Some(bit) = 1u32.checked_shl(u32::from(s.monitor)) else {
                return false;
            };
            let fresh = (seen_mask & bit) == 0;
            seen_mask |= bit;
            fresh
        });
    }
    let mut seen_monitors = std::collections::HashSet::with_capacity(player_count);
    slots
        .iter()
        .take(player_count)
        .all(|s| seen_monitors.insert(s.monitor))
}

#[cfg(test)]
mod tests {
    use super::{GameOptions, is_one_player_per_monitor, ordered_monitor_indices};

    #[test]
    fn ordered_monitor_indices_matches_session_anchor() {
        assert_eq!(ordered_monitor_indices(0, 0), Vec::<usize>::new());
        assert_eq!(ordered_monitor_indices(2, 0), vec![0, 1]);
        assert_eq!(ordered_monitor_indices(2, 1), vec![0, 1]);
        assert_eq!(ordered_monitor_indices(2, 2), vec![1, 0]);
        assert_eq!(ordered_monitor_indices(3, 2), vec![1, 0, 2]);
        assert_eq!(ordered_monitor_indices(3, 3), vec![2, 0, 1]);
        assert_eq!(ordered_monitor_indices(2, 5), vec![0, 1]);
    }

    #[test]
    fn one_player_per_monitor_detects_dedicated_screens() {
        let mut o = GameOptions {
            players: 2,
            split_layout: "monitors".into(),
            ..GameOptions::default()
        };
        assert!(is_one_player_per_monitor(&o, 2));
        assert!(!is_one_player_per_monitor(&o, 1));

        o.players = 3;
        assert!(!is_one_player_per_monitor(&o, 2));
        assert!(is_one_player_per_monitor(&o, 3));

        o.players = 2;
        o.split_layout = "horizontal".into();
        assert!(!is_one_player_per_monitor(&o, 2));
    }
}
