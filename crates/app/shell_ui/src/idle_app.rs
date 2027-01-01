//! `eframe::App` and top-level frame lifecycle for [`IdleShellUi`], kept above `desktop`
//! so `desktop::chrome` never imports `crate::app`.

use eframe::egui::{self, Margin};

use crate::app::IdleShellUi;
use crate::types::ShellTab;
use peerparty_input::pad;
use peerparty_ui_kit::theme::{self, SIDEBAR};
use peerparty_ui_kit::{nav, shell_chrome, widgets};

impl IdleShellUi {
    pub(crate) fn sync_desktop_tab_anim(&mut self) {
        if let Some(next) = self.desktop_mut().views.pending_tab_switch.take() {
            self.switch_tab(next, false);
        }
    }

    /// Preprocesses raw input events, updates pointer/pad mode, and polls controller navigation.
    pub fn prepare_raw_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // Complete post-`end_pass` focus-delta haptics from the previous frame before this
        // frame's controller step can re-arm it.
        let (reset_pointer, mut pad_mode) = {
            let d = self.desktop_mut();
            let reset = std::mem::take(&mut d.nav.reset_idle_pointer);
            if std::mem::take(&mut d.nav.nav_haptic_armed)
                && d.settings.prefs.ui.haptics
                && ctx.memory(|m| m.focused()) != d.nav.nav_prev_focus
            {
                d.nav.pads.pulse(pad::Haptic::Tick);
            }
            (reset, d.nav.pad_mode)
        };
        if reset_pointer {
            self.reset_idle_pointer();
        }
        // The pointer hides the focus ring; the keyboard and controller show it.
        self.process_idle_raw_events(raw, &mut pad_mode);
        self.desktop_mut()
            .finish_raw_input_controller(ctx, raw, pad_mode);
        self.sync_desktop_tab_anim();
    }

    /// Advances non-UI background state and syncs pending tab transition animations.
    pub fn step_logic(&mut self, ctx: &egui::Context) {
        self.desktop_mut().step_logic_inner(ctx);
        self.sync_desktop_tab_anim();
    }

    /// Renders a single desktop/idle shell frame including top bar, active tab, and modals.
    pub fn draw_frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let (modal_open, pad_mode) = self.desktop().frame_modal_and_pad_mode();
        widgets::set_pad_mode(&ctx, pad_mode);
        if !widgets::nav_mode(&ctx) || ctx.memory(|m| m.focused()).is_none() {
            widgets::reset_focus_scroll(&ctx);
        }
        let popup_open = egui::Popup::is_any_open(&ctx);
        let enter = self.handle_frame_shortcuts(&ctx, modal_open, popup_open);

        egui::Panel::top("unified-nav")
            .resizable(false)
            .exact_size(52.0)
            .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                nav::scope(ui, "app-top-bar", |ui| self.unified_top_bar(ui));
            });
        let active_scope = match self.desktop().views.current {
            ShellTab::Library => "app-library",
            ShellTab::Players => "app-together",
            _ => "app-settings",
        };
        nav::bridge_down(&ctx, "app-top-bar", active_scope);
        egui::Panel::bottom("hints")
            .exact_size(shell_chrome::BOTTOM_BAR_H)
            .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                self.bottom_bar(ui);
            });

        let (view_ease, view_slide) = self.view_transition_state(&ctx);
        self.desktop_mut()
            .draw_frame_body(ui, &ctx, view_ease, view_slide, enter);
        self.sync_desktop_tab_anim();
    }

    fn handle_frame_shortcuts(
        &mut self,
        ctx: &egui::Context,
        modal_open: bool,
        popup_open: bool,
    ) -> bool {
        let typing = widgets::focused_is_text_edit(ctx);
        let (cur_tab, can_rescan) = {
            let d = self.desktop();
            (d.views.current, !d.lib.scanning)
        };
        self.tab = cur_tab;
        let shortcuts = self.handle_idle_shortcuts(ctx, modal_open, popup_open, typing, can_rescan);
        let enter = self
            .desktop_mut()
            .apply_frame_shortcuts(ctx, modal_open, popup_open, typing, shortcuts);
        self.sync_desktop_tab_anim();
        enter
    }

    fn view_transition_state(&mut self, ctx: &egui::Context) -> (f32, f32) {
        self.tab_transition(ctx, theme::effects())
    }
}

impl eframe::App for IdleShellUi {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.prepare_raw_input(ctx, raw);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.step_logic(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw_frame(ui);
    }
}
