//! Monitor geometry and bottom-centre placement.
//!
//! `03-design-system-audit.md` §3.1: the window is
//! `max(800, .8 × workArea.width) × max(520, .8 × workArea.height)`,
//! horizontally centred and parked 48 px above the bottom edge of the work
//! area.
//!
//! Slint does not expose monitor information on its stable API, so the work
//! area comes from `COVENANT_SCREEN_SIZE=WxH` when set (benchmarks, CI) and
//! falls back to a 1920×1080 desktop. TODO(platform): replace
//! [`primary_work_area`] with `covenant-platform::window::work_area()` (or the
//! `unstable-winit-030` accessor) once it lands; only this function changes.

/// Gap between the bar and the bottom edge (`bar-gap`), in logical pixels.
pub const BOTTOM_GAP: u32 = 48;

/// A monitor work area in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkArea {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl WorkArea {
    /// The documented fallback desktop.
    pub const fn standard() -> Self {
        Self {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }
    }
}

impl Default for WorkArea {
    fn default() -> Self {
        Self::standard()
    }
}

/// Parses `WIDTHxHEIGHT` (an optional leading `x`/`X` separator is accepted as
/// a multiplication sign).
pub fn parse_screen_size(raw: &str) -> Option<(u32, u32)> {
    let (width, height) = raw.split_once(['x', 'X']).or_else(|| raw.split_once('*'))?;
    let width: u32 = width.trim().parse().ok()?;
    let height: u32 = height.trim().parse().ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

/// The primary monitor's usable rectangle.
pub fn primary_work_area() -> WorkArea {
    let from_env = std::env::var("COVENANT_SCREEN_SIZE")
        .ok()
        .and_then(|raw| parse_screen_size(&raw));
    match from_env {
        Some((width, height)) => WorkArea {
            x: 0,
            y: 0,
            width,
            height,
        },
        None => WorkArea::standard(),
    }
}

/// Bottom-centred window origin, 48 px above the work-area bottom edge.
pub fn bottom_centered(size: (u32, u32), area: WorkArea) -> (i32, i32) {
    let x = area.x + area.width.saturating_sub(size.0) as i32 / 2;
    let stacked = size.1.saturating_add(BOTTOM_GAP);
    let y = area.y + area.height.saturating_sub(stacked) as i32;
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_sizes_parse() {
        assert_eq!(parse_screen_size("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_screen_size("1280X720"), Some((1280, 720)));
        assert_eq!(parse_screen_size(" 800 * 600 "), Some((800, 600)));
        assert_eq!(parse_screen_size("1920"), None);
        assert_eq!(parse_screen_size("0x1080"), None);
        assert_eq!(parse_screen_size("wide"), None);
    }

    #[test]
    fn the_bar_sits_bottom_centred() {
        let (x, y) = bottom_centered((1536, 864), WorkArea::standard());
        assert_eq!(x, 192);
        assert_eq!(y, 1080 - 864 - 48);
        assert_eq!((x, y), (192, 168));
    }

    #[test]
    fn small_areas_do_not_underflow() {
        let area = WorkArea {
            x: 10,
            y: 20,
            width: 640,
            height: 400,
        };
        let (x, y) = bottom_centered((800, 520), area);
        assert_eq!(x, 10);
        assert_eq!(y, 20);
    }

    #[test]
    fn the_default_area_is_1080p() {
        assert_eq!(WorkArea::default(), WorkArea::standard());
        assert!(primary_work_area().width > 0);
    }
}
