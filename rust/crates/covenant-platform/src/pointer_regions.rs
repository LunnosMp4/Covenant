//! Renderer-driven click-through hit testing.
//!
//! Ported from `src/main/windows/pointerRegions.ts` and the Windows half of
//! `src/main/windows/index.ts`. The renderer reports the rectangles of its
//! `[data-interactive-surface]` nodes in CSS pixels; the platform layer maps
//! the OS cursor position into that space and toggles the window's transparent
//! mouse style. Electron installed a system-wide low-level mouse hook
//! (`WH_MOUSE_LL`) to forward mouse moves; the native port keeps the 40 ms
//! cursor poll instead, which never intercepts input for other applications.
//!
//! The rect list is untrusted renderer input: it is capped, every number must
//! be finite and zero-sized rectangles are dropped.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Upper bound on renderer-reported rectangles (defensive against bad IPC).
pub const MAX_INTERACTIVE_REGIONS: usize = 128;

/// A rectangle in renderer CSS pixels, relative to the viewport origin.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InteractiveRect {
    /// Left edge, CSS pixels.
    pub x: f64,
    /// Top edge, CSS pixels.
    pub y: f64,
    /// Positive width, CSS pixels.
    pub width: f64,
    /// Positive height, CSS pixels.
    pub height: f64,
}

impl InteractiveRect {
    /// Builds a rectangle; callers should run it through
    /// [`normalize_interactive_regions`] when the source is a renderer.
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Inclusive containment, matching `isPointInInteractiveRegions`.
    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.width && y >= self.y && y <= self.y + self.height
    }
}

/// The renderer's inner size in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InteractiveViewport {
    /// Positive viewport width.
    pub width: f64,
    /// Positive viewport height.
    pub height: f64,
}

/// A point in either screen or viewport space.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    /// Horizontal coordinate.
    pub x: f64,
    /// Vertical coordinate.
    pub y: f64,
}

/// A window's content bounds, in DIPs (logical pixels).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowBounds {
    /// Left edge on the virtual desktop.
    pub x: f64,
    /// Top edge on the virtual desktop.
    pub y: f64,
    /// Content width in DIPs.
    pub width: f64,
    /// Content height in DIPs.
    pub height: f64,
}

impl WindowBounds {
    /// Builds bounds; non-finite values are caller error, not renderer input.
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

fn finite_number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

/// Sanitizes rectangles coming from the renderer.
///
/// Anything malformed, non-finite or zero-sized is dropped and the list is
/// capped at [`MAX_INTERACTIVE_REGIONS`] so a compromised renderer cannot make
/// the hit test arbitrarily expensive.
pub fn normalize_interactive_regions(value: &Value) -> Vec<InteractiveRect> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut regions = Vec::with_capacity(items.len().min(MAX_INTERACTIVE_REGIONS));
    for item in items.iter().take(MAX_INTERACTIVE_REGIONS) {
        let Some(object) = item.as_object() else {
            continue;
        };
        let x = finite_number(object.get("x"));
        let y = finite_number(object.get("y"));
        let width = finite_number(object.get("width"));
        let height = finite_number(object.get("height"));
        let (Some(x), Some(y), Some(width), Some(height)) = (x, y, width, height) else {
            continue;
        };
        if width <= 0.0 || height <= 0.0 {
            continue;
        }
        regions.push(InteractiveRect::new(x, y, width, height));
    }
    regions
}

/// Sanitizes the renderer's viewport size; malformed payloads return `None`
/// so the caller keeps the previous viewport.
pub fn normalize_interactive_viewport(value: &Value) -> Option<InteractiveViewport> {
    let object = value.as_object()?;
    let width = finite_number(object.get("width"))?;
    let height = finite_number(object.get("height"))?;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(InteractiveViewport { width, height })
}

/// Inclusive hit test over every reported rectangle.
pub fn is_point_in_interactive_regions(x: f64, y: f64, regions: &[InteractiveRect]) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    regions.iter().any(|region| region.contains(x, y))
}

