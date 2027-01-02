use std::time::Instant;

use egui::{self, Color32, Pos2, Rect, Stroke, Vec2};

use super::*;
use peerparty_rt::store::Prefs;
use peerparty_ui_kit::fx;
use peerparty_ui_kit::theme::{self, ACCENT, GOOD};

mod chrome;
mod rows;

struct FrameCtx<'a> {
    painter: &'a egui::Painter,
    inner: Rect,
    accent: Color32,
    style: Style,
    narrow: bool,
    replay: bool,
}

impl Overlay {
    /// One frame of the full overlay. `screen` is the game's client area in points.
    pub fn frame(&mut self, ui: &mut egui::Ui, nav: Nav, prefs: &mut Prefs, out: &mut Vec<Cmd>) {
        self.frame_at(ui, nav, prefs, out, Instant::now());
    }

    pub(crate) fn frame_at(
        &mut self,
        ui: &mut egui::Ui,
        mut nav: Nav,
        prefs: &mut Prefs,
        out: &mut Vec<Cmd>,
        now: Instant,
    ) {
        let screen = ui.max_rect();
        // A pass egui runs again (`request_discard` below) is the same frame: its `nav`
        // was already acted on. egui doesn't hand that pass the mouse's events again, and
        // nothing here acts on a click in it either, should that change (a switch would
        // flip back).
        let replay = ui.ctx().current_pass_index() > 0;
        if replay {
            nav = Nav::default();
        }
        let mut rows = std::mem::take(&mut self.rows_buf);
        let (tabs, tab_i) = self.process_frame_nav_at(&mut rows, nav, prefs, out, now);
        let sel_before = self.sel;
        let page_before = page_sig(&self.page);

        // The panel: a lit card over the dimmed game.
        let panel = panel_rect(screen);
        self.panel = Some(panel);
        // A click on the dimmed game around the panel closes the overlay.
        if !replay
            && ui.input(|i| {
                i.pointer.any_pressed()
                    && i.pointer.press_origin().is_some_and(|p| !panel.contains(p))
            })
        {
            out.push(Cmd::Close);
        }
        let painter = ui.painter().clone();
        let accent = self.player_accent();
        self.paint_panel_chrome(&painter, panel, accent);

        let narrow = panel.width() < 460.0;
        let inner = panel.shrink2(Vec2::new(
            if narrow { 16.0 } else { 26.0 },
            if narrow { 14.0 } else { 20.0 },
        ));
        let style = self.glyph_style(prefs);
        let ctx = FrameCtx {
            painter: &painter,
            inner,
            accent,
            style,
            narrow,
            replay,
        };

        self.paint_header(&ctx);
        let tabs_y = self.draw_tabs(ui, &ctx, tabs, tab_i);
        let top = self.draw_crumb_or_caption(ui, &ctx, tabs_y + 46.0);
        let pending_action = self.draw_rows_list(ui, &ctx, &rows, top);
        self.paint_footer(&ctx, &rows);
        self.paint_bottom_plates(&painter, screen, panel, now);

        let page_changed = page_sig(&self.page) != page_before;
        if !page_changed {
            self.sel_key = rows.get(self.sel).filter(|r| r.selectable).map(Row::key);
        }
        rows.clear();
        self.rows_buf = rows;
        if pending_action != Action::None {
            self.act(pending_action, prefs, out);
        }
        // A click or the pointer changed something: egui runs the frame again at once so
        // it shows (the next input may be a while away).
        if pending_action != Action::None || self.sel != sel_before || page_changed {
            ui.ctx().request_discard("the overlay changed");
        }
    }

