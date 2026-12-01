//! Operating-system adapters for Covenant.
//!
//! This crate is the only place that talks to the OS directly: window
//! attributes (vibrancy/acrylic/click-through), the tray icon, global
//! shortcuts, clipboard capture, pseudo-terminals, installed applications,
//! fonts, native notifications and keychain-backed secrets. Everything above
//! it (`covenant-app`, `covenant-ui`) goes through [`host::Host`] or the module
//! APIs, which keeps the UI thread free of blocking I/O.
//!
//! # Platform behaviour
//!
//! * Linux: window materials and click-through are no-ops (documented in
//!   [`window`]); global shortcuts work on X11 and degrade to an error on
//!   Wayland; the tray uses StatusNotifierItem (`ksni`), so left-click events
//!   are not delivered by every host — the context menu is the reliable path.
//! * Windows: DWM acrylic is best-effort (Windows 11 22H2+); click-through
//!   toggles `WS_EX_TRANSPARENT | WS_EX_LAYERED` with `SetWindowLongW`.
//! * macOS: vibrancy adds an `NSVisualEffectView`; click-through calls
//!   `-[NSWindow setIgnoresMouseEvents:]`.
//!
//! # Safety
//!
//! The only `unsafe` blocks are FFI calls in [`window`], each preceded by a
//! `// SAFETY:` comment that describes the pointer's provenance and lifetime.

pub mod apps;
pub mod clipboard;
pub mod fonts;
pub mod host;
pub mod hotkeys;
pub mod notify;
pub mod pointer_regions;
pub mod pty;
pub mod secrets;
pub mod tray;
pub mod window;

use std::io;
use std::path::PathBuf;

/// Errors raised by the platform layer.
///
/// Adapters that must not abort the caller (notifications, shortcut
/// registration, optional window materials) either return a boolean or collect
/// a non-fatal error list instead of returning this type.
#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    /// The adapter exists but does nothing on this OS.
    #[error("not supported on this platform: {0}")]
    Unsupported(&'static str),
    /// A filesystem operation failed.
    #[error("I/O error at {path}: {source}")]
    Io {
        /// File or directory that was being accessed.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// Clipboard access failed.
    #[error("clipboard error: {0}")]
    Clipboard(String),
    /// Global-shortcut manager failure (Wayland sessions commonly refuse).
    #[error("global shortcut error: {0}")]
    Hotkey(String),
    /// Tray creation or update failed.
    #[error("tray error: {0}")]
    Tray(String),
    /// Pseudo-terminal failure.
    #[error("terminal error: {0}")]
    Pty(String),
    /// Application discovery or launch failure.
    #[error("application error: {0}")]
    Apps(String),
    /// Font enumeration or resolution failure.
    #[error("font error: {0}")]
    Fonts(String),
    /// Native notification failure.
    #[error("notification error: {0}")]
    Notification(String),
    /// Secret storage failure.
    #[error("secret storage error: {0}")]
    Secret(String),
    /// Window attribute failure (invalid handle, unsupported DWM attribute).
    #[error("window error: {0}")]
    Window(String),
    /// Anything that does not fit a category; the message is user-facing.
    #[error("{0}")]
    Internal(String),
}

impl PlatformError {
    /// Wraps an I/O error together with the path that was being touched.
    pub fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    /// True when the failure only means "this OS has no such feature".
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported(_))
    }
}

/// Convenience result alias for the platform layer.
pub type Result<T> = std::result::Result<T, PlatformError>;

pub use apps::{
    discover_linux_desktop_apps, launch_app, parse_desktop_entry, parse_exec_command,
    scan_installed_apps, AppCatalog, AppScanOptions, DesktopEntry, APPS_CACHE_FILE,
};
pub use clipboard::{
    capture_clipboard, snapshot_fingerprint, ClipboardWatcher, ClipboardWatcherConfig,
    RawClipboardSnapshot, DEFAULT_POLL_INTERVAL,
};
pub use fonts::FontCatalog;
pub use host::{
    AppsRefreshedCallback, ClipboardCaptureCallback, FontCatalogCallback, Host, HostPaths,
    NativeHost, PtyExitCallback, PtyOutputCallback, ShortcutCallback,
};
pub use hotkeys::{
    parse_accelerator, shortcuts_from_config, HotkeyManager, HotkeyParseError,
    HotkeyRegistrationError, ShortcutAction, SHORTCUT_COUNT,
};
pub use notify::{notifications_supported, notify, NotificationAction};
pub use pointer_regions::{
    is_point_in_interactive_regions, normalize_interactive_regions, normalize_interactive_viewport,
    screen_point_to_viewport_point, InteractiveRect, InteractiveViewport, Point, WindowBounds,
    MAX_INTERACTIVE_REGIONS,
};
pub use pty::{default_shell, PtyOptions, PtySession};
pub use secrets::{default_secret_store, redact, KeyringSecretStore, KEYRING_SERVICE};
pub use tray::{create_tray, decode_icon, TrayCommand, TrayHandle, TrayIconVariant, TrayOptions};
pub use window::{
    apply_macos_vibrancy, apply_windows_acrylic, set_click_through, MonitorInfo, Rect,
    WindowOptions, WINDOW_BASE_HEIGHT, WINDOW_BOTTOM_MARGIN, WINDOW_EXPANDED_RATIO,
    WINDOW_MIN_WIDTH,
};

pub use covenant_core::launcher::InstalledApp;
