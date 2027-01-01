use super::*;

#[test]
fn pill_galley_cache_hits_and_invalidates_on_ppp_and_text() {
    let ctx = egui::Context::default();
    let id = egui::Id::unique("test-pill-galley");
    let font = theme::strong(11.0);
    let mut first = None;
    let mut second = None;
    let mut other = None;
    ctx.run_ui(egui::RawInput::default(), |ui| {
        first = Some(cached_pill_galley(
            ui.ctx(),
            ui.painter(),
            id,
            "M1",
            font.clone(),
        ));
        second = Some(cached_pill_galley(
            ui.ctx(),
            ui.painter(),
            id,
            "M1",
            font.clone(),
        ));
        other = Some(cached_pill_galley(
            ui.ctx(),
            ui.painter(),
            id,
            "M2",
            font.clone(),
        ));
    })
    .textures_delta
    .clear();
    if let (Some(a), Some(b), Some(c)) = (first.as_ref(), second.as_ref(), other.as_ref()) {
        assert!(std::sync::Arc::ptr_eq(a, b));
        assert!(!std::sync::Arc::ptr_eq(a, c));
    } else {
        panic!("expected cached pill galleys to be produced");
    }

    ctx.set_pixels_per_point(2.0);
    let mut scaled = None;
    ctx.run_ui(egui::RawInput::default(), |ui| {
        scaled = Some(cached_pill_galley(
            ui.ctx(),
            ui.painter(),
            id,
            "M2",
            font.clone(),
        ));
    })
    .textures_delta
    .clear();
    if let (Some(c), Some(s)) = (other.as_ref(), scaled.as_ref()) {
        assert!(!std::sync::Arc::ptr_eq(c, s));
    } else {
        panic!("expected scaled pill galley to be produced");
    }

    theme::install_fonts(&ctx);
    let mut refonted = None;
    ctx.run_ui(egui::RawInput::default(), |ui| {
        refonted = Some(cached_pill_galley(
            ui.ctx(),
            ui.painter(),
            id,
            "M2",
            font.clone(),
        ));
    })
    .textures_delta
    .clear();
    if let (Some(s), Some(rf)) = (scaled.as_ref(), refonted.as_ref()) {
        assert!(!std::sync::Arc::ptr_eq(s, rf));
    } else {
        panic!("expected refonted pill galley to be produced");
    }
}

#[test]
fn placeholder_galley_cache_hits_and_invalidates_on_width() {
    let ctx = egui::Context::default();
    let mut g1 = None;
    let mut g2 = None;
    let mut g3 = None;
    ctx.run_ui(egui::RawInput::default(), |ui| {
        let p = ui.painter();
        g1 = Some(cached_placeholder_galley(
            ui.ctx(),
            p,
            "Player 1 Placeholder",
            13.0,
            240.0,
        ));
        g2 = Some(cached_placeholder_galley(
            ui.ctx(),
            p,
            "Player 1 Placeholder",
            13.0,
            240.0,
        ));
        g3 = Some(cached_placeholder_galley(
            ui.ctx(),
            p,
            "Player 1 Placeholder",
            13.0,
            40.0,
        ));
    })
    .textures_delta
    .clear();
    if let (Some(a), Some(b), Some(c)) = (g1.as_ref(), g2.as_ref(), g3.as_ref()) {
        assert!(std::sync::Arc::ptr_eq(a, b));
        assert!(!std::sync::Arc::ptr_eq(a, c));
    } else {
        panic!("expected cached placeholder galleys");
    }
}