    fn process_frame_nav_at(
        &mut self,
        rows: &mut Vec<Row>,
        mut nav: Nav,
        prefs: &mut Prefs,
        out: &mut Vec<Cmd>,
        now: Instant,
    ) -> (&'static [Page], usize) {
        // Split screen's tab goes with the session's second player.
        if self.page == Page::SplitScreen && !self.split() {
            self.open(Page::Players, self.invite_mode());
        }
        // The rows are built once a frame, and again only when something this frame
        // changed them (another page opened, a row's action done).
        self.rows_into_at(rows, now);
        self.follow_at(rows, now);
        if self
            .sel_moved
            .is_some_and(|t| now.saturating_duration_since(t) < MOVED_HOLD)
        {
            nav.act.select = false;
            nav.act.second = false;
            nav.act.third = false;
        }
        // Left / right change the selected row's value when it has one, and switch pages
        // otherwise.
        if nav.dir.left || nav.dir.right {
            let changes = rows
                .get(self.sel)
                .is_some_and(|r| r.selectable && r.change.is_some());
            if !changes {
                nav.prev_tab |= nav.dir.left;
                nav.next_tab |= nav.dir.right;
                nav.dir.left = false;
                nav.dir.right = false;
            }
        }
        // Page switching and closing.
        let (page_before, mode_before) = (page_sig(&self.page), self.players_mode);
        let tabs = self.tabs();
        let tab_i = tabs.iter().position(|p| *p == self.page.tab()).unwrap_or(0);
        if nav.close {
            out.push(Cmd::Close);
            return (tabs, tab_i);
        }
        if nav.next_tab || nav.prev_tab {
            let n = tabs.len() as i32;
            let i = (tab_i as i32 + if nav.next_tab { 1 } else { -1 }).rem_euclid(n) as usize;
            if let Some(tab) = tabs.get(i) {
                self.open(tab.clone(), false);
            }
        } else if nav.act.back {
            match self.parent() {
                Some(p) => self.open(p, false),
                None => out.push(Cmd::Close),
            }
        }
        if page_sig(&self.page) != page_before || self.players_mode != mode_before {
            self.rows_into_at(rows, now);
        }
        let (next_sel, scrolled) = move_sel(rows, self.sel, nav.dir.down, nav.dir.up);
        self.sel = next_sel;
        if scrolled {
            self.scroll_to_sel = true;
        }
        // What the buttons do is done before drawing, so this frame already shows it (a
        // new value, the page it opened): frames are only drawn on input.
        let mut nav_action = Action::None;
        if let Some(r) = rows.get(self.sel).filter(|r| r.selectable) {
            if nav.act.select {
                nav_action = r.main;
            } else if nav.act.second {
                nav_action = r.second;
            } else if nav.act.third {
                nav_action = r.third;
            } else if nav.dir.left {
                nav_action = r.change.map(|c| c.0).unwrap_or(Action::None);
            } else if nav.dir.right {
                nav_action = r.change.map(|c| c.1).unwrap_or(Action::None);
            }
        }
        if nav_action != Action::None {
            let out_len_before = out.len();
            self.act(nav_action, prefs, out);
            let closing = out
                .get(out_len_before..)
                .is_some_and(|added| added.iter().any(|c| matches!(c, Cmd::Close)));
            if !closing {
                self.rows_into_at(rows, now);
                self.sel = clamp_sel(rows, self.sel);
            }
        }
        let tab_i = tabs.iter().position(|p| *p == self.page.tab()).unwrap_or(0);
        (tabs, tab_i)
    }

    /// The panel's last rectangle in pixels (x, y, w, h).
    pub fn panel_px(&self, ppp: f32) -> Option<[u32; 4]> {
        let p = self.panel?;
        let r = Rect::from_min_max(
            Pos2::new(p.min.x - 30.0, p.min.y - 30.0),
            Pos2::new(p.max.x + 30.0, p.max.y + 38.0),
        );
        let min_x = (r.min.x * ppp).max(0.0);
        let min_y = (r.min.y * ppp).max(0.0);
        let max_x = (r.max.x * ppp).max(0.0);
        let max_y = (r.max.y * ppp).max(0.0);
        Some([
            min_x as u32,
            min_y as u32,
            (max_x - min_x).max(0.0) as u32,
            (max_y - min_y).max(0.0) as u32,
        ])
    }

    /// The notifications showing now (the ones over go): what they say.
    pub fn toast_list(&mut self) -> Vec<(String, String)> {
        if self.toasts.is_empty() {
            self.next_toast_expire = None;
            return Vec::new();
        }
        self.prune_toasts_at(Instant::now());
        self.toasts
            .iter()
            .map(|t| (t.title.clone(), t.detail.clone()))
            .collect()
    }