/// Converts a screen-space cursor point into the renderer's CSS-pixel space.
///
/// `bounds` is the window's content area in DIPs; `viewport` is the renderer's
/// inner size in CSS pixels. They normally match 1:1, but the independent X/Y
/// scale keeps the hit test correct when zoom or DPI handling diverges.
pub fn screen_point_to_viewport_point(
    point: Point,
    bounds: WindowBounds,
    viewport: InteractiveViewport,
) -> Point {
    let scale_x = if bounds.width > 0.0 && viewport.width > 0.0 {
        bounds.width / viewport.width
    } else {
        1.0
    };
    let scale_y = if bounds.height > 0.0 && viewport.height > 0.0 {
        bounds.height / viewport.height
    } else {
        1.0
    };
    Point {
        x: (point.x - bounds.x) / scale_x,
        y: (point.y - bounds.y) / scale_y,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalization_drops_malformed_and_zero_sized_regions() {
        let raw = json!([
            { "x": 10, "y": 20, "width": 100, "height": 40 },
            { "x": 1, "y": 2, "width": 0, "height": 10 },
            { "x": 1, "y": 2, "width": 10, "height": -3 },
            { "x": "10", "y": 20, "width": 100, "height": 40 },
            { "x": 1, "y": 2, "width": 10 },
            "not an object",
            null,
            { "x": 5.5, "y": 6.5, "width": 7.5, "height": 8.5 }
        ]);
        let regions = normalize_interactive_regions(&raw);
        assert_eq!(
            regions,
            vec![
                InteractiveRect::new(10.0, 20.0, 100.0, 40.0),
                InteractiveRect::new(5.5, 6.5, 7.5, 8.5),
            ]
        );
        assert!(normalize_interactive_regions(&json!("nope")).is_empty());
        assert!(normalize_interactive_regions(&Value::Null).is_empty());
    }

    #[test]
    fn normalization_caps_the_region_count() {
        let items = (0..(MAX_INTERACTIVE_REGIONS + 50))
            .map(|index| json!({ "x": index, "y": 0, "width": 10, "height": 10 }))
            .collect::<Vec<_>>();
        let regions = normalize_interactive_regions(&Value::Array(items));
        assert_eq!(regions.len(), MAX_INTERACTIVE_REGIONS);
        assert_eq!(regions.last().map(|rect| rect.x), Some(127.0));
    }

    #[test]
    fn viewport_requires_positive_finite_dimensions() {
        assert_eq!(
            normalize_interactive_viewport(&json!({ "width": 750, "height": 400.5 })),
            Some(InteractiveViewport {
                width: 750.0,
                height: 400.5
            })
        );
        for raw in [
            json!({ "width": 0, "height": 10 }),
            json!({ "width": 10, "height": -1 }),
            json!({ "width": "10", "height": 10 }),
            json!({ "width": 10 }),
            json!(null),
            json!([]),
        ] {
            assert_eq!(normalize_interactive_viewport(&raw), None, "{raw}");
        }
    }

    #[test]
    fn hit_test_is_inclusive_on_edges() {
        let regions = [InteractiveRect::new(10.0, 20.0, 100.0, 40.0)];
        assert!(is_point_in_interactive_regions(10.0, 20.0, &regions));
        assert!(is_point_in_interactive_regions(110.0, 60.0, &regions));
        assert!(is_point_in_interactive_regions(50.0, 40.0, &regions));
        assert!(!is_point_in_interactive_regions(9.9, 40.0, &regions));
        assert!(!is_point_in_interactive_regions(110.1, 40.0, &regions));
        assert!(!is_point_in_interactive_regions(f64::NAN, 40.0, &regions));
        assert!(!is_point_in_interactive_regions(0.0, 0.0, &[]));
    }

    #[test]
    fn screen_points_scale_into_viewport_space() {
        let bounds = WindowBounds::new(100.0, 50.0, 800.0, 600.0);
        let viewport = InteractiveViewport {
            width: 1600.0,
            height: 600.0,
        };
        let point = screen_point_to_viewport_point(Point { x: 500.0, y: 350.0 }, bounds, viewport);
        assert_eq!(point, Point { x: 800.0, y: 300.0 });

        // Outside the window is still reported; the caller decides.
        let outside = screen_point_to_viewport_point(Point { x: 0.0, y: 0.0 }, bounds, viewport);
        assert_eq!(
            outside,
            Point {
                x: -200.0,
                y: -50.0
            }
        );
    }

    #[test]
    fn degenerate_bounds_do_not_divide_by_zero() {
        let point = screen_point_to_viewport_point(
            Point { x: 12.0, y: 34.0 },
            WindowBounds::new(2.0, 2.0, 0.0, -5.0),
            InteractiveViewport {
                width: 800.0,
                height: 600.0,
            },
        );
        assert_eq!(point, Point { x: 10.0, y: 32.0 });
    }

    #[test]
    fn high_dpi_mapping_round_trips_a_known_rect() {
        // 2x display: 400 DIPs of window render 800 CSS pixels.
        let bounds = WindowBounds::new(-400.0, 0.0, 400.0, 300.0);
        let viewport = InteractiveViewport {
            width: 800.0,
            height: 600.0,
        };
        let region = InteractiveRect::new(200.0, 100.0, 200.0, 100.0);
        let cursor = screen_point_to_viewport_point(
            Point {
                x: -250.0,
                y: 100.0,
            },
            bounds,
            viewport,
        );
        assert_eq!(cursor, Point { x: 300.0, y: 200.0 });
        assert!(is_point_in_interactive_regions(
            cursor.x,
            cursor.y,
            &[region]
        ));
    }
}
