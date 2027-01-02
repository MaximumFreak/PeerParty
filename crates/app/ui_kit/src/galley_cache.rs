//! Reusable `egui::Context` temp-storage galley cache keyed on `(ppp_bits, lang, font_gen)`.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use egui::{self, Color32};

use crate::theme;

/// Maximum number of entries retained in a bounded galley cache map before clearing.
pub const DEFAULT_CACHE_CAP: usize = 64;

/// Snapshot of display, locale, and font-atlas state that invalidates cached [`egui::Galley`] values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GalleyEnv {
    /// `ctx.pixels_per_point().to_bits()`.
    pub ppp_bits: u32,
    /// Active UI language code from `peerparty_rt::i18n::code()`.
    pub lang: &'static str,
    /// Monotonic font atlas generation from [`theme::font_gen`].
    pub font_gen: u64,
}

impl GalleyEnv {
    /// Captures the current `(ppp_bits, lang, font_gen)` key from `ctx`.
    pub fn current(ctx: &egui::Context) -> Self {
        Self {
            ppp_bits: ctx.pixels_per_point().to_bits(),
            lang: peerparty_rt::i18n::code(),
            font_gen: theme::font_gen(),
        }
    }
}

/// Environment-stamped cache entry stored in `ctx.data` temp storage.
#[derive(Clone)]
pub struct EnvCache<T> {
    /// Display/font environment for which `value` was built.
    pub env: GalleyEnv,
    /// Cached payload.
    pub value: T,
}

/// Returns a cached value for `cache_id` when it matches the current [`GalleyEnv`],
/// otherwise computes it with `build` and stores it.
pub fn cached_for_env<T: Clone + Send + Sync + 'static>(
    ctx: &egui::Context,
    cache_id: egui::Id,
    build: impl FnOnce(GalleyEnv) -> T,
) -> T {
    let env = GalleyEnv::current(ctx);
    if let Some(hit) = ctx.data(|d| {
        d.get_temp::<EnvCache<T>>(cache_id)
            .filter(|c| c.env == env)
            .map(|c| c.value)
    }) {
        return hit;
    }
    let value = build(env);
    ctx.data_mut(|d| {
        d.insert_temp(
            cache_id,
            EnvCache {
                env,
                value: value.clone(),
            },
        );
    });
    value
}

#[derive(Clone)]
struct EnvMap<K, V> {
    env: GalleyEnv,
    entries: HashMap<K, V>,
}

impl<K, V> EnvMap<K, V> {
    fn new(env: GalleyEnv) -> Self {
        Self {
            env,
            entries: HashMap::new(),
        }
    }

    fn reset_if_stale(&mut self, env: GalleyEnv) {
        if self.env != env {
            self.env = env;
            self.entries.clear();
        }
    }
}

/// Looks up `key` in a bounded temp-storage map that clears automatically when
/// `ppp_bits`, `lang`, or `font_gen` changes.
pub fn cached_map_entry<K, V>(
    ctx: &egui::Context,
    cache_id: egui::Id,
    cap: usize,
    key: K,
    build: impl FnOnce() -> V,
) -> V
where
    K: Eq + Hash + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    let env = GalleyEnv::current(ctx);
    if let Some(hit) = ctx.data_mut(|d| {
        let map = d.get_temp_mut_or_insert_with(cache_id, || EnvMap::<K, V>::new(env));
        map.reset_if_stale(env);
        map.entries.get(&key).cloned()
    }) {
        return hit;
    }
    let value = build();
    ctx.data_mut(|d| {
        let map = d.get_temp_mut_or_insert_with(cache_id, || EnvMap::<K, V>::new(env));
        map.reset_if_stale(env);
        if map.entries.len() >= cap.max(1) {
            map.entries.clear();
        }
        map.entries.insert(key, value.clone());
    });
    value
}

