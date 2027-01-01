//! Shared display geometry structs used by both `display` and `linux_display`.

/// Enriched display descriptor for monitor pickers, Layout Studio, and multi-monitor
/// sessions: physical pixel bounds, friendly display name, refresh rate, and primary flag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    /// Monitor rectangle in virtual-desktop physical pixels and its effective DPI.
    pub bounds: MonitorBounds,
    /// Friendly display name or connector label.
    pub name: String,
    /// Active refresh rate in hertz.
    pub refresh_hz: u32,
    /// Whether this is the primary display.
    pub primary: bool,
}

/// Where the window's client area is on screen, in physical pixels, and its monitor's
/// DPI (96 is 100%).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorBounds {
    /// Left edge in virtual-desktop physical pixels.
    pub x: i32,
    /// Top edge in virtual-desktop physical pixels.
    pub y: i32,
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
    /// Effective DPI (`96` = 100% scale).
    pub dpi: u32,
}

impl MonitorBounds {
    /// Physical pixels per point (1.0 at 96 DPI, 2.0 at 192).
    pub fn scale(&self) -> f32 {
        self.dpi.max(1) as f32 / 96.0
    }

    /// The size in points.
    pub fn logical_size(&self) -> (u32, u32) {
        let s = self.scale();
        (
            (self.width as f32 / s).round() as u32,
            (self.height as f32 / s).round() as u32,
        )
    }
}
