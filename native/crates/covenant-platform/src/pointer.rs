//! Click-through hit testing for the transparent command bar.
//!
//! Ported from `src/main/windows/pointerRegions.ts` and the pointer poll in
//! `src/main/windows/index.ts` (`docs/rust-port/01-main-ipc-audit.md` §2.8).
//!
//! The renderer reports CSS-pixel rectangles for every interactive surface.
//! The main process polls the cursor every [`POINTER_POLL_MS`] and toggles the
//! window's ignore-mouse state only when the answer changes. Windows installs a
//! global low-level mouse hook when `setIgnoreMouseEvents(..., { forward: true })`
//! is used, so this poll is deliberately the only mechanism that drives
//! click-through on that platform.
//!
//! Everything in this module is pure: the caller supplies the content bounds
//! and cursor position, which keeps multi-display/DPI behaviour testable.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::geometry::{Point, Rect};

pub use crate::geometry::Size;

/// Defensive cap on renderer-reported rectangles (`MAX_INTERACTIVE_REGIONS`).
pub const MAX_INTERACTIVE_REGIONS: usize = 128;
/// Cursor poll interval in milliseconds (`POINTER_POLL_MS`).
pub const POINTER_POLL_MS: i64 = 40;

/// A CSS-pixel rectangle reported by the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InteractiveRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl InteractiveRect {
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

    /// Inclusive containment, matching the TypeScript hit test.
    pub fn contains(self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.right() && y >= self.y && y <= self.bottom()
    }

    /// Conversion to the shared geometry rectangle.
    pub fn to_rect(self) -> Rect {
        Rect::new(self.x, self.y, self.width, self.height)
    }
}

impl From<Rect> for InteractiveRect {
    fn from(rect: Rect) -> Self {
        Self::new(rect.x, rect.y, rect.width, rect.height)
    }
}

/// The renderer viewport size in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InteractiveViewport {
    pub width: f64,
    pub height: f64,
}

impl InteractiveViewport {
    pub const fn new(width: f64, height: f64) -> Self {
        Self { width, height }
    }
}

/// What one poll decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerDecision {
    /// `true` means the window should ignore mouse events (click-through).
    pub ignore: bool,
    /// `false` means the OS call can be skipped (state did not change).
    pub changed: bool,
    /// Whether the cursor is over an interactive surface.
    pub inside: bool,
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

/// `normalizeInteractiveRegions(value)`: drops anything malformed or
/// zero-sized and caps the list at [`MAX_INTERACTIVE_REGIONS`].
///
/// Negative origins are kept: the renderer may legitimately report a surface
/// that is partly clipped by the window edge, and the hit test should still
/// treat the visible intersection as interactive.
pub fn normalize_interactive_regions(value: &Value) -> Vec<InteractiveRect> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut regions = Vec::new();
    for item in items.iter().take(MAX_INTERACTIVE_REGIONS) {
        let Some(record) = item.as_object() else {
            continue;
        };
        let (Some(x), Some(y), Some(width), Some(height)) = (
            finite(record.get("x")),
            finite(record.get("y")),
            finite(record.get("width")),
            finite(record.get("height")),
        ) else {
            continue;
        };
        if width <= 0.0 || height <= 0.0 {
            continue;
        }
        regions.push(InteractiveRect::new(x, y, width, height));
    }
    regions
}

/// `normalizeInteractiveViewport(value)`: finite positive width/height only.
///
/// A malformed viewport keeps the previous one at the call site (the TS
/// function returns `null` and the caller ignores the payload).
pub fn normalize_interactive_viewport(value: &Value) -> Option<InteractiveViewport> {
    let record = value.as_object()?;
    let width = finite(record.get("width"))?;
    let height = finite(record.get("height"))?;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(InteractiveViewport::new(width, height))
}

/// Clips one rectangle to the viewport.
///
/// Not part of the TypeScript hot path (it trusts well-formed renderer rects),
/// but useful when clamping a payload before persisting or forwarding it.
pub fn clamp_rect_to_viewport(
    rect: InteractiveRect,
    viewport: InteractiveViewport,
) -> Option<InteractiveRect> {
    let left = rect.x.max(0.0);
    let top = rect.y.max(0.0);
    let right = rect.right().min(viewport.width);
    let bottom = rect.bottom().min(viewport.height);
    let width = right - left;
    let height = bottom - top;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(InteractiveRect::new(left, top, width, height))
}

/// Clip every rectangle to the viewport, dropping fully clipped ones.
pub fn clamp_regions_to_viewport(
    regions: &[InteractiveRect],
    viewport: InteractiveViewport,
) -> Vec<InteractiveRect> {
    regions
        .iter()
        .filter_map(|region| clamp_rect_to_viewport(*region, viewport))
        .collect()
}

