//! Advanced per-game settings: SDK modes, hook layers, split-screen tuning, program
//! override/arguments, and the generated launch command.

use eframe::egui;

use crate::backend::{GameEntry as Game, GameSource as Source};
use crate::desktop::settings::{layer_off_effect, layers, mode_labels, mode_values, sdk_name};
use crate::desktop::{Action, App};
use peerparty_rt::store::{GameOptions, sdk_modes};
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, TEXT2, TEXT3};
use peerparty_ui_kit::widgets::{self, Kind};

impl App {
    pub(super) fn advanced(
        &mut self,
        ui: &mut egui::Ui,
        g: &Game,
        key: &str,
        o: &mut GameOptions,
        actions: &mut Vec<Action>,
    ) {
        // The network switch above is the one control over PeerParty's networking: with
        // Official Servers every service is on its own servers and every networking part
        // off (launch.rs `official_env`), so those settings show what they'd be, greyed.
        let net = !o.official_servers;
        self.advanced_services(ui, net, o);
        advanced_layers(ui, net, o);
        if o.uses_split_screen() && g.source != Source::Xbox {
            advanced_split(ui, o);
        }
        if cfg!(windows) && g.source != Source::Xbox && !o.uses_split_screen() {
            advanced_window(ui, o);
        }
        self.advanced_program(ui, g, key, o, actions);
        self.advanced_command(ui, g, key, o, actions);
    }

    fn advanced_services(&self, ui: &mut egui::Ui, net: bool, o: &mut GameOptions) {
        widgets::section(ui, t!("settings.services"));
        if !net {
            widgets::note(ui, Icon::Info, TEXT3, t!("game.adv_official"));
        }
        for (sdk, label, default) in sdk_modes() {
            let global = self
                .settings
                .prefs
                .modes
                .get(sdk)
                .map_or(default, String::as_str);
            let mlabels = mode_labels(sdk);
            let mode_idx = mode_values().iter().position(|m| *m == global).unwrap_or(0);
            let mut labels = vec![t!(
                "common.default_value",
                value = mlabels.get(mode_idx).copied().unwrap_or("")
            )];
            labels.extend(mlabels.iter().map(|s| s.to_string()));
            let cur = o.modes.get(sdk).map_or("", String::as_str);
            let mut i = if cur.is_empty() {
                0
            } else {
                1 + mode_values().iter().position(|m| *m == cur).unwrap_or(0)
            };
            // A service whose part is turned off below is left alone whatever its mode
            // (`PEERPARTY_SKIP` wins in the hook): its mode is greyed and says why.
            let part_off = service_part_off(sdk, &o.skip);
            ui.label(egui::RichText::new(sdk_name(sdk, label)).size(13.0).color(
                if net && part_off.is_none() {
                    TEXT2
                } else {
                    TEXT3
                },
            ));
            let resp = ui
                .add_enabled_ui(net && part_off.is_none(), |ui| {
                    widgets::stepper(ui, ("mode", sdk), &labels, &mut i, ui.available_width())
                })
                .inner;
            let resp = match part_off {
                Some(why) if net => resp.on_disabled_hover_text(why),
                _ => resp,
            };
            if resp.changed() {
                if i == 0 {
                    o.modes.remove(sdk);
                } else if let Some(val) = i
                    .checked_sub(1)
                    .and_then(|idx| mode_values().get(idx).copied())
                {
                    o.modes.insert(sdk.to_string(), val.to_string());
                }
            }
        }
    }

    fn advanced_program(
        &mut self,
        ui: &mut egui::Ui,
        g: &Game,
        key: &str,
        o: &mut GameOptions,
        actions: &mut Vec<Action>,
    ) {
        widgets::section(ui, t!("game.adv_program"));
        let exe = o.exe.as_deref().unwrap_or(&g.exe);
        ui.add(
            egui::Label::new(
                egui::RichText::new(exe.display().to_string())
                    .monospace()
                    .size(12.0)
                    .color(TEXT2),
            )
            .wrap(),
        );
        ui.horizontal_wrapped(|ui| {
            self.program_picker(ui, g, key, o);
            if o.exe.is_some()
                && widgets::button(ui, None, t!("game.adv_use_found"), Kind::Ghost).clicked()
            {
                o.exe = None;
            }
            if widgets::button(
                ui,
                Some(Icon::Folder),
                t!("game.adv_open_folder"),
                Kind::Ghost,
            )
            .clicked()
            {
                actions.push(Action::Reveal(g.dir.clone()));
            }
        });
        ui.label(
            egui::RichText::new(t!("game.adv_args"))
                .size(13.0)
                .color(TEXT2),
        );
        widgets::text_field(
            ui,
            &mut o.args,
            t!("game.adv_args_hint"),
            ui.available_width(),
            1000,
        );
        ui.label(
            egui::RichText::new(t!("game.adv_game_key"))
                .size(13.0)
                .color(TEXT2),
        );
        widgets::text_field(
            ui,
            &mut o.game_key,
            t!("game.adv_game_key_hint"),
            ui.available_width(),
            120,
        )
        .on_hover_text(t!("game.adv_game_key_tip"));
        self.advanced_companion_server(ui, g, o);
    }

