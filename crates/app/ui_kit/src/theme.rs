//! The look the launcher window and the overlay share: colours, type sizes, the fonts,
//! and whether lighting and animations are on.
//!
//! Neutrals lean slightly blue so the accent light reads warm against them; the accent
//! is a clear blue with a violet partner for gradients. Text never sits on pure black.

use peerparty_base::sync::Mutex;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use egui::{self, Color32, CornerRadius, FontFamily, FontId, Stroke, vec2};

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// Primary window background color.
pub const BG: Color32 = rgb(0x0d, 0x0e, 0x12);
/// Sidebar and top-bar background color.
pub const SIDEBAR: Color32 = rgb(0x11, 0x12, 0x17);
/// Elevated surface background color (modals, popups, panels).
pub const SURFACE: Color32 = rgb(0x15, 0x17, 0x1d);
/// Default card background color.
pub const CARD: Color32 = rgb(0x1b, 0x1d, 0x25);
/// Highlighted/elevated card background color.
pub const CARD_HI: Color32 = rgb(0x23, 0x26, 0x30);
/// Card background color on pointer hover.
pub const CARD_HOVER: Color32 = rgb(0x2c, 0x30, 0x3c);
/// Input field and recessed well background color.
pub const FIELD: Color32 = rgb(0x0f, 0x10, 0x15);
/// Primary foreground text color.
pub const TEXT: Color32 = rgb(0xee, 0xf0, 0xf6);
/// Secondary foreground text color.
pub const TEXT2: Color32 = rgb(0xb2, 0xb8, 0xca);
/// Muted tertiary text and placeholder color.
pub const TEXT3: Color32 = rgb(0x87, 0x8e, 0xa4);
/// Primary brand accent blue.
pub const ACCENT: Color32 = rgb(0x5b, 0x8d, 0xff);
/// Brightened accent blue for highlights and focus states.
pub const ACCENT_HI: Color32 = rgb(0x86, 0xab, 0xff);
/// Secondary violet accent paired with [`ACCENT`] in gradients.
pub const VIOLET: Color32 = rgb(0x9a, 0x72, 0xff);
/// Positive/connected status color.
pub const GOOD: Color32 = rgb(0x3d, 0xd6, 0x9a);
/// Warning/attention status color.
pub const WARN: Color32 = rgb(0xff, 0xbe, 0x55);
/// Error/destructive status color.
pub const BAD: Color32 = rgb(0xff, 0x70, 0x70);

/// Distinct accent colors per player slot (scales seamlessly to 16 players).
pub const PLAYER_COLORS: [Color32; 16] = [
    Color32::from_rgb(82, 146, 255),  // P1: blue
    Color32::from_rgb(52, 211, 153),  // P2: emerald
    Color32::from_rgb(251, 191, 36),  // P3: amber
    Color32::from_rgb(167, 139, 250), // P4: violet
    Color32::from_rgb(244, 114, 182), // P5: pink
    Color32::from_rgb(56, 189, 248),  // P6: sky
    Color32::from_rgb(251, 146, 60),  // P7: orange
    Color32::from_rgb(163, 230, 53),  // P8: lime
    Color32::from_rgb(248, 113, 113), // P9: rose
    Color32::from_rgb(45, 212, 191),  // P10: teal
    Color32::from_rgb(192, 132, 252), // P11: purple
    Color32::from_rgb(250, 204, 21),  // P12: yellow
    Color32::from_rgb(129, 140, 248), // P13: indigo
    Color32::from_rgb(74, 222, 128),  // P14: green
    Color32::from_rgb(251, 113, 133), // P15: coral
    Color32::from_rgb(34, 211, 238),  // P16: cyan
];

/// Short slot label for player `index` (`"P1"`..=`"P16"`, falling back to `"P{n}"`).
pub fn player_label(index: usize) -> std::borrow::Cow<'static, str> {
    const LABELS: [&str; 16] = [
        "P1", "P2", "P3", "P4", "P5", "P6", "P7", "P8", "P9", "P10", "P11", "P12", "P13", "P14",
        "P15", "P16",
    ];
    LABELS.get(index).copied().map_or_else(
        || std::borrow::Cow::Owned(format!("P{}", index + 1)),
        std::borrow::Cow::Borrowed,
    )
}

/// Short label for monitor `index` (`"M1"`..=`"M8"`, falling back to `"M{n}"`).
pub fn monitor_label(index: usize) -> std::borrow::Cow<'static, str> {
    const LABELS: [&str; 8] = ["M1", "M2", "M3", "M4", "M5", "M6", "M7", "M8"];
    LABELS.get(index).copied().map_or_else(
        || std::borrow::Cow::Owned(format!("M{}", index + 1)),
        std::borrow::Cow::Borrowed,
    )
}

/// Hairlines: card borders and separators.
pub fn line() -> Color32 {
    Color32::from_white_alpha(16)
}