    /// Prunes expired notifications and returns `true` when the active list matches
    /// `cached` in order without allocating.
    pub fn toasts_match(&mut self, cached: &[(String, String)]) -> bool {
        if self.toasts.is_empty() {
            self.next_toast_expire = None;
            return cached.is_empty();
        }
        self.prune_toasts_at(Instant::now());
        self.toasts.len() == cached.len()
            && self
                .toasts
                .iter()
                .zip(cached.iter())
                .all(|(t, (title, detail))| t.title == *title && t.detail == *detail)
    }
}

/// Where the panel goes on a screen (both in points).
pub fn panel_rect(screen: Rect) -> Rect {
    let size = Vec2::new(
        (screen.width() * 0.62).clamp(540.0, 920.0),
        (screen.height() * 0.8).clamp(400.0, 700.0),
    );
    // Never bigger than the screen (a split-screen player's small pane): cut off, its
    // footer and Close would be out of reach.
    Rect::from_center_size(screen.center(), size.min(screen.size()))
}

/// The panel's background: its light, gradient and edge. The same every frame, so the
/// host draws it once and keeps it (its lights alone would cost most of a frame).
pub fn background(panel: Rect) -> Vec<egui::Shape> {
    let r = 16.0;
    let top_hi = Rect::from_min_size(
        panel.min + Vec2::new(r, 1.0),
        Vec2::new((panel.width() - 2.0 * r).max(0.0), 1.0),
    );
    vec![
        egui::Shadow {
            offset: [0, 10],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(130),
        }
        .as_shape(panel, r)
        .into(),
        fx::glow_shape(panel, r, ACCENT.gamma_multiply(0.14), 28.0),
        fx::gradient_shape(panel, r, true, &[(0.0, PANEL_TOP), (1.0, PANEL)]),
        fx::spotlight_shape(
            panel,
            r,
            Pos2::new(panel.left() + panel.width() * 0.3, panel.top() + 2.0),
            panel.width() * 0.7,
            ACCENT.gamma_multiply(0.10),
        ),
        egui::Shape::rect_filled(top_hi, 0.5, Color32::from_white_alpha(28)),
        egui::Shape::rect_stroke(
            panel,
            r,
            Stroke::new(1.0, theme::line_strong()),
            egui::StrokeKind::Inside,
        ),
    ]
}

/// Health indicator color for live per-copy FPS / frame-time telemetry:
/// green (>=55 fps or <=18 ms), amber (30-54 fps or <=33.4 ms), red (<30 fps).
pub(crate) fn telemetry_health_color(fps: Option<f32>, frame_ms: Option<f32>) -> Color32 {
    if let Some(f) = fps.filter(|v| v.is_finite()) {
        if f >= 55.0 {
            GOOD
        } else if f >= 30.0 {
            theme::WARN
        } else {
            theme::BAD
        }
    } else if let Some(ms) = frame_ms.filter(|v| v.is_finite()) {
        if ms <= 18.0 {
            GOOD
        } else if ms <= 33.4 {
            theme::WARN
        } else {
            theme::BAD
        }
    } else {
        theme::TEXT3
    }
}

fn page_sig(page: &Page) -> (std::mem::Discriminant<Page>, u64) {
    let disc = std::mem::discriminant(page);
    let id_hash = match page {
        Page::Profile(id) => {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            std::hash::Hash::hash(id, &mut h);
            std::hash::Hasher::finish(&h)
        }
        _ => 0,
    };
    (disc, id_hash)
}

pub(crate) fn clamp_sel(rows: &[Row], sel: usize) -> usize {
    if rows.get(sel).is_some_and(|r| r.selectable) {
        sel
    } else {
        rows.iter().position(|r| r.selectable).unwrap_or(0)
    }
}

pub(crate) fn move_sel(rows: &[Row], sel: usize, down: bool, up: bool) -> (usize, bool) {
    let mut cur = clamp_sel(rows, sel);
    let mut scrolled = false;
    let orig = cur;
    if down
        && let Some(off) = rows
            .get(orig + 1..)
            .and_then(|tail| tail.iter().position(|r| r.selectable))
    {
        cur = orig + 1 + off;
        scrolled = true;
    }
    if up
        && let Some(prev) = rows
            .get(..orig)
            .and_then(|head| head.iter().rposition(|r| r.selectable))
    {
        cur = prev;
        scrolled = true;
    }
    (cur, scrolled)
}

