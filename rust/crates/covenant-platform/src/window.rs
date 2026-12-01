//! Native window options and platform materials.
//!
//! Ported from the `BrowserWindow` construction and click-through helpers in
//! `src/main/windows/index.ts`. This module deliberately does **not** depend on
//! Slint (or any other toolkit): the app owns its own window and passes raw
//! handles in, which keeps the platform crate testable and the UI crate free to
//! change renderers.
//!
//! | Feature | Windows | macOS | Linux |
//! |---|---|---|---|
//! | frameless/transparent/always-on-top/skip-taskbar | app window flags | app window flags | app window flags |
//! | vibrancy | n/a | [`apply_macos_vibrancy`] | no-op |
//! | acrylic / Mica | [`apply_windows_acrylic`] | n/a | no-op |
//! | click-through | [`set_click_through`] | [`set_click_through`] | no-op (no portable API) |
//!
//! The command bar is intentionally *not* vibrancy-backed at the window level:
//! it is oversized to host popups and panels, so a window-wide material would
//! paint a large rectangle. These helpers exist for the settings window and for
//! future surfaces; the caller decides when to use them.

use std::ffi::c_void;

use raw_window_handle::RawWindowHandle;

#[cfg(any(windows, target_os = "macos"))]
use crate::PlatformError;
use crate::Result;

/// Minimum command-bar window width (`WINDOW_WIDTH`).
pub const WINDOW_MIN_WIDTH: f64 = 800.0;
/// Minimum command-bar window height (`WINDOW_BASE_HEIGHT`).
pub const WINDOW_BASE_HEIGHT: f64 = 520.0;
/// Fraction of the monitor work area the expanded window covers.
pub const WINDOW_EXPANDED_RATIO: f64 = 0.8;
/// Gap between the window bottom and the work-area bottom.
pub const WINDOW_BOTTOM_MARGIN: f64 = 48.0;

/// A rectangle in logical pixels (DIPs).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

impl Rect {
    /// Builds a rectangle.
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Replaces non-finite edges with zero; negative sizes clamp to zero.
    pub fn sanitized(self) -> Self {
        let number = |value: f64| if value.is_finite() { value } else { 0.0 };
        Self {
            x: number(self.x),
            y: number(self.y),
            width: number(self.width).max(0.0),
            height: number(self.height).max(0.0),
        }
    }
}

/// The monitor selected for the next `show()` (cursor display in Electron).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorInfo {
    /// Work area, excluding the dock/taskbar.
    pub work_area: Rect,
    /// Backing scale factor (2.0 on a Retina/200 % display).
    pub scale_factor: f64,
}

impl MonitorInfo {
    /// Builds monitor info; `scale_factor` falls back to `1.0` when invalid.
    pub fn new(work_area: Rect, scale_factor: f64) -> Self {
        let scale_factor = if scale_factor.is_finite() && scale_factor >= 0.5 {
            scale_factor
        } else {
            1.0
        };
        Self {
            work_area: work_area.sanitized(),
            scale_factor,
        }
    }
}

/// The attributes applied to the main command window.
///
/// Sizes and positions are logical pixels. Use [`WindowOptions::physical_size`]
/// when a toolkit needs backing-store pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowOptions {
    /// Window left edge on the virtual desktop.
    pub x: i32,
    /// Window top edge on the virtual desktop.
    pub y: i32,
    /// Logical width.
    pub width: u32,
    /// Logical height.
    pub height: u32,
    /// Monitor backing scale at creation time.
    pub scale_factor: f64,
    /// Keep above normal windows (`alwaysOnTop: true`).
    pub always_on_top: bool,
    /// Hide the OS title bar (`frame: false`).
    pub frameless: bool,
    /// Request a transparent backing surface.
    pub transparent: bool,
    /// Keep the window out of the taskbar/dock switcher.
    pub skip_taskbar: bool,
    /// Disable the native drop shadow.
    pub no_shadow: bool,
}

impl WindowOptions {
    /// The shipped command-bar geometry: 80 % of the work area, at least
    /// 800×520, horizontally centred and 48 px above the bottom edge.
    pub fn bottom_centered(monitor: MonitorInfo) -> Self {
        let work = monitor.work_area.sanitized();
        let width = js_round((work.width * WINDOW_EXPANDED_RATIO).max(WINDOW_MIN_WIDTH));
        let height = js_round((work.height * WINDOW_EXPANDED_RATIO).max(WINDOW_BASE_HEIGHT));
        let x = js_round(work.x + (work.width - width) / 2.0);
        let y = js_round(work.y + work.height - height - WINDOW_BOTTOM_MARGIN);
        Self {
            x: to_i32(x),
            y: to_i32(y),
            width: to_u32(width),
            height: to_u32(height),
            scale_factor: monitor.scale_factor,
            always_on_top: true,
            frameless: true,
            transparent: true,
            skip_taskbar: true,
            no_shadow: true,
        }
    }

