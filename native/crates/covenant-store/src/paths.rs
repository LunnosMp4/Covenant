//! Resolution of the Electron `userData` directory layout.
//!
//! Electron stores everything under `app.getPath('userData')`:
//!
//! | OS | Default root |
//! |---|---|
//! | Windows | `%APPDATA%\Covenant` |
//! | macOS | `~/Library/Application Support/Covenant` |
//! | Linux | `$XDG_CONFIG_HOME/Covenant` (or `~/.config/Covenant`) |
//!
//! Note the Linux exception: Electron's `userData` follows
//! `XDG_CONFIG_HOME`, not `XDG_DATA_HOME`, so [`dirs::config_dir`] is used
//! there and [`dirs::data_dir`] everywhere else. The root is injectable
//! ([`DataPaths::new`]) so tests never touch the real profile.

use std::path::{Path, PathBuf};

use crate::json::{ensure_dir, StoreError};

/// Folder name used by the app on every platform.
pub const APP_FOLDER: &str = "Covenant";
/// File name of the Electron `electron-store` document (`preprompts` store).
pub const APP_STORE_FILE: &str = "store.json";
/// Legacy/Electron name of the same store (`preprompts.json`).
pub const LEGACY_APP_STORE_FILE: &str = "preprompts.json";
/// Note metadata index file.
pub const NOTES_INDEX_FILE: &str = "notes-index.json";
/// Local AI usage ledger file.
pub const USAGE_FILE: &str = "ai-usage.json";
/// Terminal font cache file.
pub const TERMINAL_FONTS_FILE: &str = "terminal-fonts.json";
/// Log file inside [`DataPaths::logs_dir`].
pub const LOG_FILE: &str = "main.log";
/// Meeting audio segment extension.
pub const MEETING_SEGMENT_EXTENSION: &str = "webm";

/// Resolves the Electron userData tree, with an overridable root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataPaths {
    root: PathBuf,
}

impl Default for DataPaths {
    fn default() -> Self {
        Self::new(default_root())
    }
}

impl DataPaths {
    /// Uses `root` as the userData directory.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root of the data directory (the Electron `userData` folder).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Joins a path relative to the data root.
    pub fn join(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.root.join(relative)
    }

