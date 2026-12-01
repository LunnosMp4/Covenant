//! `Host`: the dependency bundle injected into `covenant-app`.
//!
//! There are no global singletons: the app constructs one [`NativeHost`], owns
//! it (or wraps it in `Arc<dyn Host>`) and passes it down. UI code depends on
//! the trait so tests can substitute a fake clock, fake clipboard and fake PTY.
//!
//! Long-running work exposed by the trait is always delegated:
//! `watch_clipboard`, `spawn_pty` and `refresh_apps` return handles or take a
//! callback, and the trait's synchronous methods only touch the in-memory cache
//! (`installed_apps`) or small files. `fonts()` lazily enumerates the platform
//! font database; callers that need a cold start should call
//! [`FontCatalog::spawn_scan`] during startup instead.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use covenant_core::launcher::InstalledApp;
use covenant_core::secrets::SecretStore as CoreSecretStore;
use covenant_core::settings::ShortcutConfig;
use covenant_store::secrets::SecretStore as StoreSecretStore;
use parking_lot::RwLock;

use crate::apps::{self, AppCatalog, AppScanOptions, APPS_CACHE_FILE};
use crate::clipboard::{self, ClipboardWatcher, ClipboardWatcherConfig, RawClipboardSnapshot};
use crate::fonts::FontCatalog;
use crate::hotkeys::{HotkeyManager, ShortcutAction};
use crate::notify::NotificationAction;
use crate::pty::{PtyOptions, PtySession};
use crate::secrets::{self, KeyringSecretStore};
use crate::tray::{TrayHandle, TrayOptions};
use crate::{PlatformError, Result};

/// Callback for a captured clipboard snapshot (runs on the watcher thread).
pub type ClipboardCaptureCallback = Box<dyn Fn(RawClipboardSnapshot) + Send + 'static>;
/// Callback for raw PTY output (runs on the reader thread).
pub type PtyOutputCallback = Box<dyn Fn(Vec<u8>) + Send + 'static>;
/// Callback for a PTY exit code (runs on the exit thread).
pub type PtyExitCallback = Box<dyn Fn(i32) + Send + 'static>;
/// Callback invoked after a background app scan.
pub type AppsRefreshedCallback = Box<dyn FnOnce(Vec<InstalledApp>) + Send + 'static>;
/// Callback invoked when a global shortcut fires.
pub type ShortcutCallback = Box<dyn Fn(ShortcutAction) + Send + Sync + 'static>;
/// Callback invoked after a font enumeration completes.
pub type FontCatalogCallback = Box<dyn FnOnce(FontCatalog) + Send + 'static>;

/// Locations the platform layer owns under one user-data root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPaths {
    root: PathBuf,
}

impl HostPaths {
    /// Uses `root` as `<userData>`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The user-data root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `<userData>/apps-cache.json`.
    pub fn apps_cache_file(&self) -> PathBuf {
        self.root.join(APPS_CACHE_FILE)
    }

    /// `<userData>/terminal-fonts.json` (Electron-compatible cache name).
    pub fn terminal_fonts_file(&self) -> PathBuf {
        self.root.join("terminal-fonts.json")
    }

    /// `<userData>/logs/`.
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Creates the root directory tree (idempotent).
    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(&self.root)
            .map_err(|error| PlatformError::io(self.root.clone(), error))
    }
}

/// Every OS service the app needs, behind one object-safe trait.
pub trait Host: Send + Sync {
    /// Unix epoch milliseconds.
    fn now_ms(&self) -> i64;

    /// User-data paths owned by the platform layer.
    fn paths(&self) -> &HostPaths;

    /// Raw `name`/`value` secrets (store layer).
    fn secret_store(&self) -> &dyn StoreSecretStore;

    /// Typed credential contract used by `save_go_api_key`/`save_search_secret`.
    fn credential_store(&self) -> &dyn CoreSecretStore;

