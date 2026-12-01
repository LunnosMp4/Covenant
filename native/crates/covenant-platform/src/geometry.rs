//! Window geometry for the floating command bar and the settings window.
//!
//! Ported from `getMainWindowLayout` / `getSettingsWindowPosition` in
//! `src/main/windows/index.ts` (`docs/rust-port/01-main-ipc-audit.md` §2.1,
//! §2.2, §2.10).
//!
//! Electron coordinates are DIPs (device-independent pixels). The native port
//! keeps `f64` throughout because work areas can be fractional after DPI
//! scaling; the final values are rounded exactly like the `Math.round` calls
//! in the TypeScript source. Nothing here reads the display server, which is
//! what makes the multi-display cases testable.

use serde::{Deserialize, Serialize};

/// Minimum command-bar width (`WINDOW_WIDTH = 800`).
pub const MAIN_WINDOW_MIN_WIDTH: f64 = 800.0;
/// Minimum command-bar height (`WINDOW_BASE_HEIGHT = 520`).
pub const MAIN_WINDOW_MIN_HEIGHT: f64 = 520.0;
/// Gap between the bottom of the work area and the command bar.
pub const MAIN_WINDOW_BOTTOM_MARGIN: f64 = 48.0;
/// Both command-bar axes reserve 80 % of the work area.
pub const MAIN_WINDOW_EXPANDED_RATIO: f64 = 0.8;

/// Initial settings window width.
pub const SETTINGS_WINDOW_WIDTH: f64 = 1024.0;
/// Initial settings window height.
pub const SETTINGS_WINDOW_HEIGHT: f64 = 576.0;
/// Settings minimum width (`setMinimumSize(800, 450)`).
pub const SETTINGS_MIN_WIDTH: f64 = 800.0;
/// Settings minimum height.
pub const SETTINGS_MIN_HEIGHT: f64 = 450.0;
/// `setAspectRatio(16 / 9)`.
pub const SETTINGS_ASPECT_RATIO: f64 = 16.0 / 9.0;

/// A point in screen or viewport coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// A width/height pair in DIPs.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

impl Size {
    pub const fn new(width: f64, height: f64) -> Self {
        Self { width, height }
    }
}

/// A rectangle in screen or window coordinates.
///
/// `x`/`y` may be negative on a display to the left of or above the primary
/// one, so the type deliberately does not clamp its origin.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(self) -> f64 {
        self.x + self.width
    }

    pub fn bottom(self) -> f64 {
        self.y + self.height
    }

    pub fn center(self) -> Point {
        Point::new(self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    pub fn size(self) -> Size {
        Size::new(self.width, self.height)
    }

    /// Inclusive containment, matching the click-through hit test.
    pub fn contains(self, point: Point) -> bool {
        point.x >= self.x
            && point.x <= self.right()
            && point.y >= self.y
            && point.y <= self.bottom()
    }

    /// Squared distance from `point` to the rectangle (zero when inside).
    fn distance_squared(self, point: Point) -> f64 {
        let dx = if point.x < self.x {
            self.x - point.x
        } else if point.x > self.right() {
            point.x - self.right()
        } else {
            0.0
        };
        let dy = if point.y < self.y {
            self.y - point.y
        } else if point.y > self.bottom() {
            point.y - self.bottom()
        } else {
            0.0
        };
        dx * dx + dy * dy
    }
}

/// `Math.round` for finite, non-negative geometry values.
///
/// JavaScript rounds halves towards `+∞` while Rust rounds away from zero;
/// every value here is a size or a screen coordinate that may legitimately be
/// negative (secondary displays on the left), so use the JS rule explicitly.
fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// `getMainWindowLayout()` for an already selected display work area.
///
/// ```text
/// width  = max(800, round(work.width  * 0.8))
/// height = max(520, round(work.height * 0.8))
/// x      = round(work.x + (work.width  - width) / 2)
/// y      = round(work.y + work.height - height - 48)
/// ```
pub fn main_window_layout(work_area: Rect) -> Rect {
    let work_width = work_area.width.max(0.0);
    let work_height = work_area.height.max(0.0);
    let width = MAIN_WINDOW_MIN_WIDTH.max(js_round(work_width * MAIN_WINDOW_EXPANDED_RATIO));
    let height = MAIN_WINDOW_MIN_HEIGHT.max(js_round(work_height * MAIN_WINDOW_EXPANDED_RATIO));
    Rect::new(
        js_round(work_area.x + (work_width - width) / 2.0),
        js_round(work_area.y + work_height - height - MAIN_WINDOW_BOTTOM_MARGIN),
        width,
        height,
    )
}

/// Index of the display nearest to `point`.
///
/// Mirrors Electron's `screen.getDisplayNearestPoint`: a containing display
/// wins; otherwise the smallest squared distance to a work area. Ties keep the
/// first display, which matches the order the OS reports them in.
pub fn display_nearest_point(displays: &[Rect], point: Point) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (index, display) in displays.iter().enumerate() {
        if display.contains(point) {
            return Some(index);
        }
        let distance = display.distance_squared(point);
        match best {
            Some((_, best_distance)) if best_distance <= distance => {}
            _ => best = Some((index, distance)),
        }
    }
    best.map(|(index, _)| index)
}

