pub use peerparty_gfx::render::{Renderer, cursor_shapes};

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, Pos2};
    use peerparty_overlay::{self as ui, GameState, Nav, NavAct, NavDir, Overlay, Page};
    use peerparty_rt::store::Prefs;

    fn state() -> GameState {
        GameState::from_json(&serde_json::json!({
            "t": "state",
            "me": {"id": "aa", "name": "Kim"},
            "peers": [
                {"id": "bb", "name": "Sam", "with_me": true, "ip": "192.168.1.20", "via": "lan"},
                {"id": "cc", "name": "Alex", "status": "In the menus", "ip": "192.168.1.31", "via": "lan"},
                {"id": "dd", "name": "Pat", "via": "room"}
            ],
            "pending": [{"id": 3, "from": "cc", "name": "Alex", "kind": "invited you"}],
            "can_invite": true,
            "lan_unreachable": 0,
            "sdks": ["Eos"],
            "internet": [{"mode": "room", "online": true, "nat": "hole-punch friendly", "peers": [{"name": "Pat", "rtt_ms": 23}]}]
        }))
    }

    /// One step of input for the overlay.
    enum Step {
        Nav(Nav),
        Move(egui::Pos2),
    }

    /// A run of frames drawn the fast way (only what changed, the pointer on its own)
    /// gives the same pixels as drawing each frame whole, and the fast frames are fast.
    #[test]
    fn partial_frames_match_whole_ones() {
        peerparty_ui_kit::theme::set_effects(true);
        let (w, h, ppp) = (2560usize, 1440usize, 1.6f32);
        let ctx = egui::Context::default();
        peerparty_ui_kit::theme::install_fonts(&ctx);
        ctx.set_pixels_per_point(ppp);
        let whole_ctx = egui::Context::default();
        peerparty_ui_kit::theme::install_fonts(&whole_ctx);
        whole_ctx.set_pixels_per_point(ppp);
        let mut fast = Renderer::default();
        fast.resize(w, h);
        let mut whole = Renderer::default();
        whole.resize(w, h);
        let mut o = Overlay::new("Sample Game".into());
        o.state = state();
        o.paints_background = false;
        o.open(Page::Players, false);
        let mut o2 = Overlay::new("Sample Game".into());
        o2.state = state();
        o2.paints_background = false;
        o2.open(Page::Players, false);
        let (mut prefs, mut prefs2) = (Prefs::default(), Prefs::default());
        let screen = egui::vec2(w as f32 / ppp, h as f32 / ppp);
        let down = Nav {
            dir: NavDir {
                down: true,
                ..NavDir::default()
            },
            ..Nav::default()
        };
        let mut steps = vec![Step::Nav(Nav::default()), Step::Nav(Nav::default())];
        for _ in 0..3 {
            steps.push(Step::Nav(down));
        }
        steps.push(Step::Move(egui::pos2(screen.x * 0.5, screen.y * 0.45)));
        steps.push(Step::Move(egui::pos2(
            screen.x * 0.5 + 3.0,
            screen.y * 0.45 + 2.0,
        )));
        steps.push(Step::Move(egui::pos2(screen.x * 0.5, screen.y * 0.62)));
        steps.push(Step::Nav(Nav {
            next_tab: true,
            ..Nav::default()
        }));
        steps.push(Step::Nav(down));
        steps.push(Step::Nav(Nav {
            next_tab: true,
            ..Nav::default()
        }));
        steps.push(Step::Nav(Nav {
            next_tab: true,
            ..Nav::default()
        }));
        for _ in 0..4 {
            steps.push(Step::Nav(down));
        }
        // The controller-button pictures, round and back.
        for _ in 0..4 {
            steps.push(Step::Nav(Nav {
                dir: NavDir {
                    right: true,
                    ..NavDir::default()
                },
                ..Nav::default()
            }));
        }
        steps.push(Step::Nav(Nav {
            dir: NavDir {
                up: true,
                ..NavDir::default()
            },
            ..Nav::default()
        }));
        steps.push(Step::Nav(Nav {
            act: NavAct {
                select: true,
                ..NavAct::default()
            },
            ..Nav::default()
        }));
        let mut cursor: Option<egui::Pos2> = None;
        let mut slowest = std::time::Duration::ZERO;
        let mut total = std::time::Duration::ZERO;
        for (i, step) in steps.iter().enumerate() {
            let (nav, events) = match step {
                Step::Nav(n) => (*n, vec![]),
                Step::Move(p) => {
                    cursor = Some(*p);
                    (Nav::default(), vec![egui::Event::PointerMoved(*p)])
                }
            };
            let input = |events: Vec<egui::Event>| egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
                time: Some(i as f64 * 0.1),
                events,
                ..Default::default()
            };
            let t = std::time::Instant::now();
            let mut rects = Vec::new();
            fast.pointer_off(&mut rects);
            let mut cmds = Vec::new();
            let out = ctx.run_ui(input(events.clone()), |ui| {
                o.frame(ui, nav, &mut prefs, &mut cmds);
            });
            let icon = out.platform_output.cursor_icon;
            fast.draw(&ctx, out, |s| ui::background(ui::panel_rect(s)), &mut rects);
            if let Some(c) = cursor {
                fast.pointer_on(&ctx, c, ppp, icon, &mut rects);
            }
            let took = t.elapsed();
            if i >= 2 {
                slowest = slowest.max(took);
                total += took;
            }
            // The same frame, drawn whole.
            whole.invalidate();
            let mut cmds = Vec::new();
            let out = whole_ctx.run_ui(input(events), |ui| {
                o2.frame(ui, nav, &mut prefs2, &mut cmds);
            });
            let icon2 = out.platform_output.cursor_icon;
            let mut r2 = Vec::new();
            whole.draw(
                &whole_ctx,
                out,
                |s| ui::background(ui::panel_rect(s)),
                &mut r2,
            );
            if let Some(c) = cursor {
                whole.pointer_on(&whole_ctx, c, ppp, icon2, &mut r2);
            }
            assert_eq!(o.page, o2.page, "step {i}");
            let differ = fast
                .canvas
                .px
                .iter()
                .zip(&whole.canvas.px)
                .filter(|(a, b)| a != b)
                .count();
            if differ > 0
                && let Some(d) = std::env::var_os("PEERPARTY_PREVIEW_DIR")
            {
                for (name, c) in [("fast", &fast.canvas), ("whole", &whole.canvas)] {
                    let rgba: Vec<u8> =
                        c.px.iter()
                            .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255])
                            .collect();
                    image::RgbaImage::from_raw(w as u32, h as u32, rgba)
                        .unwrap()
                        .save(std::path::Path::new(&d).join(format!("render-{name}.png")))
                        .unwrap();
                }
            }
            assert_eq!(
                differ, 0,
                "step {i}: {differ} pixels differ from drawing the frame whole"
            );
            eprintln!("step {i}: {took:?}, {} rects", rects.len());
        }
        eprintln!(
            "slowest {slowest:?}, mean {:?}",
            total / (steps.len() as u32 - 2)
        );
    }

    #[test]
    fn pointer_on_renders_contextual_icons_and_skips_none() {
        let ctx = egui::Context::default();
        peerparty_ui_kit::theme::install_fonts(&ctx);
        ctx.run_ui(egui::RawInput::default(), |_| {})
            .textures_delta
            .clear();
        let mut r = Renderer::default();
        r.resize(160, 120);
        let mut rects = Vec::new();
        r.pointer_on(
            &ctx,
            Pos2::new(60.0, 50.0),
            1.0,
            egui::CursorIcon::None,
            &mut rects,
        );
        assert!(
            !r.pointer_shown() && rects.is_empty(),
            "CursorIcon::None should not draw"
        );
        for icon in [
            egui::CursorIcon::PointingHand,
            egui::CursorIcon::ResizeHorizontal,
            egui::CursorIcon::Grabbing,
        ] {
            r.pointer_off(&mut rects);
            rects.clear();
            r.pointer_on(&ctx, Pos2::new(60.0, 50.0), 1.25, icon, &mut rects);
            assert!(
                r.pointer_shown() && rects.len() == 1,
                "{icon:?} should blit a cursor sprite"
            );
        }
    }

    #[test]
    fn transparent_renderer_leaves_unpainted_stage_cutout_clear() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let out = ctx.run_ui(egui::RawInput::default(), |_| {});
        let mut t = Renderer::transparent();
        t.resize(16, 16);
        let mut rects = Vec::new();
        t.draw(&ctx, out, |_| Vec::new(), &mut rects);
        assert!(
            t.canvas.px.iter().all(|&px| (px >> 24) == 0),
            "transparent renderer must leave unpainted pixels at alpha=0"
        );

        let out2 = ctx.run_ui(egui::RawInput::default(), |_| {});
        let mut d = Renderer::default();
        d.resize(16, 16);
        rects.clear();
        d.draw(&ctx, out2, |_| Vec::new(), &mut rects);
        assert!(
            d.canvas.px.iter().all(|&px| (px >> 24) == 150),
            "default renderer keeps alpha=150 dimming scrim"
        );
    }
}