    /// Backing-store size for a toolkit that works in physical pixels.
    pub fn physical_size(&self) -> (u32, u32) {
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        (
            js_round(f64::from(self.width) * scale).max(0.0) as u32,
            js_round(f64::from(self.height) * scale).max(0.0) as u32,
        )
    }
}

/// JavaScript `Math.round`: halves go towards positive infinity, so a
/// negative monitor coordinate rounds the same way the Electron app did.
fn js_round(value: f64) -> f64 {
    if value.is_finite() {
        (value + 0.5).floor()
    } else {
        0.0
    }
}

fn to_i32(value: f64) -> i32 {
    if value.is_finite() {
        value.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
    } else {
        0
    }
}

fn to_u32(value: f64) -> u32 {
    if value.is_finite() {
        value.clamp(0.0, f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

/// Adds a behind-window `NSVisualEffectView` to an `NSWindow`.
///
/// `ns_window_ptr` must be a live `NSWindow*` owned by the caller; the pointer
/// is never retained past the call. Must run on the main thread.
///
/// No-op on every non-macOS target (returns `Ok(())`).
#[cfg(target_os = "macos")]
pub fn apply_macos_vibrancy(ns_window_ptr: *mut c_void) -> Result<()> {
    use objc2::rc::Retained;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
        NSVisualEffectView, NSWindow,
    };

    if ns_window_ptr.is_null() {
        return Err(PlatformError::Window(
            "NSWindow pointer must not be null".to_string(),
        ));
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return Err(PlatformError::Window(
            "vibrancy must be applied on the main thread".to_string(),
        ));
    };

    // SAFETY: the caller guarantees `ns_window_ptr` is a valid `NSWindow*`
    // that outlives this call; it is only borrowed for its content view.
    let window: &NSWindow = unsafe { &*(ns_window_ptr as *const NSWindow) };
    let Some(content) = window.contentView() else {
        return Err(PlatformError::Window(
            "NSWindow has no content view".to_string(),
        ));
    };

    let effect: Retained<NSVisualEffectView> = NSVisualEffectView::new(mtm);
    effect.setMaterial(NSVisualEffectMaterial::HUDWindow);
    effect.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    effect.setState(NSVisualEffectState::Active);
    effect.setFrame(content.bounds());
    content.addSubview(&effect);
    Ok(())
}

/// No-op on non-macOS targets.
#[cfg(not(target_os = "macos"))]
pub fn apply_macos_vibrancy(ns_window_ptr: *mut c_void) -> Result<()> {
    let _ = ns_window_ptr;
    Ok(())
}

/// Applies the Windows 11 acrylic system backdrop and dark title bar.
///
/// Windows 10 does not implement `DWMWA_SYSTEMBACKDROP_TYPE`; the call then
/// fails and the error is returned so the caller can keep its transparent
/// background. No-op on every non-Windows target (returns `Ok(())`).
#[cfg(windows)]
pub fn apply_windows_acrylic(hwnd: *mut c_void) -> Result<()> {
    use std::mem::size_of;

    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
    };

    if hwnd.is_null() {
        return Err(PlatformError::Window("HWND must not be null".to_string()));
    }
    let handle = HWND(hwnd);

    let backdrop = DWMSBT_TRANSIENTWINDOW;
    // SAFETY: `handle` is a live HWND supplied by the caller and the value
    // pointer/size pair describes a stack `DWM_SYSTEMBACKDROP_TYPE`.
    let backdrop_result = unsafe {
        DwmSetWindowAttribute(
            handle,
            DWMWA_SYSTEMBACKDROP_TYPE,
            std::ptr::from_ref(&backdrop).cast::<c_void>(),
            size_of::<i32>() as u32,
        )
    };

    // `DWMWA_USE_IMMERSIVE_DARK_MODE` takes a Win32 BOOL (i32) pointer.
    let dark: i32 = 1;
    // SAFETY: same contract as above, with a stack `i32`.
    let dark_result = unsafe {
        DwmSetWindowAttribute(
            handle,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            std::ptr::from_ref(&dark).cast::<c_void>(),
            size_of::<i32>() as u32,
        )
    };

    if backdrop_result.is_err() && dark_result.is_err() {
        return Err(PlatformError::Window(
            "DWM rejects system backdrop attributes (Windows 10?)".to_string(),
        ));
    }
    Ok(())
}

/// No-op on non-Windows targets.
#[cfg(not(windows))]
pub fn apply_windows_acrylic(hwnd: *mut c_void) -> Result<()> {
    let _ = hwnd;
    Ok(())
}

/// Toggles whether the window receives mouse input.
///
/// * Windows: adds/removes `WS_EX_TRANSPARENT` (keeping `WS_EX_LAYERED`) with
///   `SetWindowLongW`, matching Electron's `setIgnoreMouseEvents`.
/// * macOS: `-[NSWindow setIgnoresMouseEvents:]` on the view's window.
/// * Linux: no-op — there is no portable per-window input passthrough across
///   X11/Wayland compositors, so the command bar stays interactive. The
///   renderer still reports regions; the app simply does not apply them.
pub fn set_click_through(window: RawWindowHandle, enabled: bool) -> Result<()> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongW, SetWindowLongW, GWL_EXSTYLE, WS_EX_LAYERED, WS_EX_TRANSPARENT,
        };

        let RawWindowHandle::Win32(handle) = window else {
            return Err(PlatformError::Window(
                "expected a Win32 window handle".to_string(),
            ));
        };
        let hwnd = HWND(handle.hwnd.get() as *mut c_void);

        // SAFETY: `hwnd` comes from a live `RawWindowHandle::Win32` owned by the
        // caller, and `GWL_EXSTYLE` is a valid index for `GetWindowLongW`.
        let current = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
        let mut style = current as u32;
        if enabled {
            style |= WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
        } else {
            style &= !WS_EX_TRANSPARENT.0;
        }
        if style != current as u32 {
            // SAFETY: same live HWND; the value is a `LONG_PTR`-compatible
            // extended window style.
            unsafe {
                SetWindowLongW(hwnd, GWL_EXSTYLE, style as i32);
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::NSView;

        let RawWindowHandle::AppKit(handle) = window else {
            return Err(PlatformError::Window(
                "expected an AppKit window handle".to_string(),
            ));
        };
        // SAFETY: `ns_view` is the live NSView* backing the window handle the
        // caller passed; the borrow does not escape this call.
        let view: &NSView = unsafe { &*(handle.ns_view.as_ptr() as *const NSView) };
        let Some(ns_window) = view.window() else {
            return Err(PlatformError::Window(
                "NSView is not attached to an NSWindow".to_string(),
            ));
        };
        ns_window.setIgnoresMouseEvents(enabled);
        Ok(())
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (window, enabled);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(width: f64, height: f64) -> MonitorInfo {
        MonitorInfo::new(Rect::new(0.0, 0.0, width, height), 1.0)
    }

    #[test]
    fn command_bar_covers_80_percent_and_sits_above_the_dock() {
        let options = WindowOptions::bottom_centered(monitor(1920.0, 1080.0));
        assert_eq!((options.width, options.height), (1536, 864));
        assert_eq!((options.x, options.y), (192, 168));
        assert!(options.always_on_top);
        assert!(options.frameless);
        assert!(options.transparent);
        assert!(options.skip_taskbar);
        assert!(options.no_shadow);
        assert_eq!(options.scale_factor, 1.0);
    }

    #[test]
    fn fractional_work_areas_round_like_javascript() {
        let options = WindowOptions::bottom_centered(monitor(1366.0, 768.0));
        assert_eq!(options.width, 1093);
        assert_eq!(options.height, 614);
        assert_eq!(options.x, 137);
        assert_eq!(options.y, 106);
    }

    #[test]
    fn minimum_size_wins_on_small_monitors() {
        let options = WindowOptions::bottom_centered(monitor(640.0, 480.0));
        assert_eq!((options.width, options.height), (800, 520));
        assert_eq!((options.x, options.y), (-80, -88));
    }

    #[test]
    fn negative_origins_for_secondary_displays() {
        let info = MonitorInfo::new(Rect::new(-2560.0, -200.0, 2560.0, 1440.0), 1.0);
        let options = WindowOptions::bottom_centered(info);
        assert_eq!((options.width, options.height), (2048, 1152));
        assert_eq!(options.x, -2304);
        assert_eq!(options.y, 40);
    }

    #[test]
    fn invalid_monitor_metrics_fall_back_to_the_minimum_window() {
        let info = MonitorInfo::new(Rect::new(f64::NAN, 0.0, f64::NAN, -1.0), f64::NAN);
        let options = WindowOptions::bottom_centered(info);
        assert_eq!((options.width, options.height), (800, 520));
        assert_eq!((options.x, options.y), (-400, -568));
        assert_eq!(options.scale_factor, 1.0);
    }

    #[test]
    fn physical_size_uses_the_backing_scale() {
        let info = MonitorInfo::new(Rect::new(0.0, 0.0, 1920.0, 1080.0), 2.0);
        let options = WindowOptions::bottom_centered(info);
        assert_eq!(options.physical_size(), (3072, 1728));

        let mut invalid = options;
        invalid.scale_factor = f64::NAN;
        assert_eq!(invalid.physical_size(), (1536, 864));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_window_materials_and_click_through_are_documented_noops() {
        assert!(apply_macos_vibrancy(std::ptr::null_mut()).is_ok());
        assert!(apply_windows_acrylic(std::ptr::null_mut()).is_ok());
        let dummy = RawWindowHandle::Xlib(raw_window_handle::XlibWindowHandle::new(0));
        assert!(set_click_through(dummy, true).is_ok());
        assert!(set_click_through(dummy, false).is_ok());
    }
}