/// `isPointInInteractiveRegions`: any region contains the point.
pub fn is_point_in_interactive_regions(
    x: f64,
    y: f64,
    regions: &[InteractiveRect],
) -> bool {
    regions.iter().any(|region| region.contains(x, y))
}

/// Topmost region under the cursor.
///
/// Electron/CSS painting order means later rectangles are painted on top, so
/// the last containing rectangle wins. `is_point_in_interactive_regions` keeps
/// the cheaper "any" semantics used by the 40 ms poll.
pub fn topmost_region(x: f64, y: f64, regions: &[InteractiveRect]) -> Option<usize> {
    regions
        .iter()
        .rposition(|region| region.contains(x, y))
}

/// `screenPointToViewportPoint`: convert a screen cursor point into the
/// renderer's CSS-pixel space.
///
/// `bounds` is the window's content area in DIPs and `viewport` is the
/// renderer's inner size in CSS pixels. They normally match 1:1; the
/// independent X/Y scale keeps the hit test correct if zoom or DPI handling
/// ever diverges.
pub fn screen_point_to_viewport_point(
    point: Point,
    bounds: Rect,
    viewport: InteractiveViewport,
) -> Point {
    let scale_x = if bounds.width > 0.0 {
        bounds.width / viewport.width
    } else {
        1.0
    };
    let scale_y = if bounds.height > 0.0 {
        bounds.height / viewport.height
    } else {
        1.0
    };
    Point::new((point.x - bounds.x) / scale_x, (point.y - bounds.y) / scale_y)
}

/// Pure state machine behind the 40 ms pointer poll.
///
/// Call [`PointerPollState::tick`] from the timer; it returns `None` when the
/// interval has not elapsed. A new region payload marks the state dirty and
/// evaluates immediately, mirroring `tickPointer()` after
/// `set-interactive-regions`. When no regions or no viewport are known yet the
/// window is forced interactive so the very first frame is clickable.
#[derive(Debug, Clone, Default)]
pub struct PointerPollState {
    regions: Vec<InteractiveRect>,
    viewport: Option<InteractiveViewport>,
    pointer_down: bool,
    ignoring: bool,
    last_poll_ms: Option<i64>,
    dirty: bool,
}