/// Stronger hairline border color for hovered or emphasized edges.
pub fn line_strong() -> Color32 {
    Color32::from_white_alpha(28)
}

/// Small corner radius (in logical points).
pub const R_SM: u8 = 6;
/// Medium corner radius (in logical points).
pub const R_MD: u8 = 10;
/// Large corner radius (in logical points).
pub const R_LG: u8 = 14;

static EFFECTS: AtomicBool = AtomicBool::new(true);

/// Lighting and animations: the player's setting and Windows' "Animation effects".
pub fn effects() -> bool {
    EFFECTS.load(Ordering::Relaxed)
}

/// Enables or disables UI lighting and animations (still gated by system reduced-motion).
pub fn set_effects(on: bool) {
    EFFECTS.store(
        on && crate::sys_fonts::animations_enabled(),
        Ordering::Relaxed,
    );
}

/// How long transitions take (none with effects off).
pub fn anim_time() -> f32 {
    if effects() { 0.16 } else { 0.0 }
}

/// A value easing to `on` (1) or off (0) over a short transition; repaints only while it
/// moves.
pub fn anim(ctx: &egui::Context, id: egui::Id, on: bool) -> f32 {
    ctx.animate_bool_with_time_and_easing(id, on, anim_time(), egui::emath::easing::cubic_out)
}

/// Returns the named semibold [`FontFamily`].
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// Returns the named icon [`FontFamily`].
pub fn icons() -> FontFamily {
    FontFamily::Name("icons".into())
}

/// Returns the regular proportional font at `size` logical points.
pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// Returns the semibold font at `size` logical points.
pub fn strong(size: f32) -> FontId {
    FontId::new(size, semibold())
}

static ICON_FONT: AtomicBool = AtomicBool::new(false);
static FONT_GEN: AtomicU64 = AtomicU64::new(0);

/// Monotonic generation bumped whenever [`install_fonts`] replaces the font atlas.
pub fn font_gen() -> u64 {
    FONT_GEN.load(Ordering::Acquire)
}

/// Whether the icon font was found (`icons` draws simple shapes without it).
pub fn have_icon_font() -> bool {
    ICON_FONT.load(Ordering::Relaxed)
}

const MAX_FONT_BYTES: u64 = 64 << 20;

fn load(f: &crate::sys_fonts::FontFile) -> Option<egui::FontData> {
    use std::io::Read;
    let file = std::fs::File::open(&f.path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_FONT_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_FONT_BYTES) as usize);
    file.take(MAX_FONT_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_FONT_BYTES {
        return None;
    }
    let mut d = egui::FontData::from_owned(bytes);
    d.index = f.index;
    Some(d)
}

/// The system's interface fonts (egui's own aren't built in: they were most of a
/// megabyte of the exe), a semibold family, a monospace one and the icon font, each
/// family falling back on the regular face; any other script's font, or a symbol's, is
/// found the first time a character needs it. A character nothing has shows as a box.
/// Called again when the language changes (the provider stays).
pub fn install_fonts(ctx: &egui::Context) {
    let sys = crate::sys_fonts::ui_fonts();
    let mut defs = egui::FontDefinitions::empty();
    let mut proportional = Vec::new();
    if let Some(d) = sys.regular.as_ref().and_then(load) {
        defs.font_data.insert("ui".into(), Arc::new(d));
        proportional.push("ui".to_string());
    }
    let mut bold = proportional.clone();
    if let Some(d) = sys.semibold.as_ref().and_then(load) {
        defs.font_data.insert("ui-semibold".into(), Arc::new(d));
        bold.insert(0, "ui-semibold".into());
    }
    let mut mono = proportional.clone();
    if let Some(d) = sys.mono.as_ref().and_then(load) {
        defs.font_data.insert("ui-mono".into(), Arc::new(d));
        mono.insert(0, "ui-mono".into());
    }
    let mut icon_family = proportional.clone();
    if let Some(d) = sys.icons.as_ref().and_then(load) {
        defs.font_data.insert("ui-icons".into(), Arc::new(d));
        icon_family.insert(0, "ui-icons".into());
        ICON_FONT.store(true, Ordering::Relaxed);
    }
    defs.families.insert(FontFamily::Proportional, proportional);
    defs.families.insert(FontFamily::Monospace, mono);
    defs.families.insert(semibold(), bold);
    defs.families.insert(icons(), icon_family);
    ctx.set_fonts(defs);
    FONT_GEN.fetch_add(1, Ordering::Release);
    let once = egui::Id::unique("peerparty-font-provider");
    if ctx.data(|d| d.get_temp::<bool>(once)).is_some() {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(once, true));
    // Each font file is read once and handed to every family that asks for it (egui asks
    // once per family and character, and keeps what it gets in that family's chain).
    let loaded: Mutex<HashMap<PathBuf, Option<egui::FontData>>> = Mutex::new(HashMap::new());
    ctx.add_font_provider(Arc::new(
        move |req: &egui::FallbackRequest<'_>| -> Option<egui::FontInsert> {
            let c = req.cluster.chars().next()?;
            let f = crate::sys_fonts::fallback_font(c, peerparty_rt::i18n::font_lang())?;
            let data = loaded
                .lock()
                .entry(f.path.clone())
                .or_insert_with(|| load(&f))
                .clone()?;
            let name = format!("fallback-{}", f.path.file_name()?.to_string_lossy());
            let families = [
                FontFamily::Proportional,
                semibold(),
                FontFamily::Monospace,
                icons(),
            ]
            .into_iter()
            .map(|family| egui::InsertFontFamily {
                family,
                priority: egui::FontPriority::Lowest,
            })
            .collect();
            Some(egui::FontInsert::new(&name, data, families))
        },
    ));
}

