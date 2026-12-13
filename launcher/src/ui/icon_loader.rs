//! Asynchronous game icon and ambient glow color loader.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};

use eframe::egui::{self, Color32, TextureHandle, TextureOptions};

use super::app_actions::icon_worker;
use super::scan::Game;
use super::theme;
use crate::platform;

pub(crate) enum IconSlot {
    Loading,
    Ready(TextureHandle),
    Missing,
}

/// program's), and the colour its picture glows with.
pub(crate) struct IconJob {
    pub(crate) key: String,
    pub(crate) exe: PathBuf,
    pub(crate) png: Option<PathBuf>,
    pub(crate) picture: Option<PathBuf>,
}

pub(crate) struct IconDone {
    pub(crate) key: String,
    pub(crate) icon: Option<platform::Rgba>,
    pub(crate) glow: Option<Color32>,
}

pub(crate) struct IconLoader {
    pub(crate) tx: Sender<IconJob>,
    pub(crate) rx: Receiver<IconDone>,
    pub(crate) icons: HashMap<String, IconSlot>,
    pub(crate) glows: HashMap<String, Color32>,
}

impl IconLoader {
    pub(crate) fn start(ctx: egui::Context) -> IconLoader {
        let (tx, rx) = icon_worker(ctx);
        IconLoader {
            tx,
            rx,
            icons: HashMap::new(),
            glows: HashMap::new(),
        }
    }

    pub(crate) fn poll(&mut self, ctx: &egui::Context) -> bool {
        let mut any = false;
        while let Ok(done) = self.rx.try_recv() {
            any = true;
            let slot = match done.icon {
                Some(rgba) => {
                    let img = egui::ColorImage::from_rgba_unmultiplied(
                        [rgba.width, rgba.height],
                        &rgba.pixels,
                    );
                    IconSlot::Ready(ctx.load_texture(&done.key, img, TextureOptions::LINEAR))
                }
                None => IconSlot::Missing,
            };
            if let Some(c) = done.glow {
                self.glows.insert(done.key.clone(), c);
            }
            self.icons.insert(done.key, slot);
        }
        any
    }

    /// The colour a game's light takes: its picture's, else one from its name.
    pub(crate) fn glow_of(&self, g: &Game, key: &str) -> Color32 {
        self.glows
            .get(key)
            .copied()
            .unwrap_or_else(|| theme::mix(theme::tint_for(&g.name), Color32::WHITE, 0.35))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::scan::Source;

    #[test]
    fn glow_of_uses_cached_color_or_falls_back_to_name_tint() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let (_done_tx, rx) = std::sync::mpsc::channel();
        let mut loader = IconLoader {
            tx,
            rx,
            icons: HashMap::new(),
            glows: HashMap::new(),
        };
        let g = Game {
            name: "Sample".into(),
            exe: PathBuf::from("sample.exe"),
            dir: PathBuf::from("."),
            source: Source::Folder,
            cover: None,
            art: None,
        };
        let fallback = loader.glow_of(&g, "sample.exe");
        assert_eq!(
            fallback,
            theme::mix(theme::tint_for(&g.name), Color32::WHITE, 0.35)
        );

        let custom = Color32::from_rgb(12, 34, 56);
        loader.glows.insert("sample.exe".into(), custom);
        assert_eq!(loader.glow_of(&g, "sample.exe"), custom);
    }
}