/// Main-window layout for the display nearest to `cursor`.
pub fn main_window_layout_for_cursor(displays: &[Rect], cursor: Point) -> Option<Rect> {
    let index = display_nearest_point(displays, cursor)?;
    displays.get(index).copied().map(main_window_layout)
}

/// Anchor point for the settings window: the visible command bar's center,
/// otherwise the cursor (Electron rounds the center before selecting the
/// display).
pub fn settings_anchor(main_window_visible_bounds: Option<Rect>, cursor: Point) -> Point {
    match main_window_visible_bounds {
        Some(bounds) => {
            let center = bounds.center();
            Point::new(js_round(center.x), js_round(center.y))
        }
        None => cursor,
    }
}

/// Settings window geometry inside a work area.
///
/// The size is always the initial 1024 × 576 (the renderer enforces the
/// 800 × 450 minimum and the 16:9 aspect ratio). Position is centered and
/// clamped to the work-area origin, exactly like the TypeScript version, which
/// only clamps on the left/top.
pub fn settings_window_layout(work_area: Rect) -> Rect {
    let x = js_round(work_area.x + (work_area.width - SETTINGS_WINDOW_WIDTH) / 2.0);
    let y = js_round(work_area.y + (work_area.height - SETTINGS_WINDOW_HEIGHT) / 2.0);
    Rect::new(
        x.max(work_area.x),
        y.max(work_area.y),
        SETTINGS_WINDOW_WIDTH,
        SETTINGS_WINDOW_HEIGHT,
    )
}

/// Settings layout on the display nearest to the anchor.
pub fn settings_window_layout_for(
    displays: &[Rect],
    main_window_visible_bounds: Option<Rect>,
    cursor: Point,
) -> Option<Rect> {
    let anchor = settings_anchor(main_window_visible_bounds, cursor);
    let index = display_nearest_point(displays, anchor)?;
    displays.get(index).copied().map(settings_window_layout)
}

/// Settings size adapted to a smaller work area, preserving 16:9 whenever the
/// minimum size allows it.
///
/// The native settings window is resizable and `setAspectRatio` keeps the user
/// honest, but the **initial** size must still fit laptops with a short work
/// area. Values below the 800 × 450 minimum are allowed to overflow rather than
/// create an unusable window.
pub fn fit_settings_size(available: Size) -> Size {
    let width_scale = if available.width > 0.0 {
        available.width / SETTINGS_WINDOW_WIDTH
    } else {
        0.0
    };
    let height_scale = if available.height > 0.0 {
        available.height / SETTINGS_WINDOW_HEIGHT
    } else {
        0.0
    };
    let scale = width_scale.min(height_scale).clamp(0.0, 1.0);
    Size::new(
        (SETTINGS_WINDOW_WIDTH * scale).max(SETTINGS_MIN_WIDTH),
        (SETTINGS_WINDOW_HEIGHT * scale).max(SETTINGS_MIN_HEIGHT),
    )
}

