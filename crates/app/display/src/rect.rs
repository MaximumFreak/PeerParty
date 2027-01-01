//! Screen-space integer rectangle type shared by `desktop` and `unix` without introducing a cycle.

/// An area on screen, in pixels (right and bottom exclusive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    /// Left edge X coordinate in pixels.
    pub left: i32,
    /// Top edge Y coordinate in pixels.
    pub top: i32,
    /// Exclusive right edge X coordinate in pixels.
    pub right: i32,
    /// Exclusive bottom edge Y coordinate in pixels.
    pub bottom: i32,
}
