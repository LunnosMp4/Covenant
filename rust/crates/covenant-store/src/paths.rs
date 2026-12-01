//! User-data directory resolution.
//!
//! Electron resolves `app.getPath('userData')` per OS; the port mirrors it
//! exactly so both applications can share one profile:
//!
//! | OS      | Root                                                        |
//! |---------|-------------------------------------------------------------|
//! | Linux   | `$XDG_CONFIG_HOME/Covenant` (or `~/.config/Covenant`)       |
//! | macOS   | `~/Library/Application Support/Covenant`                    |
//! | Windows | `%APPDATA%\Covenant`                                        |
//!
//! `COVENANT_USER_DATA` overrides the root entirely, which is what tests and
//! portable installs use. [`StorePaths`] only describes paths; call
//! [`StorePaths::ensure`] once at startup to create the directory tree.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::StoreError;

/// Folder name under the platform data directory.
pub const APP_DIR_NAME: &str = "Covenant";
/// Environment variable that overrides the whole user-data root.
pub const USER_DATA_ENV: &str = "COVENANT_USER_DATA";

/// Resolved locations of every persisted file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorePaths {
    root: PathBuf,
}

impl StorePaths {
    /// Resolves the root from `COVENANT_USER_DATA`, else the platform data dir.
    pub fn resolve() -> Result<Self, StoreError> {
        let override_root = env::var_os(USER_DATA_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        Self::resolve_with(override_root)
    }

    /// Uses an explicit root (tests, portable mode).
    pub fn from_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Shared implementation; `override_root` mirrors the environment lookup so
    /// it can be tested without mutating the process environment.
    pub(crate) fn resolve_with(override_root: Option<PathBuf>) -> Result<Self, StoreError> {
        if let Some(root) = override_root {
            return Ok(Self::from_root(root));
        }
        // Electron's `userData` is `configDir/<name>` on Linux and
        // `dataDir/<name>` on macOS/Windows.
        #[cfg(target_os = "linux")]
        let base = dirs::config_dir();
        #[cfg(not(target_os = "linux"))]
        let base = dirs::data_dir();
        let base = base.ok_or(StoreError::NoUserDataDir)?;
        Ok(Self::from_root(base.join(APP_DIR_NAME)))
    }

    /// The user-data root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `config.json`.
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.json")
    }

    /// `preprompts.json` (the electron-store document).
    pub fn preprompts_file(&self) -> PathBuf {
        self.root.join("preprompts.json")
    }

    /// `usage-ledger.json`.
    pub fn usage_ledger_file(&self) -> PathBuf {
        self.root.join("usage-ledger.json")
    }

    /// `paste/`.
    pub fn paste_dir(&self) -> PathBuf {
        self.root.join("paste")
    }

    /// `paste/index.json`.
    pub fn paste_index_file(&self) -> PathBuf {
        self.paste_dir().join("index.json")
    }

    /// `paste/blobs/`.
    pub fn paste_blobs_dir(&self) -> PathBuf {
        self.paste_dir().join("blobs")
    }

    /// `paste/items/` (text and HTML payloads that do not fit in the index).
    pub fn paste_items_dir(&self) -> PathBuf {
        self.paste_dir().join("items")
    }

    /// `notes/`.
    pub fn notes_dir(&self) -> PathBuf {
        self.root.join("notes")
    }

    /// `notes/index.json`.
    pub fn notes_index_file(&self) -> PathBuf {
        self.notes_dir().join("index.json")
    }

    /// `code/` (Covenant Code credentials and runtime data).
    pub fn code_dir(&self) -> PathBuf {
        self.root.join("code")
    }

    /// `ai/` (search and OpenCode credentials).
    pub fn ai_dir(&self) -> PathBuf {
        self.root.join("ai")
    }

    /// Creates the root and every directory a store writes into.
    pub fn ensure(&self) -> Result<(), StoreError> {
        for directory in [
            self.root.clone(),
            self.paste_dir(),
            self.paste_blobs_dir(),
            self.paste_items_dir(),
            self.notes_dir(),
            self.code_dir(),
            self.ai_dir(),
        ] {
            fs::create_dir_all(&directory).map_err(|error| StoreError::io(&directory, error))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_stable() {
        let paths = StorePaths::from_root("/tmp/covenant-test-root");
        assert_eq!(paths.root(), PathBuf::from("/tmp/covenant-test-root"));
        assert_eq!(
            paths.config_file(),
            PathBuf::from("/tmp/covenant-test-root/config.json")
        );
        assert_eq!(
            paths.preprompts_file(),
            PathBuf::from("/tmp/covenant-test-root/preprompts.json")
        );
        assert_eq!(
            paths.usage_ledger_file(),
            PathBuf::from("/tmp/covenant-test-root/usage-ledger.json")
        );
        assert_eq!(
            paths.paste_index_file(),
            PathBuf::from("/tmp/covenant-test-root/paste/index.json")
        );
        assert_eq!(
            paths.paste_blobs_dir(),
            PathBuf::from("/tmp/covenant-test-root/paste/blobs")
        );
        assert_eq!(
            paths.notes_index_file(),
            PathBuf::from("/tmp/covenant-test-root/notes/index.json")
        );
        assert_eq!(
            paths.code_dir(),
            PathBuf::from("/tmp/covenant-test-root/code")
        );
        assert_eq!(paths.ai_dir(), PathBuf::from("/tmp/covenant-test-root/ai"));
    }

    #[test]
    fn ensure_creates_the_tree() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = StorePaths::from_root(temp.path().join("nested").join("Covenant"));
        paths.ensure().expect("ensure");
        assert!(paths.root().is_dir());
        assert!(paths.paste_blobs_dir().is_dir());
        assert!(paths.paste_items_dir().is_dir());
        assert!(paths.notes_dir().is_dir());
        assert!(paths.code_dir().is_dir());
        assert!(paths.ai_dir().is_dir());
    }

    #[test]
    fn explicit_override_wins() {
        let paths = StorePaths::resolve_with(Some(PathBuf::from("/tmp/override")))
            .expect("resolve with override");
        assert_eq!(paths.root(), PathBuf::from("/tmp/override"));
    }
}