/// Formatted live telemetry string for the header status pill (e.g. `"60 FPS · 16.6 ms"`).
pub(crate) fn telemetry_text(fps: Option<f32>, frame_ms: Option<f32>) -> Option<String> {
    match (
        fps.filter(|v| v.is_finite()),
        frame_ms.filter(|v| v.is_finite()),
    ) {
        (Some(f), Some(ms)) => Some(format!("{:.0} FPS · {:.1} ms", f.max(0.0), ms.max(0.0))),
        (Some(f), None) => Some(format!("{:.0} FPS", f.max(0.0))),
        (None, Some(ms)) => Some(format!("{:.1} ms", ms.max(0.0))),
        (None, None) => None,
    }
}

pub(super) const PENDING_BADGES: [&str; 17] = [
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16",
];

type BrandGalleyCache = (bool, u32, u64, std::sync::Arc<egui::Galley>);

pub(super) fn cached_brand_galley(
    painter: &egui::Painter,
    narrow: bool,
) -> std::sync::Arc<egui::Galley> {
    let ppp_bits = painter.ctx().pixels_per_point().to_bits();
    let font_gen = peerparty_ui_kit::theme::font_gen();
    let id = egui::Id::unique("overlay-brand-galley-cache");
    if let Some(hit) = painter.ctx().data_mut(|d| {
        d.get_temp_mut_or_insert_with::<Option<BrandGalleyCache>>(id, || None)
            .as_ref()
            .filter(|(n, p, fg, _)| *n == narrow && *p == ppp_bits && *fg == font_gen)
            .map(|(_, _, _, g)| std::sync::Arc::clone(g))
    }) {
        return hit;
    }
    let gal = painter.layout_no_wrap(
        "PeerParty".to_owned(),
        peerparty_ui_kit::theme::strong(if narrow { 11.0 } else { 12.0 }),
        Color32::PLACEHOLDER,
    );
    painter.ctx().data_mut(|d| {
        *d.get_temp_mut_or_insert_with::<Option<BrandGalleyCache>>(id, || None) =
            Some((narrow, ppp_bits, font_gen, std::sync::Arc::clone(&gal)));
    });
    gal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_px_clamps_origin_before_size() {
        let mut o = Overlay::new("Sample".into());
        assert_eq!(o.panel_px(1.5), None);
        o.panel = Some(Rect::from_min_max(
            Pos2::new(10.0, 5.0),
            Pos2::new(110.0, 65.0),
        ));
        // Padded rect is (-20, -25) to (140, 103); clamped origin is (0, 0).
        assert_eq!(o.panel_px(1.0), Some([0, 0, 140, 103]));
        assert_eq!(o.panel_px(2.0), Some([0, 0, 280, 206]));
    }

    #[test]
    fn close_with_tab_switch_does_not_mutate_page() {
        let mut o = Overlay::new("Sample".into());
        let initial_page = o.page.clone();
        let mut prefs = Prefs::default();
        let mut out = Vec::new();
        let nav = Nav {
            close: true,
            next_tab: true,
            ..Nav::default()
        };
        let mut rows = Vec::new();
        o.process_frame_nav_at(&mut rows, nav, &mut prefs, &mut out, Instant::now());
        assert_eq!(o.page, initial_page);
        assert!(out.iter().any(|c| matches!(c, Cmd::Close)));
    }

    #[test]
    fn tab_switch_with_back_does_not_close_overlay() {
        let mut o = Overlay::new("Sample".into());
        let initial_page = o.page.clone();
        let mut prefs = Prefs::default();
        let mut out = Vec::new();
        let mut nav = Nav {
            next_tab: true,
            ..Nav::default()
        };
        nav.act.back = true;
        let mut rows = Vec::new();
        o.process_frame_nav_at(&mut rows, nav, &mut prefs, &mut out, Instant::now());
        assert_ne!(o.page, initial_page);
        assert!(!out.iter().any(|c| matches!(c, Cmd::Close)));
    }
}