    fn advanced_companion_server(&mut self, ui: &mut egui::Ui, g: &Game, o: &mut GameOptions) {
        ui.add_space(10.0);
        ui.label(
            egui::RichText::new(t!("game.adv_companion_server"))
                .size(13.0)
                .color(TEXT2),
        );
        let entries = o.effective_companion_servers();
        let mut remove_idx: Option<usize> = None;
        if entries.is_empty() {
            ui.label(
                egui::RichText::new(t!("game.adv_companion_server_none"))
                    .monospace()
                    .size(12.0)
                    .color(TEXT3),
            );
        } else {
            for (idx, path) in entries.iter().enumerate() {
                let display_name = std::path::Path::new(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone());
                ui.push_id(("companion_server", idx), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let label = ui.add(
                            egui::Label::new(
                                egui::RichText::new(display_name)
                                    .monospace()
                                    .size(12.0)
                                    .color(TEXT2),
                            )
                            .wrap(),
                        );
                        label.on_hover_text(path);
                        if widgets::button(
                            ui,
                            None,
                            t!("game.adv_companion_server_remove"),
                            Kind::Ghost,
                        )
                        .clicked()
                        {
                            remove_idx = Some(idx);
                        }
                    });
                });
            }
        }
        if let Some(idx) = remove_idx {
            o.remove_companion_server(idx);
        }
        ui.horizontal_wrapped(|ui| {
            let can_add = entries.len() < peerparty_rt::store::MAX_COMPANION_SERVERS;
            if ui
                .add_enabled_ui(can_add, |ui| {
                    widgets::button(
                        ui,
                        None,
                        t!("game.adv_companion_server_add"),
                        Kind::Secondary,
                    )
                })
                .inner
                .clicked()
            {
                if self.shell.embedded_live_session {
                    self.say(t!("shell.file_dialogs_desktop"), false);
                } else if let Some(p) = self.backend.pick_exe(Some(&g.dir), t!("dialog.programs")) {
                    o.add_companion_server(p.to_string_lossy().into_owned());
                }
            }
            if !entries.is_empty()
                && widgets::button(ui, None, t!("game.adv_companion_server_clear"), Kind::Ghost)
                    .clicked()
            {
                o.clear_companion_servers();
            }
        });
        ui.add(
            egui::Label::new(
                egui::RichText::new(t!("game.adv_companion_server_sub"))
                    .size(12.0)
                    .color(TEXT3),
            )
            .wrap(),
        );
    }

    fn advanced_command(
        &mut self,
        ui: &mut egui::Ui,
        g: &Game,
        key: &str,
        o: &GameOptions,
        actions: &mut Vec<Action>,
    ) {
        widgets::section(ui, t!("game.adv_command"));
        // The whole command, as a prompt runs it: peerparty.exe's own path, and each
        // argument quoted the way peerparty reads it back. Shown read-only (it can be
        // selected and copied, not typed into: the options above change it).
        let mut text = String::new();
        let mut first = true;
        let mut push_arg = |a: &str| {
            if !first {
                text.push(' ');
            }
            first = false;
            if a.is_empty() || a.contains([' ', '\t', '"']) {
                text.push_str(&self.backend.crt_quote(a));
            } else {
                text.push_str(a);
            }
        };
        push_arg(&self.sessions.peerparty.to_string_lossy());
        for a in &self.command(g, o) {
            push_arg(a);
        }
        let cmd_r = ui.add(
            egui::TextEdit::multiline(&mut text.as_str())
                .font(egui::TextStyle::Monospace)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .background_color(theme::FIELD),
        );
        if cmd_r.has_focus() && widgets::pad_mode(ui.ctx()) {
            ui.memory_mut(|m| m.set_focus_lock_filter(cmd_r.id, egui::EventFilter::default()));
        }
        widgets::scroll_focused_into_view(ui, &cmd_r);
        ui.horizontal_wrapped(|ui| {
            if widgets::button(ui, Some(Icon::Copy), t!("common.copy"), Kind::Secondary).clicked() {
                ui.ctx().copy_text(text.clone());
                self.say(t!("snack.copied"), true);
            }
            if widgets::button(ui, None, t!("game.save_bat"), Kind::Secondary).clicked() {
                actions.push(Action::MakeBat(key.to_string()));
            }
        });
    }
}