impl PointerPollState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the reported rectangles and viewport.
    ///
    /// A `None` viewport keeps the previous one (malformed payload), matching
    /// `normalizeInteractiveViewport`.
    pub fn set_interactive_regions(
        &mut self,
        regions: Vec<InteractiveRect>,
        viewport: Option<InteractiveViewport>,
    ) {
        self.regions = regions;
        if viewport.is_some() {
            self.viewport = viewport;
        }
        self.dirty = true;
    }

    /// Clears regions and viewport (window hidden / renderer gone).
    pub fn clear_regions(&mut self) {
        self.regions.clear();
        self.viewport = None;
        self.dirty = true;
    }

    pub fn set_pointer_down(&mut self, down: bool) {
        if self.pointer_down != down {
            self.pointer_down = down;
            self.dirty = true;
        }
    }

    pub fn pointer_down(&self) -> bool {
        self.pointer_down
    }

    pub fn ignoring(&self) -> bool {
        self.ignoring
    }

    pub fn regions(&self) -> &[InteractiveRect] {
        &self.regions
    }

    pub fn viewport(&self) -> Option<InteractiveViewport> {
        self.viewport
    }

    /// True when the next [`tick`](Self::tick) will evaluate regardless of the
    /// interval (dirty state or first poll).
    pub fn is_due(&self, now_ms: i64) -> bool {
        self.dirty
            || match self.last_poll_ms {
                None => true,
                Some(last) => now_ms.saturating_sub(last) >= POINTER_POLL_MS,
            }
    }

    /// Runs the poll if due.
    pub fn tick(
        &mut self,
        now_ms: i64,
        bounds: Rect,
        cursor: Point,
    ) -> Option<PointerDecision> {
        if !self.is_due(now_ms) {
            return None;
        }
        self.last_poll_ms = Some(now_ms);
        self.dirty = false;

        let inside = if self.pointer_down {
            // Dragging/selection must stay interactive even outside a region.
            true
        } else if self.regions.is_empty() || self.viewport.is_none() {
            true
        } else {
            let viewport = self.viewport?;
            let local = screen_point_to_viewport_point(cursor, bounds, viewport);
            is_point_in_interactive_regions(local.x, local.y, &self.regions)
        };

        let ignore = !inside;
        let changed = ignore != self.ignoring;
        self.ignoring = ignore;
        Some(PointerDecision {
            ignore,
            changed,
            inside,
        })
    }

    /// Hide/reset path: drops the regions and resets the ignore state.
    ///
    /// Returns the decision the caller must apply when the previous state was
    /// ignoring; `None` when there is nothing to reset.
    pub fn reset(&mut self) -> Option<PointerDecision> {
        self.regions.clear();
        self.viewport = None;
        self.pointer_down = false;
        self.last_poll_ms = None;
        self.dirty = false;
        if self.ignoring {
            self.ignoring = false;
            Some(PointerDecision {
                ignore: false,
                changed: true,
                inside: true,
            })
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> InteractiveRect {
        InteractiveRect::new(x, y, width, height)
    }

    fn viewport() -> InteractiveViewport {
        InteractiveViewport::new(400.0, 300.0)
    }

    #[test]
    fn normalization_drops_malformed_and_zero_sized_rects() {
        let value = json!([
            {"x": 1, "y": 2, "width": 10, "height": 20},
            {"x": 1, "y": 2, "width": 0, "height": 20},
            {"x": 1, "y": 2, "width": -5, "height": 20},
            {"x": "1", "y": 2, "width": 10, "height": 20},
            {"x": 1, "y": 2, "width": 10},
            null,
            [1, 2, 3],
        ]);
        assert_eq!(
            normalize_interactive_regions(&value),
            vec![rect(1.0, 2.0, 10.0, 20.0)]
        );
        assert!(normalize_interactive_regions(&json!({})).is_empty());
        assert!(normalize_interactive_regions(&json!([{"x": null, "y": 0, "width": 1, "height": 1}])).is_empty());
    }

    #[test]
    fn normalization_keeps_negative_origins_and_caps_the_list() {
        let value = json!([{"x": -10, "y": -5, "width": 10, "height": 5}]);
        assert_eq!(
            normalize_interactive_regions(&value),
            vec![rect(-10.0, -5.0, 10.0, 5.0)]
        );

        let many: Vec<Value> = (0..(MAX_INTERACTIVE_REGIONS + 20))
            .map(|index| json!({"x": index, "y": 0, "width": 1, "height": 1}))
            .collect();
        assert_eq!(
            normalize_interactive_regions(&Value::Array(many)).len(),
            MAX_INTERACTIVE_REGIONS
        );
    }

    #[test]
    fn viewport_requires_positive_finite_dimensions() {
        assert_eq!(
            normalize_interactive_viewport(&json!({"width": 400, "height": 300})),
            Some(viewport())
        );
        assert_eq!(
            normalize_interactive_viewport(&json!({"width": 0, "height": 300})),
            None
        );
        assert_eq!(
            normalize_interactive_viewport(&json!({"width": 400})),
            None
        );
        assert_eq!(normalize_interactive_viewport(&json!([])), None);
    }

    #[test]
    fn clamping_clips_to_the_viewport() {
        let clamped = clamp_rect_to_viewport(rect(-10.0, 290.0, 50.0, 20.0), viewport())
            .expect("clamped");
        assert_eq!(clamped, rect(0.0, 290.0, 40.0, 10.0));
        assert_eq!(
            clamp_rect_to_viewport(rect(500.0, 500.0, 10.0, 10.0), viewport()),
            None
        );
    }

    #[test]
    fn hit_test_is_inclusive_on_every_edge() {
        let regions = [rect(10.0, 10.0, 100.0, 50.0)];
        assert!(is_point_in_interactive_regions(10.0, 10.0, &regions));
        assert!(is_point_in_interactive_regions(110.0, 60.0, &regions));
        assert!(is_point_in_interactive_regions(60.0, 35.0, &regions));
        assert!(!is_point_in_interactive_regions(9.999, 35.0, &regions));
        assert!(!is_point_in_interactive_regions(60.0, 60.001, &regions));
        assert!(!is_point_in_interactive_regions(0.0, 0.0, &[]));
    }

    #[test]
    fn topmost_region_is_the_last_painted_one() {
        let regions = [
            rect(0.0, 0.0, 100.0, 100.0),
            rect(20.0, 20.0, 40.0, 40.0),
        ];
        assert_eq!(topmost_region(30.0, 30.0, &regions), Some(1));
        assert_eq!(topmost_region(90.0, 90.0, &regions), Some(0));
        assert_eq!(topmost_region(200.0, 200.0, &regions), None);
    }

    #[test]
    fn screen_points_map_through_scale_and_offset() {
        let bounds = Rect::new(100.0, 50.0, 800.0, 600.0);
        let viewport = InteractiveViewport::new(400.0, 300.0);
        let local = screen_point_to_viewport_point(Point::new(500.0, 350.0), bounds, viewport);
        assert_eq!(local, Point::new(200.0, 150.0));

        let degenerate = Rect::new(10.0, 20.0, 0.0, 0.0);
        let local = screen_point_to_viewport_point(Point::new(30.0, 40.0), degenerate, viewport);
        assert_eq!(local, Point::new(20.0, 20.0));
    }

    #[test]
    fn poll_runs_every_forty_milliseconds() {
        let mut state = PointerPollState::new();
        state.set_interactive_regions(vec![rect(0.0, 0.0, 100.0, 100.0)], Some(viewport()));
        let bounds = Rect::new(0.0, 0.0, 400.0, 300.0);
        assert!(state.tick(0, bounds, Point::new(10.0, 10.0)).is_some());
        assert!(state.tick(39, bounds, Point::new(10.0, 10.0)).is_none());
        assert!(state.tick(40, bounds, Point::new(10.0, 10.0)).is_some());
        assert!(state.tick(79, bounds, Point::new(10.0, 10.0)).is_none());
    }

    #[test]
    fn poll_toggles_ignore_only_when_the_answer_changes() {
        let mut state = PointerPollState::new();
        state.set_interactive_regions(vec![rect(10.0, 10.0, 50.0, 50.0)], Some(viewport()));
        let bounds = Rect::new(0.0, 0.0, 400.0, 300.0);

        let inside = state.tick(0, bounds, Point::new(20.0, 20.0)).expect("poll");
        assert_eq!(
            inside,
            PointerDecision {
                ignore: false,
                changed: false,
                inside: true
            }
        );

        let outside = state.tick(40, bounds, Point::new(200.0, 200.0)).expect("poll");
        assert_eq!(
            outside,
            PointerDecision {
                ignore: true,
                changed: true,
                inside: false
            }
        );

        let still_outside = state.tick(80, bounds, Point::new(250.0, 250.0)).expect("poll");
        assert!(still_outside.ignore);
        assert!(!still_outside.changed);
    }

    #[test]
    fn empty_regions_force_an_interactive_first_frame() {
        let mut state = PointerPollState::new();
        let bounds = Rect::new(0.0, 0.0, 400.0, 300.0);
        let decision = state.tick(0, bounds, Point::new(0.0, 0.0)).expect("poll");
        assert!(!decision.ignore);
        assert!(decision.inside);
    }

    #[test]
    fn pointer_down_keeps_the_window_interactive_during_a_drag() {
        let mut state = PointerPollState::new();
        state.set_interactive_regions(vec![rect(10.0, 10.0, 20.0, 20.0)], Some(viewport()));
        let bounds = Rect::new(0.0, 0.0, 400.0, 300.0);
        let _ = state.tick(0, bounds, Point::new(200.0, 200.0));
        assert!(state.ignoring());

        state.set_pointer_down(true);
        let decision = state.tick(40, bounds, Point::new(200.0, 200.0)).expect("poll");
        assert!(!decision.ignore);
        assert!(!state.ignoring());

        state.set_pointer_down(false);
        let decision = state.tick(80, bounds, Point::new(200.0, 200.0)).expect("poll");
        assert!(decision.ignore);
    }

    #[test]
    fn new_regions_evaluate_immediately_without_waiting_for_the_interval() {
        let mut state = PointerPollState::new();
        let bounds = Rect::new(0.0, 0.0, 400.0, 300.0);
        let first = state.tick(0, bounds, Point::new(200.0, 200.0)).expect("first");
        // No regions yet: the window stays interactive (Electron behaviour).
        assert!(!first.ignore);
        assert!(!state.ignoring());

        // A dirty region set bypasses the 40 ms interval and immediately makes
        // the area outside the single region click-through.
        state.set_interactive_regions(vec![rect(0.0, 0.0, 50.0, 50.0)], Some(viewport()));
        let decision = state.tick(5, bounds, Point::new(200.0, 200.0)).expect("immediate");
        assert!(decision.ignore);
        assert!(decision.changed);
    }

    #[test]
    fn reset_clears_everything_and_requests_an_interactive_window() {
        let mut state = PointerPollState::new();
        state.set_interactive_regions(vec![rect(0.0, 0.0, 1.0, 1.0)], Some(viewport()));
        let _ = state.tick(0, Rect::new(0.0, 0.0, 400.0, 300.0), Point::new(200.0, 200.0));
        assert!(state.ignoring());

        let decision = state.reset().expect("reset");
        assert!(!decision.ignore);
        assert!(decision.changed);
        assert!(state.regions().is_empty());
        assert_eq!(state.viewport(), None);
        assert!(state.reset().is_none());
    }
}
