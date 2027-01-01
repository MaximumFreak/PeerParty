//! Native Wayland output enumeration via `wl_output` and `zxdg_output_v1`.

use std::ffi::OsString;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};

use peerparty_rt::display::{MonitorBounds, MonitorInfo};
use peerparty_rt::linux_display::{
    dedupe_mirrored_monitors, filter_phantom_monitors, record_output_dpi_source, scale_to_dpi,
    wayland_fractional_scale,
};

/// State accumulated for a single Wayland output across `wl_output` and `zxdg_output_v1` events.
#[derive(Clone, Debug)]
pub struct WaylandOutputInfo {
    /// Bound `wl_output` proxy, if still held.
    pub wl: Option<wl_output::WlOutput>,
    /// Bound `zxdg_output_v1` proxy, if the compositor supports xdg-output.
    pub xdg: Option<zxdg_output_v1::ZxdgOutputV1>,
    /// Connector/output name (e.g. `"DP-1"`, `"eDP-1"`).
    pub name: String,
    /// Current physical mode width in pixels.
    pub phys_w: u32,
    /// Current physical mode height in pixels.
    pub phys_h: u32,
    /// Current mode refresh rate in hertz.
    pub refresh_hz: u32,
    /// Raw `wl_output::Transform` enum value.
    pub transform: u32,
    /// Integer scale factor reported by `wl_output::Event::Scale`.
    pub int_scale: i32,
    /// Logical X position reported by `zxdg_output_v1` (or `wl_output` geometry fallback).
    pub log_x: i32,
    /// Logical Y position reported by `zxdg_output_v1` (or `wl_output` geometry fallback).
    pub log_y: i32,
    /// Logical width reported by `zxdg_output_v1`.
    pub log_w: i32,
    /// Logical height reported by `zxdg_output_v1`.
    pub log_h: i32,
    /// Whether `log_x`/`log_y` came from `zxdg_output_v1::Event::LogicalPosition`.
    pub has_log_pos: bool,
    /// Geometry X position reported by `wl_output::Event::Geometry`.
    pub geo_x: i32,
    /// Geometry Y position reported by `wl_output::Event::Geometry`.
    pub geo_y: i32,
}

impl Default for WaylandOutputInfo {
    fn default() -> Self {
        Self {
            wl: None,
            xdg: None,
            name: String::new(),
            phys_w: 0,
            phys_h: 0,
            refresh_hz: 60,
            transform: 0,
            int_scale: 1,
            log_x: 0,
            log_y: 0,
            log_w: 0,
            log_h: 0,
            has_log_pos: false,
            geo_x: 0,
            geo_y: 0,
        }
    }
}

impl WaylandOutputInfo {
    /// Applies a `wl_output` event and returns `true` when physical mode dimensions changed.
    pub fn apply_wl_output_event(&mut self, event: wl_output::Event) -> bool {
        let mut size_changed = false;
        match event {
            wl_output::Event::Geometry {
                x, y, transform, ..
            } => {
                self.geo_x = x;
                self.geo_y = y;
                if !self.has_log_pos && self.log_x == 0 && self.log_y == 0 {
                    self.log_x = x;
                    self.log_y = y;
                }
                self.transform = match transform {
                    WEnum::Value(v) => v as u32,
                    WEnum::Unknown(u) => u,
                };
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => {
                let is_current = match flags {
                    WEnum::Value(m) => m.contains(wl_output::Mode::Current),
                    WEnum::Unknown(u) => (u & 1) != 0,
                };
                if is_current || self.phys_w == 0 {
                    if width > 0 && height > 0 {
                        let (w, h) = (width as u32, height as u32);
                        if self.phys_w != w || self.phys_h != h {
                            self.phys_w = w;
                            self.phys_h = h;
                            size_changed = true;
                        }
                    }
                    if refresh > 0 {
                        self.refresh_hz = ((refresh as u64 + 500) / 1000).clamp(24, 500) as u32;
                    }
                }
            }
            wl_output::Event::Scale { factor } => {
                if factor > 0 {
                    self.int_scale = factor;
                }
            }
            wl_output::Event::Name { name } if !name.trim().is_empty() => {
                self.name = name.trim().to_string();
            }
            _ => {}
        }
        size_changed
    }

    /// Applies a `zxdg_output_v1` event and returns `true` when logical dimensions changed.
    pub fn apply_xdg_output_event(&mut self, event: zxdg_output_v1::Event) -> bool {
        let mut size_changed = false;
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                self.log_x = x;
                self.log_y = y;
                self.has_log_pos = true;
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                if width > 0 && height > 0 && (self.log_w != width || self.log_h != height) {
                    self.log_w = width;
                    self.log_h = height;
                    size_changed = true;
                }
            }
            zxdg_output_v1::Event::Name { name }
                if self.name.is_empty() && !name.trim().is_empty() =>
            {
                self.name = name.trim().to_string();
            }
            _ => {}
        }
        size_changed
    }

    /// Returns physical `(width, height)` swapped for 90°/270° transforms.
    pub fn rotated_phys(&self) -> (u32, u32) {
        if matches!(self.transform, 1 | 3 | 5 | 7) {
            (self.phys_h, self.phys_w)
        } else {
            (self.phys_w, self.phys_h)
        }
    }
}