    /// `config.json` — normalized [`covenant_core::AppConfig`].
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.json")
    }

    /// App domain store (`store.json`, the port of the Electron `preprompts`
    /// `electron-store`).
    pub fn app_store_file(&self) -> PathBuf {
        self.root.join(APP_STORE_FILE)
    }

    /// Electron-era store file (`preprompts.json`), used for one-shot imports.
    pub fn legacy_app_store_file(&self) -> PathBuf {
        self.root.join(LEGACY_APP_STORE_FILE)
    }

    /// `notes-index.json` — lightweight metadata for every note.
    pub fn notes_index_file(&self) -> PathBuf {
        self.root.join(NOTES_INDEX_FILE)
    }

    /// `ai-usage.json` — append-only local usage ledger.
    pub fn usage_file(&self) -> PathBuf {
        self.root.join(USAGE_FILE)
    }

    /// `terminal-fonts.json` — cached terminal font list.
    pub fn terminal_fonts_file(&self) -> PathBuf {
        self.root.join(TERMINAL_FONTS_FILE)
    }

    /// Directory for standalone conversation documents.
    pub fn conversations_dir(&self) -> PathBuf {
        self.root.join("conversations")
    }

    /// One conversation document (`conversations/<id>.json`).
    pub fn conversation_file(&self, id: &str) -> PathBuf {
        self.conversations_dir().join(format!("{id}.json"))
    }

    /// `notes/` — one folder per note.
    pub fn notes_dir(&self) -> PathBuf {
        self.root.join("notes")
    }

    /// `notes/<id>/`.
    pub fn note_dir(&self, id: &str) -> PathBuf {
        self.notes_dir().join(id)
    }

    /// `notes/<id>/note.json` — compact note document (Electron compatible).
    pub fn note_file(&self, id: &str) -> PathBuf {
        self.note_dir(id).join("note.json")
    }

    /// `notes/<id>/content.md` — plain Markdown mirror of the note body.
    pub fn note_content_file(&self, id: &str) -> PathBuf {
        self.note_dir(id).join("content.md")
    }

    /// `notes/<id>/audio/`.
    pub fn note_audio_dir(&self, id: &str) -> PathBuf {
        self.note_dir(id).join("audio")
    }

    /// `notes/<id>/audio/segment-0000.webm`.
    pub fn note_segment_file(&self, id: &str, index: u32) -> PathBuf {
        self.note_audio_dir(id)
            .join(format!("segment-{index:04}.{MEETING_SEGMENT_EXTENSION}"))
    }

    /// `paste/`.
    pub fn paste_dir(&self) -> PathBuf {
        self.root.join("paste")
    }

    /// `paste/index.json`.
    pub fn paste_index_file(&self) -> PathBuf {
        self.paste_dir().join("index.json")
    }

    /// `paste/items/` — full text/html payloads.
    pub fn paste_items_dir(&self) -> PathBuf {
        self.paste_dir().join("items")
    }

    /// `paste/blobs/` — image bytes and thumbnails.
    pub fn paste_blobs_dir(&self) -> PathBuf {
        self.paste_dir().join("blobs")
    }

    /// `paste/items/<file_name>`.
    pub fn paste_item_file(&self, file_name: &str) -> PathBuf {
        self.paste_items_dir().join(file_name)
    }

    /// `paste/blobs/<file_name>`.
    pub fn paste_blob_file(&self, file_name: &str) -> PathBuf {
        self.paste_blobs_dir().join(file_name)
    }

    /// `code/` — Covenant Code secrets and runtime data.
    pub fn code_dir(&self) -> PathBuf {
        self.root.join("code")
    }

    /// `code/auth.enc` — encrypted OpenCode API key.
    pub fn code_auth_file(&self) -> PathBuf {
        self.code_dir().join("auth.enc")
    }

    /// `code/ssh.enc` — encrypted SSH credential map.
    pub fn code_ssh_file(&self) -> PathBuf {
        self.code_dir().join("ssh.enc")
    }

    /// `code/opencode/` — managed OpenCode runtime root.
    pub fn code_opencode_dir(&self) -> PathBuf {
        self.code_dir().join("opencode")
    }

    /// `code/opencode/config/opencode/`.
    pub fn code_opencode_config_dir(&self) -> PathBuf {
        self.code_opencode_dir().join("config").join("opencode")
    }

    /// `code/opencode/config/opencode/opencode.json`.
    pub fn code_opencode_config_file(&self) -> PathBuf {
        self.code_opencode_config_dir().join("opencode.json")
    }

    /// `code/remote-bin/` — downloaded remote OpenCode binaries.
    pub fn code_remote_bin_dir(&self) -> PathBuf {
        self.code_dir().join("remote-bin")
    }

    /// `ai/` — encrypted search-provider secrets.
    pub fn ai_dir(&self) -> PathBuf {
        self.root.join("ai")
    }

    /// `ai/search-<provider>.enc`.
    ///
    /// Unknown characters are replaced so the provider name can never escape
    /// the `ai/` directory.
    pub fn ai_search_secret_file(&self, provider: &str) -> PathBuf {
        let safe: String = provider
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                    character
                } else {
                    '_'
                }
            })
            .collect();
        let safe = if safe.is_empty() {
            "unknown".to_string()
        } else {
            safe
        };
        self.ai_dir().join(format!("search-{safe}.enc"))
    }

    /// `logs/`.
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// `logs/main.log` — electron-log equivalent.
    pub fn log_file(&self) -> PathBuf {
        self.logs_dir().join(LOG_FILE)
    }

    /// Creates the directories the app expects to exist at startup.
    pub fn ensure(&self) -> Result<(), StoreError> {
        for directory in [
            self.root.clone(),
            self.notes_dir(),
            self.paste_items_dir(),
            self.paste_blobs_dir(),
            self.code_dir(),
            self.code_opencode_config_dir(),
            self.code_remote_bin_dir(),
            self.ai_dir(),
            self.logs_dir(),
            self.conversations_dir(),
        ] {
            ensure_dir(&directory)?;
        }
        Ok(())
    }
}

