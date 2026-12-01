//! System tray icon and menu.
//!
//! Ported from `createTray`/`refreshTray` in `src/main/windows/index.ts` and
//! `trayIcon.ts`. The two Electron artwork files are embedded so the tray works
//! from a single binary. The menu is the reliable interaction on Linux
//! (StatusNotifierItem has no portable left-click event); the optional
//! left-click callback is delivered on Windows and macOS.
//!
//! Create the tray on the UI thread: Windows and macOS require a running event
//! loop, and `tray-icon` panics/errors otherwise on those platforms. Dropping
//! the handle removes the icon, which also prevents the Windows "ghost icon".

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::{PlatformError, Result};

/// Original artwork (256×256 RGBA PNG) used on Windows/Linux.
pub const LIGHT_ICON_PNG: &[u8] = include_bytes!("../assets/tray-icon-light.png");
/// Alternative artwork selected on macOS dark menu bars.
pub const DARK_ICON_PNG: &[u8] = include_bytes!("../assets/tray-icon-dark.png");

/// How often the event pumps check their stop flag.
const PUMP_POLL: Duration = Duration::from_millis(50);

/// Tray menu entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrayCommand {
    /// Show the command bar.
    Open,
    /// Open the settings window.
    Settings,
    /// Open the tasks surface.
    Tasks,
    /// Open the notes surface.
    Notes,
    /// Open the clipboard history.
    Paste,
    /// Open the Covenant Code surface.
    Code,
    /// Quit the application (dispatched so media/session cleanup can run).
    Quit,
}

impl TrayCommand {
    /// Menu order, without the separator before Quit.
    pub const ALL: [TrayCommand; 7] = [
        TrayCommand::Open,
        TrayCommand::Settings,
        TrayCommand::Tasks,
        TrayCommand::Notes,
        TrayCommand::Paste,
        TrayCommand::Code,
        TrayCommand::Quit,
    ];

    /// Stable menu id (also used by the event dispatcher).
    pub const fn id(self) -> &'static str {
        match self {
            TrayCommand::Open => "open",
            TrayCommand::Settings => "settings",
            TrayCommand::Tasks => "tasks",
            TrayCommand::Notes => "notes",
            TrayCommand::Paste => "paste",
            TrayCommand::Code => "code",
            TrayCommand::Quit => "quit",
        }
    }

    /// User-visible menu label.
    pub const fn label(self) -> &'static str {
        match self {
            TrayCommand::Open => "Open Covenant",
            TrayCommand::Settings => "Settings…",
            TrayCommand::Tasks => "Tasks",
            TrayCommand::Notes => "Notes",
            TrayCommand::Paste => "Clipboard",
            TrayCommand::Code => "Covenant Code",
            TrayCommand::Quit => "Quit Covenant",
        }
    }

    /// Resolves a menu id; unknown ids are ignored instead of panicking.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|command| command.id() == id)
    }
}

/// Which embedded artwork to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayIconVariant {
    /// Default artwork (light menu bars, Windows, Linux).
    Light,
    /// Dark-menu-bar artwork (macOS "dark" appearance).
    Dark,
}

impl TrayIconVariant {
    /// Raw PNG bytes for this variant.
    pub const fn png(self) -> &'static [u8] {
        match self {
            TrayIconVariant::Light => LIGHT_ICON_PNG,
            TrayIconVariant::Dark => DARK_ICON_PNG,
        }
    }
}

/// Callbacks and initial state for [`create_tray`].
pub struct TrayOptions {
    /// Tooltip, typically `Covenant - Alt+Space`.
    pub tooltip: String,
    /// Initial artwork.
    pub icon: TrayIconVariant,
    /// Invoked for every menu selection, on a tray worker thread; the app must
    /// marshal the action onto its UI/event loop.
    pub on_command: Box<dyn Fn(TrayCommand) + Send + Sync>,
    /// Invoked on a left click (Windows/macOS; not all Linux hosts), on the
    /// tray worker thread.
    pub on_left_click: Box<dyn Fn() + Send + Sync>,
}

impl TrayOptions {
    /// Builds options with the light icon.
    pub fn new<C, L>(tooltip: impl Into<String>, on_command: C, on_left_click: L) -> Self
    where
        C: Fn(TrayCommand) + Send + Sync + 'static,
        L: Fn() + Send + Sync + 'static,
    {
        Self {
            tooltip: tooltip.into(),
            icon: TrayIconVariant::Light,
            on_command: Box::new(on_command),
            on_left_click: Box::new(on_left_click),
        }
    }

    /// Selects the initial artwork.
    pub fn with_icon(mut self, icon: TrayIconVariant) -> Self {
        self.icon = icon;
        self
    }
}

/// A live tray icon. Keep it alive for as long as the app runs.
pub struct TrayHandle {
    tray: TrayIcon,
    /// Keeping the items alive keeps their ids stable on backends that own
    /// native handles (muda).
    _items: Vec<MenuItem>,
    _separator: PredefinedMenuItem,
    _quit: MenuItem,
    running: Arc<AtomicBool>,
    menu_thread: Option<JoinHandle<()>>,
    click_thread: Option<JoinHandle<()>>,
}