struct ProbeState {
    xdg_mgr: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    outputs: Vec<WaylandOutputInfo>,
}

delegate_noop!(ProbeState: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);

impl Dispatch<wl_registry::WlRegistry, ()> for ProbeState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_output" => {
                    let idx = state.outputs.len();
                    let out =
                        registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, idx);
                    let xdg = state
                        .xdg_mgr
                        .as_ref()
                        .map(|m| m.get_xdg_output(&out, qh, idx));
                    state.outputs.push(WaylandOutputInfo {
                        wl: Some(out),
                        xdg,
                        ..Default::default()
                    });
                }
                "zxdg_output_manager_v1" => {
                    let mgr = registry.bind::<zxdg_output_manager_v1::ZxdgOutputManagerV1, _, _>(
                        name,
                        version.min(3),
                        qh,
                        (),
                    );
                    for (idx, entry) in state.outputs.iter_mut().enumerate() {
                        if entry.xdg.is_none()
                            && let Some(wl) = &entry.wl
                        {
                            entry.xdg = Some(mgr.get_xdg_output(wl, qh, idx));
                        }
                    }
                    state.xdg_mgr = Some(mgr);
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for ProbeState {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(o) = state.outputs.get_mut(idx) {
            o.apply_wl_output_event(event);
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for ProbeState {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        &idx: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(o) = state.outputs.get_mut(idx) {
            o.apply_xdg_output_event(event);
        }
    }
}

const PROBE_CACHE_TTL: Duration = Duration::from_millis(750);

#[derive(Clone, Debug)]
struct CachedOutput {
    name: String,
    phys_w: u32,
    phys_h: u32,
    refresh_hz: u32,
    transform: u32,
    int_scale: i32,
    log_x: i32,
    log_y: i32,
    log_w: i32,
    log_h: i32,
    has_log_pos: bool,
    geo_x: i32,
    geo_y: i32,
}

impl CachedOutput {
    fn from_info(o: &WaylandOutputInfo) -> Self {
        Self {
            name: o.name.clone(),
            phys_w: o.phys_w,
            phys_h: o.phys_h,
            refresh_hz: o.refresh_hz,
            transform: o.transform,
            int_scale: o.int_scale,
            log_x: o.log_x,
            log_y: o.log_y,
            log_w: o.log_w,
            log_h: o.log_h,
            has_log_pos: o.has_log_pos,
            geo_x: o.geo_x,
            geo_y: o.geo_y,
        }
    }

    fn rotated_phys(&self) -> (u32, u32) {
        if matches!(self.transform, 1 | 3 | 5 | 7) {
            (self.phys_h, self.phys_w)
        } else {
            (self.phys_w, self.phys_h)
        }
    }
}

struct ProbeCache {
    display: OsString,
    probed_at: Instant,
    outputs: Arc<[CachedOutput]>,
}

static PROBE_CACHE: Mutex<Option<ProbeCache>> = Mutex::new(None);

fn lock_cache() -> std::sync::MutexGuard<'static, Option<ProbeCache>> {
    PROBE_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn cache_lookup(
    slot: &Option<ProbeCache>,
    display: &OsString,
    now: Instant,
) -> Option<Arc<[CachedOutput]>> {
    let entry = slot.as_ref()?;
    if &entry.display != display
        || now.saturating_duration_since(entry.probed_at) >= PROBE_CACHE_TTL
    {
        return None;
    }
    Some(Arc::clone(&entry.outputs))
}

fn cache_store(
    slot: &mut Option<ProbeCache>,
    display: OsString,
    now: Instant,
    outputs: Option<Arc<[CachedOutput]>>,
) {
    match outputs {
        Some(outputs) => {
            *slot = Some(ProbeCache {
                display,
                probed_at: now,
                outputs,
            });
        }
        None => {
            *slot = None;
        }
    }
}

fn probe_uncached() -> Option<Arc<[CachedOutput]>> {
    let conn = Connection::connect_to_env().ok()?;
    let mut queue = conn.new_event_queue::<ProbeState>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut state = ProbeState {
        xdg_mgr: None,
        outputs: Vec::new(),
    };
    queue.roundtrip(&mut state).ok()?;
    // Second roundtrip delivers wl_output + zxdg_output_v1 initial events.
    queue.roundtrip(&mut state).ok()?;
    for o in &state.outputs {
        if let Some(xdg) = &o.xdg {
            xdg.destroy();
        }
        if let Some(wl) = &o.wl
            && wl.version() >= 3
        {
            wl.release();
        }
    }
    if let Some(mgr) = &state.xdg_mgr {
        mgr.destroy();
    }
    let _ = conn.flush();
    let cached: Arc<[CachedOutput]> = state.outputs.iter().map(CachedOutput::from_info).collect();
    (!cached.is_empty()).then_some(cached)
}

fn probe() -> Option<Arc<[CachedOutput]>> {
    let display = std::env::var_os("WAYLAND_DISPLAY").filter(|v| !v.is_empty())?;
    let now = Instant::now();
    {
        let guard = lock_cache();
        if let Some(cached) = cache_lookup(&guard, &display, now) {
            return Some(cached);
        }
    }
    let fresh = probe_uncached();
    let mut guard = lock_cache();
    cache_store(&mut guard, display, Instant::now(), fresh.clone());
    fresh
}

/// Queries `(connector_name, exact_fractional_scale)` for all active Wayland outputs.
pub fn scale_map() -> Vec<(String, f32)> {
    let Some(entries) = probe() else {
        return Vec::new();
    };
    entries
        .iter()
        .filter(|o| !o.name.is_empty() && o.phys_w > 0 && o.phys_h > 0)
        .map(|o| {
            let scale = wayland_fractional_scale(
                o.phys_w,
                o.phys_h,
                o.transform,
                o.log_w,
                o.log_h,
                o.int_scale,
            );
            (o.name.clone(), scale)
        })
        .collect()
}

/// Enumerates all active Wayland outputs in native physical pixel dimensions with exact
/// per-output fractional DPI from `wl_output.mode` + `zxdg_output_v1.logical_size`.
pub fn enumerate() -> Option<Vec<MonitorInfo>> {
    let entries = probe()?;
    let mut out_list: Vec<MonitorInfo> = Vec::with_capacity(entries.len());
    for (idx, o) in entries.iter().enumerate() {
        let (pw, ph) = o.rotated_phys();
        let (w, h) = if pw > 0 && ph > 0 {
            (pw, ph)
        } else if o.log_w > 0 && o.log_h > 0 {
            (o.log_w as u32, o.log_h as u32)
        } else {
            continue;
        };
        let scale = wayland_fractional_scale(
            o.phys_w,
            o.phys_h,
            o.transform,
            o.log_w,
            o.log_h,
            o.int_scale,
        );
        let dpi = scale_to_dpi(scale);
        let name = if o.name.is_empty() {
            format!("Output {}", idx + 1)
        } else {
            o.name.clone()
        };
        record_output_dpi_source(&name, true);
        let (x, y) = if o.has_log_pos {
            (o.log_x, o.log_y)
        } else {
            (o.geo_x, o.geo_y)
        };
        let primary = x == 0 && y == 0;
        out_list.push(MonitorInfo {
            bounds: MonitorBounds {
                x,
                y,
                width: w,
                height: h,
                dpi,
            },
            name,
            refresh_hz: o.refresh_hz.max(30),
            primary,
        });
    }
    let out_list = filter_phantom_monitors(out_list);
    let mut out_list = dedupe_mirrored_monitors(out_list);
    if out_list.is_empty() {
        return None;
    }
    sort_monitors_with_primary(&mut out_list);
    Some(out_list)
}

/// Registers Wayland output enumeration and scale-map hooks with `peerparty_rt`.
pub fn register_rt_hooks() {
    peerparty_rt::linux_display::register_wayland_output_hooks(enumerate, scale_map);
}

fn sort_monitors_with_primary(out_list: &mut [MonitorInfo]) {
    if !out_list.iter().any(|m| m.primary)
        && let Some(first) = out_list.first_mut()
    {
        first.primary = true;
    }
    out_list.sort_by_key(|m| (!m.primary, m.bounds.x, m.bounds.y));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_output(name: &str) -> CachedOutput {
        CachedOutput {
            name: name.to_string(),
            phys_w: 1920,
            phys_h: 1080,
            refresh_hz: 60,
            transform: 0,
            int_scale: 1,
            log_x: 0,
            log_y: 0,
            log_w: 1920,
            log_h: 1080,
            has_log_pos: true,
            geo_x: 0,
            geo_y: 0,
        }
    }

    #[test]
    fn probe_cache_hits_within_ttl_and_expires() {
        let mut slot = None;
        let display = OsString::from("wayland-0");
        let t0 = Instant::now();
        cache_store(
            &mut slot,
            display.clone(),
            t0,
            Some(Arc::from([sample_output("DP-1")])),
        );

        let hit = cache_lookup(&slot, &display, t0 + Duration::from_millis(100));
        assert_eq!(hit.as_deref().map(<[_]>::len), Some(1));
        assert!(
            cache_lookup(&slot, &display, t0 + PROBE_CACHE_TTL).is_none(),
            "cache must expire at PROBE_CACHE_TTL"
        );
    }

    #[test]
    fn probe_cache_invalidates_on_error_and_display_change() {
        let mut slot = None;
        let d0 = OsString::from("wayland-0");
        let d1 = OsString::from("wayland-1");
        let t0 = Instant::now();

        cache_store(
            &mut slot,
            d0.clone(),
            t0,
            Some(Arc::from([sample_output("eDP-1")])),
        );
        assert!(cache_lookup(&slot, &d1, t0).is_none());

        cache_store(&mut slot, d0.clone(), t0, None);
        assert!(slot.is_none());
        assert!(cache_lookup(&slot, &d0, t0).is_none());
    }
}