/// Looks up `probe` in a bounded temp-storage map that clears automatically when
/// `ppp_bits`, `lang`, or `font_gen` changes. Only invokes `build_key` and `build_val`
/// on cache miss so cache hits allocate zero heap memory.
pub fn cached_map_entry_borrowed<K, Q, V>(
    ctx: &egui::Context,
    cache_id: egui::Id,
    cap: usize,
    probe: &Q,
    build_key: impl FnOnce() -> K,
    build_val: impl FnOnce() -> V,
) -> V
where
    K: Eq + Hash + Clone + Send + Sync + std::borrow::Borrow<Q> + 'static,
    Q: Eq + Hash + ?Sized,
    V: Clone + Send + Sync + 'static,
{
    let env = GalleyEnv::current(ctx);
    if let Some(hit) = ctx.data_mut(|d| {
        let map = d.get_temp_mut_or_insert_with(cache_id, || EnvMap::<K, V>::new(env));
        map.reset_if_stale(env);
        map.entries.get(probe).cloned()
    }) {
        return hit;
    }
    let key = build_key();
    let value = build_val();
    ctx.data_mut(|d| {
        let map = d.get_temp_mut_or_insert_with(cache_id, || EnvMap::<K, V>::new(env));
        map.reset_if_stale(env);
        if map.entries.len() >= cap.max(1) {
            map.entries.clear();
        }
        map.entries.insert(key, value.clone());
    });
    value
}

#[derive(Clone)]
struct SingleGalleySlot<K> {
    env: GalleyEnv,
    key: K,
    text: String,
    galley: Arc<egui::Galley>,
}

/// Looks up or builds a single cached galley under `cache_id`, invalidating on
/// [`GalleyEnv`], `key`, or `text` change.
pub fn cached_single_galley<K>(
    ctx: &egui::Context,
    cache_id: egui::Id,
    key: K,
    text: &str,
    build: impl FnOnce() -> Arc<egui::Galley>,
) -> Arc<egui::Galley>
where
    K: Eq + Clone + Send + Sync + 'static,
{
    let env = GalleyEnv::current(ctx);
    if let Some(hit) = ctx.data(|d| {
        d.get_temp::<Arc<SingleGalleySlot<K>>>(cache_id)
            .filter(|c| c.env == env && c.key == key && c.text == text)
            .map(|c| Arc::clone(&c.galley))
    }) {
        return hit;
    }
    let galley = build();
    ctx.data_mut(|d| {
        d.insert_temp(
            cache_id,
            Arc::new(SingleGalleySlot {
                env,
                key,
                text: text.to_owned(),
                galley: Arc::clone(&galley),
            }),
        );
    });
    galley
}

#[derive(Clone)]
struct NoWrapKey {
    text: String,
    size_bits: u32,
    family: egui::FontFamily,
}

trait NoWrapKeyRef {
    fn key(&self) -> (&str, u32, &egui::FontFamily);
}

impl NoWrapKeyRef for NoWrapKey {
    fn key(&self) -> (&str, u32, &egui::FontFamily) {
        (&self.text, self.size_bits, &self.family)
    }
}

impl NoWrapKeyRef for (&str, u32, &egui::FontFamily) {
    fn key(&self) -> (&str, u32, &egui::FontFamily) {
        *self
    }
}

impl PartialEq for dyn NoWrapKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for dyn NoWrapKeyRef + '_ {}

impl Hash for dyn NoWrapKeyRef + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl PartialEq for NoWrapKey {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for NoWrapKey {}

impl Hash for NoWrapKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl<'a> std::borrow::Borrow<dyn NoWrapKeyRef + 'a> for NoWrapKey {
    fn borrow(&self) -> &(dyn NoWrapKeyRef + 'a) {
        self
    }
}

/// Cached unwrapped single-line galley stored in a bounded map under `cache_id`.
/// Probes the map with a borrowed key so cache hits perform zero heap allocations.
pub fn cached_no_wrap_map(
    painter: &egui::Painter,
    cache_id: egui::Id,
    text: &str,
    font: egui::FontId,
) -> Arc<egui::Galley> {
    let ctx = painter.ctx();
    let env = GalleyEnv::current(ctx);
    let probe: (&str, u32, &egui::FontFamily) = (text, font.size.to_bits(), &font.family);
    if let Some(hit) = ctx.data_mut(|d| {
        let map = d.get_temp_mut_or_insert_with(cache_id, || {
            EnvMap::<NoWrapKey, Arc<egui::Galley>>::new(env)
        });
        map.reset_if_stale(env);
        map.entries.get(&probe as &dyn NoWrapKeyRef).cloned()
    }) {
        return hit;
    }
    let key = NoWrapKey {
        text: text.to_owned(),
        size_bits: font.size.to_bits(),
        family: font.family.clone(),
    };
    let galley = painter.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER);
    ctx.data_mut(|d| {
        let map = d.get_temp_mut_or_insert_with(cache_id, || {
            EnvMap::<NoWrapKey, Arc<egui::Galley>>::new(env)
        });
        map.reset_if_stale(env);
        if map.entries.len() >= DEFAULT_CACHE_CAP.max(1) {
            map.entries.clear();
        }
        map.entries.insert(key, Arc::clone(&galley));
    });
    galley
}