fn advanced_layers(ui: &mut egui::Ui, net: bool, o: &mut GameOptions) {
    widgets::section(ui, t!("game.adv_layers"));
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_layers_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    // Each switch is on while its layer is (the default): off puts it on the game's
    // skip list (`PEERPARTY_SKIP`). With Official Servers the networking ones are off
    // anyway (shown greyed); the local ones still count.
    for (layer, what) in layers() {
        let enabled = net || !peerparty_protocol::catalog::is_network_layer(layer);
        let mut on = !o.skip.iter().any(|s| s.eq_ignore_ascii_case(layer));
        let changed = ui
            .add_enabled_ui(enabled, |ui| {
                ui.horizontal(|ui| {
                    let c = widgets::switch(ui, &mut on).changed();
                    ui.add(
                        egui::Label::new(egui::RichText::new(what).size(13.0).color(if enabled {
                            TEXT2
                        } else {
                            TEXT3
                        }))
                        .wrap(),
                    );
                    c
                })
                .inner
            })
            .inner;
        if changed {
            o.skip.retain(|s| !s.eq_ignore_ascii_case(layer));
            if !on {
                o.skip.push(layer.to_string());
            }
        }
    }
}

/// How a copy outside split screen is shown (`GameOptions::solo_compositor`).
fn advanced_window(ui: &mut egui::Ui, o: &mut GameOptions) {
    widgets::section(ui, t!("game.window_title"));
    if split_toggle_row(
        ui,
        o.solo_compositor,
        t!("game.solo_compositor"),
        t!("game.solo_compositor_sub"),
    ) {
        o.solo_compositor = !o.solo_compositor;
    }
}

/// Split screen's rarely needed parts: frame pacing, start stagger and how the window
/// shows the copies (`PEERPARTY_COMPOSITOR`).
fn advanced_split(ui: &mut egui::Ui, o: &mut GameOptions) {
    widgets::section(ui, t!("game.adv_split"));
    advanced_split_sync_and_fps(ui, o);
    ui.add_space(6.0);
    advanced_split_render_scale(ui, o);
    ui.add_space(6.0);
    if split_toggle_row(
        ui,
        !o.split.split_no_upscale,
        t!("game.adv_upscale"),
        t!("game.adv_upscale_sub"),
    ) {
        o.split.split_no_upscale = !o.split.split_no_upscale;
    }
    ui.add_space(6.0);
    if split_toggle_row(
        ui,
        !o.split.split_no_vram_budget,
        t!("game.adv_vram_budget"),
        t!("game.adv_vram_budget_sub"),
    ) {
        o.split.split_no_vram_budget = !o.split.split_no_vram_budget;
    }
    ui.add_space(6.0);
    if split_toggle_row(
        ui,
        !o.split.split_no_cpu_balance,
        t!("game.adv_cpu_balance"),
        t!("game.adv_cpu_balance_sub"),
    ) {
        o.split.split_no_cpu_balance = !o.split.split_no_cpu_balance;
    }
    ui.add_space(6.0);
    advanced_split_stagger_and_compositor(ui, o);
    screen_methods(ui, o);
}

fn split_toggle_row(ui: &mut egui::Ui, mut on: bool, label: &str, sub: &str) -> bool {
    let changed = ui
        .horizontal(|ui| {
            let c = widgets::switch(ui, &mut on).changed();
            ui.add(egui::Label::new(egui::RichText::new(label).size(13.0).color(TEXT2)).wrap());
            c
        })
        .inner;
    ui.add(egui::Label::new(egui::RichText::new(sub).size(12.0).color(TEXT3)).wrap());
    changed
}