impl TrayHandle {
    /// Creates the tray and starts dispatching menu/click callbacks.
    pub fn create(options: TrayOptions) -> Result<Self> {
        let icon = decode_icon(options.icon)?;
        let menu = Menu::new();
        let mut items = Vec::with_capacity(6);

        for command in [
            TrayCommand::Open,
            TrayCommand::Settings,
            TrayCommand::Tasks,
            TrayCommand::Notes,
            TrayCommand::Paste,
            TrayCommand::Code,
        ] {
            let item = MenuItem::with_id(command.id(), command.label(), true, None);
            menu.append(&item)
                .map_err(|error| PlatformError::Tray(error.to_string()))?;
            items.push(item);
        }
        let separator = PredefinedMenuItem::separator();
        menu.append(&separator)
            .map_err(|error| PlatformError::Tray(error.to_string()))?;
        let quit = MenuItem::with_id(
            TrayCommand::Quit.id(),
            TrayCommand::Quit.label(),
            true,
            None,
        );
        menu.append(&quit)
            .map_err(|error| PlatformError::Tray(error.to_string()))?;

        let tray = TrayIconBuilder::new()
            .with_tooltip(&options.tooltip)
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_menu_on_right_click(true)
            .build()
            .map_err(|error| PlatformError::Tray(error.to_string()))?;

        let running = Arc::new(AtomicBool::new(true));
        let on_command = Arc::new(options.on_command);
        let on_left_click = Arc::new(options.on_left_click);

        let menu_running = Arc::clone(&running);
        let menu_callback = Arc::clone(&on_command);
        let menu_thread = thread::Builder::new()
            .name("covenant-tray-menu".to_string())
            .spawn(move || {
                while menu_running.load(Ordering::Relaxed) {
                    if let Ok(event) = MenuEvent::receiver().recv_timeout(PUMP_POLL) {
                        let id = event.id().0.clone();
                        if let Some(command) = TrayCommand::from_id(&id) {
                            menu_callback(command);
                        }
                    }
                }
            })
            .map_err(|error| PlatformError::Tray(error.to_string()))?;

        let click_running = Arc::clone(&running);
        let click_callback = Arc::clone(&on_left_click);
        let click_thread = match thread::Builder::new()
            .name("covenant-tray-click".to_string())
            .spawn(move || {
                while click_running.load(Ordering::Relaxed) {
                    if let Ok(TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }) = TrayIconEvent::receiver().recv_timeout(PUMP_POLL)
                    {
                        click_callback();
                    }
                }
            }) {
            Ok(thread) => thread,
            Err(error) => {
                running.store(false, Ordering::Relaxed);
                join_pump(Some(menu_thread));
                return Err(PlatformError::Tray(error.to_string()));
            }
        };

        Ok(Self {
            tray,
            _items: items,
            _separator: separator,
            _quit: quit,
            running,
            menu_thread: Some(menu_thread),
            click_thread: Some(click_thread),
        })
    }

    /// Updates the tooltip; failures are ignored by the caller because not
    /// every Linux status-item host implements tooltips.
    pub fn set_tooltip(&self, tooltip: &str) -> Result<()> {
        self.tray
            .set_tooltip(Some(tooltip))
            .map_err(|error| PlatformError::Tray(error.to_string()))
    }

    /// Replaces the artwork (used when macOS switches menu-bar appearance).
    pub fn set_icon(&self, variant: TrayIconVariant) -> Result<()> {
        let icon = decode_icon(variant)?;
        self.tray
            .set_icon(Some(icon))
            .map_err(|error| PlatformError::Tray(error.to_string()))
    }

    /// Removes the icon and stops the event pumps.
    pub fn shutdown(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        join_pump(self.menu_thread.take());
        join_pump(self.click_thread.take());
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn join_pump(handle: Option<JoinHandle<()>>) {
    let Some(handle) = handle else {
        return;
    };
    if handle.join().is_err() {
        tracing::debug!("tray event pump panicked");
    }
}

/// Decodes an embedded PNG into an RGBA tray icon.
pub fn decode_icon(variant: TrayIconVariant) -> Result<Icon> {
    let image = image::load_from_memory_with_format(variant.png(), image::ImageFormat::Png)
        .map_err(|error| PlatformError::Tray(error.to_string()))?;
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();

    #[cfg(target_os = "macos")]
    let (rgba, width, height) = {
        // Status items do not auto-scale on macOS; 32 px is 16 pt @2x.
        let resized = image::imageops::resize(&rgba, 32, 32, image::imageops::FilterType::Lanczos3);
        (resized, 32, 32)
    };

    Icon::from_rgba(rgba.into_raw(), width, height)
        .map_err(|error| PlatformError::Tray(error.to_string()))
}

/// Creates a tray icon and its menu.
pub fn create_tray(options: TrayOptions) -> Result<TrayHandle> {
    TrayHandle::create(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_has_a_stable_id_and_label() {
        assert_eq!(TrayCommand::ALL.len(), 7);
        for command in TrayCommand::ALL {
            assert_eq!(TrayCommand::from_id(command.id()), Some(command));
            assert!(!command.label().trim().is_empty());
            assert!(!command.id().trim().is_empty());
        }
        assert_eq!(TrayCommand::from_id("bogus"), None);
        assert_eq!(TrayCommand::from_id(""), None);
    }

    #[test]
    fn embedded_icons_decode_to_rgba() {
        for variant in [TrayIconVariant::Light, TrayIconVariant::Dark] {
            let decoded = decode_icon(variant);
            assert!(decoded.is_ok(), "{variant:?} should decode");
            let png = variant.png();
            assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
        }
    }

    #[test]
    fn icon_exports_are_distinct_files() {
        assert_ne!(LIGHT_ICON_PNG, DARK_ICON_PNG);
        assert!(LIGHT_ICON_PNG.len() > 100);
        assert!(DARK_ICON_PNG.len() > 100);
    }
}