/// egui's own widgets (text fields, menus, scroll bars, tooltips) in the same look.
pub fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.window_stroke = Stroke::new(1.0, line_strong());
    v.window_corner_radius = CornerRadius::same(R_MD);
    v.menu_corner_radius = CornerRadius::same(R_MD);
    v.extreme_bg_color = FIELD;
    v.faint_bg_color = CARD;
    v.code_bg_color = FIELD;
    v.selection.bg_fill = ACCENT.gamma_multiply(0.45);
    v.selection.stroke = Stroke::new(1.0, ACCENT_HI);
    v.hyperlink_color = ACCENT_HI;
    v.warn_fg_color = WARN;
    v.error_fg_color = BAD;
    v.popup_shadow = egui::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(140),
    };
    v.window_shadow = v.popup_shadow;
    for (w, fill, text) in [
        (&mut v.widgets.noninteractive, SURFACE, TEXT2),
        (&mut v.widgets.inactive, CARD, TEXT),
        (&mut v.widgets.hovered, CARD_HI, TEXT),
        (&mut v.widgets.active, CARD_HI, TEXT),
        (&mut v.widgets.open, CARD_HI, TEXT),
    ] {
        w.corner_radius = CornerRadius::same(R_SM);
        w.weak_bg_fill = fill;
        w.bg_fill = fill;
        w.fg_stroke = Stroke::new(1.0, text);
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, line());
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, line());
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, line_strong());
    v.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    ctx.set_visuals_of(egui::Theme::Dark, v);
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.interact_size.y = 30.0;
        s.spacing.scroll = egui::style::ScrollStyle::floating();
        s.animation_time = anim_time();
        for (ts, size) in [
            (egui::TextStyle::Body, 14.0),
            (egui::TextStyle::Button, 14.0),
            (egui::TextStyle::Small, 12.0),
            (egui::TextStyle::Heading, 24.0),
            (egui::TextStyle::Monospace, 13.0),
        ] {
            if let Some(f) = s.text_styles.get_mut(&ts) {
                f.size = size;
            }
        }
    });
}

/// `a` to `b` by `t` (0 to 1), in gamma space (what the eye reads as even steps on screen).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        l(a.r(), b.r()),
        l(a.g(), b.g()),
        l(a.b(), b.b()),
        l(a.a(), b.a()),
    )
}

/// A muted colour from a name, so games without art still look apart.
pub fn tint_for(name: &str) -> Color32 {
    let h = name
        .bytes()
        .fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
    let hue = (h % 360) as f32 / 360.0;
    Color32::from(egui::ecolor::Hsva::new(hue, 0.50, 0.24, 1.0))
}

/// The colour a picture glows with: its pixels' average, weighted toward the vivid ones,
/// brightened to a light's strength.
pub fn glow_of(pixels: &[u8]) -> Option<Color32> {
    let (mut r, mut g, mut b, mut w) = (0f32, 0f32, 0f32, 0f32);
    for p in pixels.as_chunks::<4>().0 {
        if p[3] < 128 {
            continue;
        }
        let (pr, pg, pb) = (p[0] as f32, p[1] as f32, p[2] as f32);
        let max = pr.max(pg).max(pb);
        let min = pr.min(pg).min(pb);
        let sat = if max > 0.0 { (max - min) / max } else { 0.0 };
        let weight = 0.15 + sat * sat * (max / 255.0);
        r += pr * weight;
        g += pg * weight;
        b += pb * weight;
        w += weight;
    }
    if w == 0.0 {
        return None;
    }
    let c = Color32::from_rgb((r / w) as u8, (g / w) as u8, (b / w) as u8);
    let mut hsva = egui::ecolor::Hsva::from(c);
    hsva.v = hsva.v.max(0.75);
    hsva.s = (hsva.s * 1.2).clamp(0.25, 0.85);
    Some(Color32::from(hsva))
}