/// Default userData root for the current platform.
///
/// Falls back to a relative `Covenant` folder only when the OS configuration
/// directory cannot be determined (never panics).
pub fn default_root() -> PathBuf {
    match platform_base_dir() {
        Some(directory) => directory.join(APP_FOLDER),
        None => PathBuf::from(APP_FOLDER),
    }
}

#[cfg(target_os = "linux")]
fn platform_base_dir() -> Option<PathBuf> {
    // Electron's userData uses XDG_CONFIG_HOME on Linux.
    dirs::config_dir()
}

#[cfg(not(target_os = "linux"))]
fn platform_base_dir() -> Option<PathBuf> {
    dirs::data_dir()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn layout_matches_the_electron_tree() {
        let paths = DataPaths::new("/tmp/covenant-user");
        assert_eq!(
            paths.config_file(),
            Path::new("/tmp/covenant-user/config.json")
        );
        assert_eq!(
            paths.app_store_file(),
            Path::new("/tmp/covenant-user/store.json")
        );
        assert_eq!(
            paths.legacy_app_store_file(),
            Path::new("/tmp/covenant-user/preprompts.json")
        );
        assert_eq!(
            paths.notes_index_file(),
            Path::new("/tmp/covenant-user/notes-index.json")
        );
        assert_eq!(
            paths.usage_file(),
            Path::new("/tmp/covenant-user/ai-usage.json")
        );
        assert_eq!(
            paths.note_file("abc"),
            Path::new("/tmp/covenant-user/notes/abc/note.json")
        );
        assert_eq!(
            paths.note_content_file("abc"),
            Path::new("/tmp/covenant-user/notes/abc/content.md")
        );
        assert_eq!(
            paths.note_segment_file("abc", 7),
            Path::new("/tmp/covenant-user/notes/abc/audio/segment-0007.webm")
        );
        assert_eq!(
            paths.paste_index_file(),
            Path::new("/tmp/covenant-user/paste/index.json")
        );
        assert_eq!(
            paths.paste_blob_file("x.png"),
            Path::new("/tmp/covenant-user/paste/blobs/x.png")
        );
        assert_eq!(
            paths.code_opencode_config_file(),
            Path::new("/tmp/covenant-user/code/opencode/config/opencode/opencode.json")
        );
        assert_eq!(
            paths.ai_search_secret_file("searxng"),
            Path::new("/tmp/covenant-user/ai/search-searxng.enc")
        );
        assert_eq!(
            paths.log_file(),
            Path::new("/tmp/covenant-user/logs/main.log")
        );
    }

    #[test]
    fn ensure_creates_every_base_directory() {
        let dir = TempDir::new().expect("temp dir");
        let paths = DataPaths::new(dir.path().join("Covenant"));
        paths.ensure().expect("ensure");
        for directory in [
            paths.notes_dir(),
            paths.paste_items_dir(),
            paths.paste_blobs_dir(),
            paths.code_opencode_config_dir(),
            paths.code_remote_bin_dir(),
            paths.ai_dir(),
            paths.logs_dir(),
            paths.conversations_dir(),
        ] {
            assert!(directory.is_dir(), "missing {}", directory.display());
        }
    }

    #[test]
    fn search_secret_names_cannot_escape_the_ai_directory() {
        let paths = DataPaths::new("/tmp/covenant-user");
        let file = paths.ai_search_secret_file("../../etc/passwd");
        let ai_dir = paths.ai_dir();
        assert_eq!(file.parent(), Some(ai_dir.as_path()));
        assert!(!file.to_string_lossy().contains(".."));
    }

    #[test]
    fn default_root_ends_with_the_app_folder() {
        assert_eq!(
            default_root().file_name(),
            Some(std::ffi::OsStr::new(APP_FOLDER))
        );
    }
}