fn advanced_split_sync_and_fps(ui: &mut egui::Ui, o: &mut GameOptions) {
    if split_toggle_row(
        ui,
        !o.split.split_no_sync,
        t!("game.adv_sync"),
        t!("game.adv_sync_sub"),
    ) {
        o.split.split_no_sync = !o.split.split_no_sync;
        if o.split.split_no_sync && o.split_fps.sync_divisor() > 1 {
            o.split_fps = peerparty_rt::launch_types::FpsCap::Display;
        }
    }
    ui.add_space(6.0);
    ui.label(
        egui::RichText::new(t!("game.adv_fps"))
            .size(13.0)
            .color(TEXT2),
    );
    use peerparty_rt::launch_types::FpsCap;
    let fps_vals: [FpsCap; 8] = [
        FpsCap::Display,
        FpsCap::Divisor(2),
        FpsCap::Divisor(3),
        FpsCap::Fixed(30),
        FpsCap::Fixed(40),
        FpsCap::Fixed(60),
        FpsCap::Fixed(90),
        FpsCap::Fixed(120),
    ];
    let fps_labels: Vec<String> = vec![
        t!("game.adv_fps_display").to_string(),
        t!("game.adv_fps_div", d = 2),
        t!("game.adv_fps_div", d = 3),
        t!("game.adv_fps_n", n = 30),
        t!("game.adv_fps_n", n = 40),
        t!("game.adv_fps_n", n = 60),
        t!("game.adv_fps_n", n = 90),
        t!("game.adv_fps_n", n = 120),
    ];
    let mut fi = fps_vals.iter().position(|&v| v == o.split_fps).unwrap_or(0);
    if widgets::stepper(ui, "split-fps", &fps_labels, &mut fi, ui.available_width()).changed()
        && let Some(&val) = fps_vals.get(fi)
    {
        o.split_fps = val;
        if o.split_fps.sync_divisor() > 1 {
            o.split.split_no_sync = false;
        }
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_fps_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
}

fn advanced_split_render_scale(ui: &mut egui::Ui, o: &mut GameOptions) {
    ui.label(
        egui::RichText::new(t!("game.adv_render_scale"))
            .size(13.0)
            .color(TEXT2),
    );
    let scale_vals: [u8; 8] = [
        peerparty_protocol::session::RENDER_SCALE_AUTO,
        100,
        85,
        75,
        67,
        50,
        40,
        33,
    ];
    let scale_labels: Vec<String> = vec![
        t!("shell.fps_auto").to_string(),
        t!("game.adv_render_scale_native").to_string(),
        "85%".into(),
        "75%".into(),
        "67%".into(),
        "50%".into(),
        "40%".into(),
        "33%".into(),
    ];
    let cur_scale = o.effective_split_render_scale();
    let mut rsci = scale_vals.iter().position(|&v| v == cur_scale).unwrap_or(1);
    if widgets::stepper(
        ui,
        "split-render-scale",
        &scale_labels,
        &mut rsci,
        ui.available_width(),
    )
    .changed()
        && let Some(&val) = scale_vals.get(rsci)
    {
        o.split_render_scale = val;
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_render_scale_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
}

fn advanced_split_stagger_and_compositor(ui: &mut egui::Ui, o: &mut GameOptions) {
    ui.label(
        egui::RichText::new(t!("game.adv_stagger"))
            .size(13.0)
            .color(TEXT2),
    );
    let stagger_vals = ["", "0", "5", "10", "15", "20", "30"];
    let stagger_labels: Vec<String> = vec![
        t!("game.adv_stagger_smart").to_string(),
        t!("game.adv_stagger_none").to_string(),
        t!("common.seconds", n = 5),
        t!("common.seconds", n = 10),
        t!("common.seconds", n = 15),
        t!("common.seconds", n = 20),
        t!("common.seconds", n = 30),
    ];
    let mut si = stagger_vals
        .iter()
        .position(|v| *v == o.split_stagger)
        .unwrap_or(0);
    if widgets::stepper(
        ui,
        "split-stagger",
        &stagger_labels,
        &mut si,
        ui.available_width(),
    )
    .changed()
        && let Some(&val) = stagger_vals.get(si)
    {
        o.split_stagger = val.to_string();
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_stagger_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    ui.add_space(6.0);
    ui.label(
        egui::RichText::new(t!("game.adv_compositor"))
            .size(13.0)
            .color(TEXT2),
    );
    let mut how = match o.compositor.as_str() {
        "dwm" => "dwm",
        "pixels" => "pixels",
        _ => "",
    };
    let opts = [
        ("", t!("game.adv_compositor_frames")),
        ("dwm", t!("game.adv_compositor_windows")),
        ("pixels", t!("game.adv_compositor_pixels")),
    ];
    ui.push_id("compositor", |ui| {
        if widgets::segmented(ui, &mut how, &opts) {
            o.compositor = how.to_string();
        }
    });
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.adv_compositor_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
}

/// A split-screen fitting method's name on the game page (`catalog::SCREEN_METHODS`).
fn screen_method_label(id: &str) -> &'static str {
    match id {
        "guess" => t!("game.screen_guess"),
        "learned" => t!("game.screen_learned"),
        "unity" => t!("game.screen_unity"),
        "unity_setres" => t!("game.screen_unity_setres"),
        "unreal" => t!("game.screen_unreal"),
        "options_txt" => t!("game.screen_options_txt"),
        "modes" => t!("game.screen_modes"),
        "screen_size" => t!("game.screen_screen_size"),
        "windowed" => t!("game.screen_windowed"),
        "swapchain_fit" => t!("game.screen_swapchain_fit"),
        "exclusive_fit" => t!("game.screen_exclusive_fit"),
        "frame_fit" => t!("game.screen_frame_fit"),
        "display_change" => t!("game.screen_display_change"),
        "dpi" => t!("game.screen_dpi"),
        _ => "",
    }
}

/// Split screen's ways of fitting the game's resolution, window and mouse to its pane,
/// each with a switch (all on by default; off puts it in `screen_off`), to find which a
/// game needs by trying them one at a time.
fn screen_methods(ui: &mut egui::Ui, o: &mut GameOptions) {
    widgets::section(ui, t!("game.screen_title"));
    ui.add(
        egui::Label::new(
            egui::RichText::new(t!("game.screen_sub"))
                .size(12.0)
                .color(TEXT3),
        )
        .wrap(),
    );
    ui.add_space(4.0);
    for &id in peerparty_protocol::catalog::SCREEN_METHODS {
        let mut on = !o.screen_off.iter().any(|s| s.eq_ignore_ascii_case(id));
        let changed = ui
            .horizontal(|ui| {
                let c = widgets::switch(ui, &mut on).changed();
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(screen_method_label(id))
                            .size(13.0)
                            .color(if on { TEXT2 } else { TEXT3 }),
                    )
                    .wrap(),
                );
                c
            })
            .inner;
        if changed {
            o.screen_off.retain(|s| !s.eq_ignore_ascii_case(id));
            if !on {
                o.screen_off.push(id.to_string());
            }
        }
    }
    if !o.screen_off.is_empty() {
        ui.add_space(4.0);
        if widgets::button(ui, None, t!("game.screen_all_on"), Kind::Ghost).clicked() {
            o.screen_off.clear();
        }
    }
}

