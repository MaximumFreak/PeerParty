//! Asynchronous game icon and ambient glow color loader.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{self, Color32, TextureHandle, TextureOptions};

use crate::backend::{AppBackend, GameEntry, RgbaImageData};
use peerparty_ui_kit::theme;

fn icon_worker(
    ctx: egui::Context,
    backend: Arc<dyn AppBackend>,
) -> (Sender<IconJob>, Receiver<IconDone>) {
    let (req_tx, req_rx) = channel::<IconJob>();
    let (res_tx, res_rx) = channel();
    std::thread::spawn(move || {
        for job in req_rx {
            let icon = backend.load_icon_rgba(&job.exe, job.png.as_deref(), 128);
            let glow = match job
                .picture
                .as_deref()
                .and_then(|p| backend.load_image_thumbnail(p, 24))
            {
                Some(img) => theme::glow_of(&img.rgba),
                None => icon.as_ref().and_then(|img| theme::glow_of(&img.rgba)),
            };
            if res_tx
                .send(IconDone {
                    key: job.key,
                    icon,
                    glow,
                })
                .is_err()
            {
                return;
            }
            ctx.request_repaint();
        }
    });
    (req_tx, res_rx)
}

pub(crate) enum IconSlot {
    Loading,
    Ready(TextureHandle),
    Missing,
}

/// Background request to load a game's icon and its artwork's glow colour.
pub(crate) struct IconJob {
    pub(crate) key: String,
    pub(crate) exe: PathBuf,
    pub(crate) png: Option<PathBuf>,
    pub(crate) picture: Option<PathBuf>,
}

pub(crate) struct IconDone {
    pub(crate) key: String,
    pub(crate) icon: Option<RgbaImageData>,
    pub(crate) glow: Option<Color32>,
}

pub(crate) struct IconLoader {
    pub(crate) tx: Sender<IconJob>,
    pub(crate) rx: Receiver<IconDone>,
    pub(crate) icons: HashMap<String, IconSlot>,
    pub(crate) glows: HashMap<String, Color32>,
}

impl IconLoader {
    pub(crate) fn start(ctx: egui::Context, backend: Arc<dyn AppBackend>) -> IconLoader {
        let (tx, rx) = icon_worker(ctx, backend);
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
                        [rgba.w as usize, rgba.h as usize],
                        &rgba.rgba,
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

    /// Drops all cached icon textures and ambient glow colors.
    pub(crate) fn clear(&mut self) {
        self.icons.clear();
        self.glows.clear();
    }

    /// The colour a game's light takes: its picture's, else one from its name.
    pub(crate) fn glow_of(&self, g: &GameEntry, key: &str) -> Color32 {
        self.glows
            .get(key)
            .copied()
            .unwrap_or_else(|| theme::mix(theme::tint_for(&g.name), Color32::WHITE, 0.35))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::GameSource;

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
        let g = GameEntry {
            name: "Sample".into(),
            exe: PathBuf::from("sample.exe"),
            dir: PathBuf::from("."),
            source: GameSource::Folder,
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