/// True when `size` respects the settings minimum and the 16:9 ratio (with a
/// half-pixel tolerance for DPI rounding).
pub fn is_valid_settings_size(size: Size) -> bool {
    if size.width < SETTINGS_MIN_WIDTH || size.height < SETTINGS_MIN_HEIGHT {
        return false;
    }
    if size.height <= 0.0 {
        return false;
    }
    (size.width / size.height - SETTINGS_ASPECT_RATIO).abs() <= 0.001
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 0.001,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn main_window_uses_eighty_percent_of_a_1080p_work_area() {
        let layout = main_window_layout(Rect::new(0.0, 0.0, 1920.0, 1040.0));
        assert_eq!(layout.width, 1536.0);
        assert_eq!(layout.height, 832.0);
        assert_eq!(layout.x, 192.0);
        assert_eq!(layout.y, 160.0);
        // Bottom margin is exactly 48 DIPs.
        close(1040.0 - layout.bottom(), 48.0);
    }

    #[test]
    fn main_window_respects_the_minimum_on_small_work_areas() {
        let layout = main_window_layout(Rect::new(0.0, 0.0, 800.0, 600.0));
        assert_eq!(layout.width, MAIN_WINDOW_MIN_WIDTH);
        assert_eq!(layout.height, MAIN_WINDOW_MIN_HEIGHT);
        assert_eq!(layout.x, 0.0);
        assert_eq!(layout.y, 32.0);
    }

    #[test]
    fn main_window_follows_a_display_left_of_the_primary_one() {
        let displays = [
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            Rect::new(-1920.0, 0.0, 1920.0, 1040.0),
        ];
        let cursor = Point::new(-100.0, 500.0);
        let layout = main_window_layout_for_cursor(&displays, cursor).expect("display");
        assert_eq!(layout.width, 1536.0);
        assert_eq!(layout.x, -1728.0);
        assert_eq!(layout.y, 160.0);
    }

    #[test]
    fn work_area_with_a_menu_bar_offset_is_respected() {
        let layout = main_window_layout(Rect::new(0.0, 25.0, 1440.0, 875.0));
        assert_eq!(layout.width, 1152.0);
        assert_eq!(layout.height, 700.0);
        assert_eq!(layout.x, 144.0);
        assert_eq!(layout.y, 152.0);
        close((25.0 + 875.0) - layout.bottom(), 48.0);
    }

    #[test]
    fn fractional_dpi_values_are_rounded_like_javascript() {
        let layout = main_window_layout(Rect::new(0.5, 0.5, 1280.5, 720.5));
        assert_eq!(layout.width, 1024.0);
        assert_eq!(layout.height, 576.0);
        // 0.5 + (1280.5 - 1024) / 2 = 128.75 -> Math.round -> 129.
        assert_eq!(layout.x, 129.0);
        assert_eq!(layout.y, 97.0);
    }

    #[test]
    fn nearest_display_prefers_containment_then_distance() {
        let displays = [
            Rect::new(0.0, 0.0, 100.0, 100.0),
            Rect::new(200.0, 0.0, 100.0, 100.0),
        ];
        assert_eq!(
            display_nearest_point(&displays, Point::new(150.0, 50.0)),
            Some(0)
        );
        assert_eq!(
            display_nearest_point(&displays, Point::new(250.0, 150.0)),
            Some(1)
        );
        assert_eq!(
            display_nearest_point(&displays, Point::new(350.0, 50.0)),
            Some(1)
        );
        assert_eq!(display_nearest_point(&[], Point::new(0.0, 0.0)), None);
    }

    #[test]
    fn settings_window_is_centered_and_keeps_its_initial_size() {
        let layout = settings_window_layout(Rect::new(0.0, 0.0, 1920.0, 1040.0));
        assert_eq!(layout.width, SETTINGS_WINDOW_WIDTH);
        assert_eq!(layout.height, SETTINGS_WINDOW_HEIGHT);
        assert_eq!(layout.x, 448.0);
        assert_eq!(layout.y, 232.0);
    }

    #[test]
    fn settings_window_clamps_to_the_work_area_origin() {
        let layout = settings_window_layout(Rect::new(0.0, 0.0, 800.0, 600.0));
        assert_eq!(layout.x, 0.0);
        assert_eq!(layout.y, 12.0);
        assert_eq!(layout.width, SETTINGS_WINDOW_WIDTH);
    }

    #[test]
    fn settings_window_anchors_on_the_visible_main_window() {
        let displays = [Rect::new(1920.0, 0.0, 1920.0, 1080.0)];
        let main = Rect::new(2000.0, 100.0, 1200.0, 800.0);
        let layout =
            settings_window_layout_for(&displays, Some(main), Point::new(0.0, 0.0)).expect("layout");
        assert_eq!(layout.x, 2368.0);
        assert_eq!(layout.y, 252.0);
    }

    #[test]
    fn settings_window_uses_the_cursor_when_the_bar_is_hidden() {
        let displays = [
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
            Rect::new(1920.0, 0.0, 1920.0, 1080.0),
        ];
        let layout = settings_window_layout_for(&displays, None, Point::new(2500.0, 500.0))
            .expect("layout");
        assert_eq!(layout.x, 2368.0);
        assert_eq!(layout.y, 252.0);
    }

    #[test]
    fn fitting_settings_size_preserves_mindims_and_ratio() {
        let full = fit_settings_size(Size::new(1920.0, 1080.0));
        assert_eq!(full, Size::new(1024.0, 576.0));
        assert!(is_valid_settings_size(full));

        let small = fit_settings_size(Size::new(900.0, 500.0));
        assert!(small.width <= 900.0);
        assert!(small.height <= 500.0);
        assert!(small.width >= SETTINGS_MIN_WIDTH);
        assert!(small.height >= SETTINGS_MIN_HEIGHT);
        assert!(is_valid_settings_size(small));

        let tiny = fit_settings_size(Size::new(500.0, 300.0));
        assert_eq!(tiny.width, SETTINGS_MIN_WIDTH);
        assert_eq!(tiny.height, SETTINGS_MIN_HEIGHT);
    }

    #[test]
    fn invalid_settings_sizes_are_rejected() {
        assert!(!is_valid_settings_size(Size::new(799.0, 450.0)));
        assert!(!is_valid_settings_size(Size::new(800.0, 451.0)));
        assert!(is_valid_settings_size(Size::new(800.0, 450.0)));
    }
}