/// Why a service's mode doesn't count: its part of PeerParty is turned off for the game
/// (what that costs, as the overlay says it), else None.
fn service_part_off(sdk: &str, skip: &[String]) -> Option<&'static str> {
    let layer = peerparty_protocol::catalog::sdk_entry(sdk)?.layer?;
    if !skip.iter().any(|s| s.eq_ignore_ascii_case(layer)) {
        return None;
    }
    layer_off_effect(layer).or(Some(t!("game.adv_part_off")))
}

/// Anything under a game's Advanced that differs from the recommended.
pub(super) fn advanced_changed(o: &GameOptions) -> bool {
    !o.modes.is_empty()
        || !o.skip.is_empty()
        || !o.screen_off.is_empty()
        || !o.game_key.is_empty()
        || o.has_companion_servers()
        || o.exe.is_some()
        || !o.args.trim().is_empty()
        || !o.compositor.is_empty()
        || !o.split_stagger.is_empty()
        || o.split.split_no_sync
        || o.effective_split_render_scale() != GameOptions::default().effective_split_render_scale()
        || o.split.split_no_upscale
        || o.split_fps != peerparty_rt::launch_types::FpsCap::Display
        || o.split.split_no_vram_budget
        || o.split.split_no_cpu_balance
        || o.solo_compositor
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(
        ctx: &egui::Context,
        events: Vec<egui::Event>,
        o: &mut GameOptions,
    ) -> Vec<egui::Rect> {
        fn switches(shape: &egui::Shape, out: &mut Vec<egui::Rect>) {
            match shape {
                egui::Shape::Rect(r) if r.rect.size() == egui::vec2(42.0, 24.0) => out.push(r.rect),
                egui::Shape::Vec(v) => v.iter().for_each(|s| switches(s, out)),
                _ => {}
            }
        }
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(600.0, 600.0),
            )),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| advanced_window(ui, o));
        out.textures_delta.clear();
        let mut found = Vec::new();
        out.shapes
            .iter()
            .for_each(|s| switches(&s.shape, &mut found));
        found
    }

    #[test]
    fn solo_compositor_switch_toggles_and_counts_as_a_change() {
        let ctx = egui::Context::default();
        let mut o = GameOptions::default();
        assert!(!advanced_changed(&o));
        frame(&ctx, vec![], &mut o);
        let at = frame(&ctx, vec![], &mut o)[0].center();
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for on in [true, false] {
            frame(
                &ctx,
                vec![egui::Event::PointerMoved(at), button(true)],
                &mut o,
            );
            frame(&ctx, vec![button(false)], &mut o);
            assert_eq!(o.solo_compositor, on);
            assert_eq!(advanced_changed(&o), on);
        }
    }
}