    /// Reads the clipboard once on the calling thread (short OS call).
    fn clipboard_snapshot(&self) -> Result<RawClipboardSnapshot>;

    /// Starts the background clipboard watcher.
    fn watch_clipboard(
        &self,
        config: ClipboardWatcherConfig,
        on_capture: ClipboardCaptureCallback,
    ) -> Result<ClipboardWatcher>;

    /// Shows a native notification; `false` when unsupported.
    fn notify(&self, title: &str, body: &str, actions: &[NotificationAction]) -> bool;

    /// Launches an installed app or opens a document.
    fn launch_app(&self, path: &str, args: &[String]) -> Result<()>;

    /// App list from memory/disk cache; never scans synchronously.
    fn installed_apps(&self) -> Vec<InstalledApp>;

    /// Rescans apps on a worker thread; `on_done` runs on that thread.
    fn refresh_apps(&self, include_system_apps: bool, on_done: AppsRefreshedCallback);

    /// Latest font catalog, or `None` until [`Host::scan_fonts`] finishes.
    ///
    /// This never touches the platform font database: enumeration can take
    /// seconds, so the app calls [`Host::scan_fonts`] at startup and renders
    /// its generic fallback until the callback fires.
    fn fonts(&self) -> Option<FontCatalog>;

    /// Enumerates installed fonts on a worker thread.
    fn scan_fonts(&self, on_done: FontCatalogCallback) -> Result<()>;

    /// Spawns a PTY shell with its own reader/exit threads.
    fn spawn_pty(
        &self,
        options: PtyOptions,
        on_output: PtyOutputCallback,
        on_exit: PtyExitCallback,
    ) -> Result<PtySession>;

    /// Creates the global-shortcut manager and registers `config`.
    fn create_hotkeys(
        &self,
        config: &ShortcutConfig,
        on_action: ShortcutCallback,
    ) -> Result<HotkeyManager>;

    /// Creates the tray icon (call on the UI thread).
    fn create_tray(&self, options: TrayOptions) -> Result<TrayHandle>;
}

/// Production [`Host`] implementation.
pub struct NativeHost {
    paths: HostPaths,
    secrets: KeyringSecretStore,
    apps: AppCatalog,
    fonts: Arc<RwLock<Option<FontCatalog>>>,
}

impl NativeHost {
    /// Builds the native host for `root` (`<userData>`).
    ///
    /// Performs no I/O: the app catalog cache is read on first use, fonts are
    /// only enumerated through [`Host::scan_fonts`], and the keychain is only
    /// touched when a secret is read or written.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let paths = HostPaths::new(root);
        let secrets = secrets::default_secret_store(paths.root().to_path_buf());
        let apps = AppCatalog::new(paths.apps_cache_file());
        Self {
            paths,
            secrets,
            apps,
            fonts: Arc::new(RwLock::new(None)),
        }
    }

    /// Builds a host with an explicit secret store (tests, keychain-less mode).
    pub fn with_secret_store(root: impl Into<PathBuf>, secrets: KeyringSecretStore) -> Self {
        let paths = HostPaths::new(root);
        let apps = AppCatalog::new(paths.apps_cache_file());
        Self {
            paths,
            secrets,
            apps,
            fonts: Arc::new(RwLock::new(None)),
        }
    }

    /// Access to the catalog for callers that need scan options (system apps).
    pub fn app_catalog(&self) -> &AppCatalog {
        &self.apps
    }
}

impl Host for NativeHost {
    fn now_ms(&self) -> i64 {
        covenant_store::now_ms()
    }

    fn paths(&self) -> &HostPaths {
        &self.paths
    }

    fn secret_store(&self) -> &dyn StoreSecretStore {
        &self.secrets
    }

    fn credential_store(&self) -> &dyn CoreSecretStore {
        &self.secrets
    }

    fn clipboard_snapshot(&self) -> Result<RawClipboardSnapshot> {
        clipboard::capture_clipboard()
    }