/// Cached unwrapped single-line galley stored at a single `cache_id` slot.
pub fn cached_no_wrap(
    painter: &egui::Painter,
    cache_id: egui::Id,
    text: &str,
    font: egui::FontId,
) -> Arc<egui::Galley> {
    let key = (font.size.to_bits(), font.family.clone());
    cached_single_galley(painter.ctx(), cache_id, key, text, || {
        painter.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER)
    })
}

/// Cached single-line galley truncated at `max_width`, stored at a single `cache_id` slot.
pub fn cached_truncated(
    painter: &egui::Painter,
    cache_id: egui::Id,
    text: &str,
    font: egui::FontId,
    max_width: f32,
) -> Arc<egui::Galley> {
    let key = (
        font.size.to_bits(),
        font.family.clone(),
        max_width.to_bits(),
    );
    cached_single_galley(painter.ctx(), cache_id, key, text, || {
        let mut job =
            egui::text::LayoutJob::simple_singleline(text.to_owned(), font, Color32::PLACEHOLDER);
        job.wrap = egui::text::TextWrapping::truncate_at_width(max_width);
        painter.layout_job(job)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_cache_and_map_invalidate_on_ppp_and_font_gen() {
        let ctx = egui::Context::default();
        let single_id = egui::Id::unique("test-galley-cache-single");
        let map_id = egui::Id::unique("test-galley-cache-map");

        let mut s1 = None;
        let mut s2 = None;
        let mut m1 = None;
        let mut m2 = None;
        let mut m_diff = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            s1 = Some(cached_no_wrap(p, single_id, "Alpha", theme::strong(12.0)));
            s2 = Some(cached_no_wrap(p, single_id, "Alpha", theme::strong(12.0)));
            m1 = Some(cached_no_wrap_map(p, map_id, "Beta", theme::strong(11.0)));
            m2 = Some(cached_no_wrap_map(p, map_id, "Beta", theme::strong(11.0)));
            m_diff = Some(cached_no_wrap_map(p, map_id, "Beta", theme::font(11.0)));
        })
        .textures_delta
        .clear();

        if let (Some(a), Some(b), Some(c), Some(d), Some(e)) = (
            s1.as_ref(),
            s2.as_ref(),
            m1.as_ref(),
            m2.as_ref(),
            m_diff.as_ref(),
        ) {
            assert!(Arc::ptr_eq(a, b));
            assert!(Arc::ptr_eq(c, d));
            assert!(!Arc::ptr_eq(c, e));
        } else {
            panic!("expected cached galleys");
        }

        // Bumping font_gen via install_fonts must invalidate both single and map entries.
        theme::install_fonts(&ctx);
        let mut s_rebuilt = None;
        let mut m_rebuilt = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            s_rebuilt = Some(cached_no_wrap(p, single_id, "Alpha", theme::strong(12.0)));
            m_rebuilt = Some(cached_no_wrap_map(p, map_id, "Beta", theme::strong(11.0)));
        })
        .textures_delta
        .clear();

        if let (Some(a), Some(b), Some(c), Some(d)) = (
            s1.as_ref(),
            s_rebuilt.as_ref(),
            m1.as_ref(),
            m_rebuilt.as_ref(),
        ) {
            assert!(!Arc::ptr_eq(a, b));
            assert!(!Arc::ptr_eq(c, d));
        } else {
            panic!("expected rebuilt galleys after font_gen bump");
        }

        // Changing pixels_per_point must also invalidate.
        ctx.set_pixels_per_point(2.0);
        let mut s_scaled = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            s_scaled = Some(cached_no_wrap(
                ui.painter(),
                single_id,
                "Alpha",
                theme::strong(12.0),
            ));
        })
        .textures_delta
        .clear();
        if let (Some(prev), Some(scaled)) = (s_rebuilt.as_ref(), s_scaled.as_ref()) {
            assert!(!Arc::ptr_eq(prev, scaled));
        } else {
            panic!("expected scaled galley after ppp change");
        }
    }
}