    fn watch_clipboard(
        &self,
        config: ClipboardWatcherConfig,
        on_capture: ClipboardCaptureCallback,
    ) -> Result<ClipboardWatcher> {
        ClipboardWatcher::start(config, on_capture)
    }

    fn notify(&self, title: &str, body: &str, actions: &[NotificationAction]) -> bool {
        crate::notify::notify(title, body, actions)
    }

    fn launch_app(&self, path: &str, args: &[String]) -> Result<()> {
        apps::launch_app(path, args)
    }

    fn installed_apps(&self) -> Vec<InstalledApp> {
        self.apps.load()
    }

    fn refresh_apps(&self, include_system_apps: bool, on_done: AppsRefreshedCallback) {
        let options = AppScanOptions {
            include_system_apps,
            ..AppScanOptions::default()
        };
        self.apps.refresh_in_background(options, on_done);
    }

    fn fonts(&self) -> Option<FontCatalog> {
        self.fonts.read().clone()
    }

    fn scan_fonts(&self, on_done: FontCatalogCallback) -> Result<()> {
        let fonts = Arc::clone(&self.fonts);
        thread::Builder::new()
            .name("covenant-font-scan".to_string())
            .spawn(move || {
                let catalog = FontCatalog::load_system();
                *fonts.write() = Some(catalog.clone());
                on_done(catalog);
            })
            .map_err(|error| PlatformError::Internal(error.to_string()))?;
        Ok(())
    }

    fn spawn_pty(
        &self,
        options: PtyOptions,
        on_output: PtyOutputCallback,
        on_exit: PtyExitCallback,
    ) -> Result<PtySession> {
        PtySession::spawn(options, on_output, on_exit)
    }

    fn create_hotkeys(
        &self,
        config: &ShortcutConfig,
        on_action: ShortcutCallback,
    ) -> Result<HotkeyManager> {
        HotkeyManager::new(config, on_action)
    }

    fn create_tray(&self, options: TrayOptions) -> Result<TrayHandle> {
        TrayHandle::create(options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_store::secrets::FileSecretStore;
    use tempfile::TempDir;

    fn file_only_host(temp: &TempDir) -> NativeHost {
        let fallback = FileSecretStore::from_files(
            temp.path().join("secrets.enc"),
            temp.path().join("secrets.key"),
        );
        NativeHost::with_secret_store(
            temp.path().join("user-data"),
            KeyringSecretStore::file_only("CovenantTests", fallback),
        )
    }

    #[test]
    fn paths_resolve_under_the_root() {
        let paths = HostPaths::new("/tmp/covenant");
        assert_eq!(paths.root(), Path::new("/tmp/covenant"));
        assert_eq!(
            paths.apps_cache_file(),
            Path::new("/tmp/covenant/apps-cache.json")
        );
        assert_eq!(
            paths.terminal_fonts_file(),
            Path::new("/tmp/covenant/terminal-fonts.json")
        );
        assert_eq!(paths.logs_dir(), Path::new("/tmp/covenant/logs"));
    }

    #[test]
    fn native_host_is_object_safe_and_uses_injected_secrets() {
        let Some(temp) = tempfile::tempdir().ok() else {
            return;
        };
        let host: Box<dyn Host> = Box::new(file_only_host(&temp));
        assert!(host.now_ms() > 0);
        assert!(host.installed_apps().is_empty());
        assert!(host.fonts().is_none());
        assert!(host.secret_store().set("opencode", "key").is_ok());
        assert_eq!(
            host.secret_store().get("opencode").unwrap_or(None),
            Some("key".to_string())
        );
        assert!(host.credential_store().is_available());
        assert!(!host.notify("", "body", &[]));
        assert!(host.paths().ensure().is_ok());
    }

    #[test]
    fn invalid_app_launch_is_reported() {
        let Some(temp) = tempfile::tempdir().ok() else {
            return;
        };
        let host = file_only_host(&temp);
        assert!(host.launch_app("", &[]).is_err());
    }
}
