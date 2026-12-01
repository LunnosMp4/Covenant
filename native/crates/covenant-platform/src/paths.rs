//! Electron-compatible filesystem paths and custom-protocol URL mapping.
//!
//! The Electron app stores everything under `app.getPath('userData')`
//! (`docs/rust-port/01-main-ipc-audit.md` §4). This module reproduces those
//! roots without Electron:
//!
//! | OS | userData |
//! |---|---|
//! | Windows | `%APPDATA%\Covenant` |
//! | macOS | `~/Library/Application Support/Covenant` |
//! | Linux | `$XDG_CONFIG_HOME/Covenant` (or `~/.config/Covenant`) |
//!
//! Cache and log roots follow the platform conventions documented on
//! [`PlatformPaths::default`]. The two custom schemes are parsed here too:
//!
//! * `covenant-note://audio/<noteId>/segment-0000.webm`
//! * `covenant-paste://thumb/<id>` or `covenant-paste://full/<id>`
//!
//! Both parsers reject path traversal and malformed ids before any filesystem
//! access, matching the Electron handlers.

use std::path::{Path, PathBuf};

use url::Url;

use covenant_core::notes::is_valid_note_id;

/// Folder name used by the app on every platform.
pub const APP_FOLDER: &str = "Covenant";
/// Note audio URL scheme.
pub const NOTE_PROTOCOL: &str = "covenant-note";
/// Clipboard image URL scheme.
pub const PASTE_PROTOCOL: &str = "covenant-paste";
/// Audio MIME type served by the note protocol.
pub const NOTE_AUDIO_CONTENT_TYPE: &str = "audio/webm";
/// Maximum number of digits in an audio segment index.
pub const MAX_SEGMENT_DIGITS: usize = 6;

/// Why a protocol URL or a derived path is invalid.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("unexpected protocol scheme")]
    WrongScheme,
    #[error("unexpected protocol host")]
    WrongHost,
    #[error("the protocol path is malformed")]
    InvalidPath,
    #[error("the note id is invalid")]
    InvalidNoteId,
    #[error("the audio file name is invalid")]
    InvalidFileName,
    #[error("the clipboard item id is invalid")]
    InvalidPasteId,
    #[error("the protocol component has invalid percent encoding")]
    InvalidEncoding,
    #[error("the file name is unsafe")]
    UnsafeName,
}

fn percent_decode(raw: &str) -> Result<String, PathError> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(PathError::InvalidEncoding);
            }
            let high = (bytes[index + 1] as char)
                .to_digit(16)
                .ok_or(PathError::InvalidEncoding)?;
            let low = (bytes[index + 2] as char)
                .to_digit(16)
                .ok_or(PathError::InvalidEncoding)?;
            decoded.push((high * 16 + low) as u8);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| PathError::InvalidEncoding)
}

fn safe_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
}

/// `segment-\d{1,6}\.webm`, the only file the note protocol serves.
pub fn is_valid_audio_file_name(file_name: &str) -> bool {
    let Some(rest) = file_name.strip_prefix("segment-") else {
        return false;
    };
    let Some(digits) = rest.strip_suffix(".webm") else {
        return false;
    };
    (1..=MAX_SEGMENT_DIGITS).contains(&digits.len())
        && digits.chars().all(|character| character.is_ascii_digit())
}

/// Parsed `covenant-note://audio/<noteId>/<file>` target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteProtocolTarget {
    pub note_id: String,
    pub file_name: String,
}

/// Parses and validates a note-audio URL.
pub fn parse_note_protocol_url(raw: &str) -> Result<NoteProtocolTarget, PathError> {
    let url = Url::parse(raw).map_err(|_| PathError::InvalidPath)?;
    if url.scheme() != NOTE_PROTOCOL {
        return Err(PathError::WrongScheme);
    }
    if url.host_str() != Some("audio") {
        return Err(PathError::WrongHost);
    }
    let path = url.path().trim_start_matches('/');
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() != 2 || parts.iter().any(|part| part.is_empty()) {
        return Err(PathError::InvalidPath);
    }
    let note_id = percent_decode(parts[0])?;
    let file_name = percent_decode(parts[1])?;
    if !is_valid_note_id(&note_id) {
        return Err(PathError::InvalidNoteId);
    }
    if !is_valid_audio_file_name(&file_name) {
        return Err(PathError::InvalidFileName);
    }
    Ok(NoteProtocolTarget {
        note_id,
        file_name,
    })
}

/// Builds the canonical note-audio URL.
pub fn note_audio_url(note_id: &str, file_name: &str) -> Result<String, PathError> {
    if !is_valid_note_id(note_id) {
        return Err(PathError::InvalidNoteId);
    }
    if !is_valid_audio_file_name(file_name) {
        return Err(PathError::InvalidFileName);
    }
    Ok(format!("{NOTE_PROTOCOL}://audio/{note_id}/{file_name}"))
}

/// Clipboard image flavour selected by the protocol host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteImageKind {
    Thumbnail,
    Full,
}

impl PasteImageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PasteImageKind::Thumbnail => "thumb",
            PasteImageKind::Full => "full",
        }
    }
}

/// Parsed `covenant-paste://thumb|full/<id>` target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteProtocolTarget {
    pub kind: PasteImageKind,
    pub id: String,
}

/// Parses a clipboard-image URL. Like Electron, any host other than `thumb`
/// means "full image".
pub fn parse_paste_protocol_url(raw: &str) -> Result<PasteProtocolTarget, PathError> {
    let url = Url::parse(raw).map_err(|_| PathError::InvalidPath)?;
    if url.scheme() != PASTE_PROTOCOL {
        return Err(PathError::WrongScheme);
    }
    let kind = if url.host_str() == Some("thumb") {
        PasteImageKind::Thumbnail
    } else {
        PasteImageKind::Full
    };
    let path = url.path().trim_start_matches('/');
    if path.is_empty() || path.contains('/') {
        return Err(PathError::InvalidPath);
    }
    let id = percent_decode(path)?;
    if !safe_component(&id) || id.contains("..") {
        return Err(PathError::InvalidPasteId);
    }
    Ok(PasteProtocolTarget { kind, id })
}

/// Builds the canonical clipboard-image URL.
pub fn paste_image_url(kind: PasteImageKind, id: &str) -> Result<String, PathError> {
    if !safe_component(id) || id.contains("..") {
        return Err(PathError::InvalidPasteId);
    }
    Ok(format!("{PASTE_PROTOCOL}://{}/{id}", kind.as_str()))
}

/// File name used for a clipboard image (`<id>.thumb.png` or `<id>.png`).
pub fn paste_image_file_name(kind: PasteImageKind, id: &str) -> Result<String, PathError> {
    if !safe_component(id) || id.contains("..") {
        return Err(PathError::InvalidPasteId);
    }
    Ok(match kind {
        PasteImageKind::Thumbnail => format!("{id}.thumb.png"),
        PasteImageKind::Full => format!("{id}.png"),
    })
}

/// Possible full-image extensions, in lookup order.
pub fn paste_full_image_candidates(id: &str) -> Result<Vec<String>, PathError> {
    if !safe_component(id) || id.contains("..") {
        return Err(PathError::InvalidPasteId);
    }
    Ok(["png", "jpg", "jpeg", "bmp", "gif", "webp"]
        .iter()
        .map(|extension| format!("{id}.{extension}"))
        .collect())
}

/// Resolved userData/cache/log roots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformPaths {
    user_data: PathBuf,
    cache: PathBuf,
    logs: PathBuf,
}

impl PlatformPaths {
    /// Explicit roots, used by tests and by an app that knows its directories.
    pub fn new(
        user_data: impl Into<PathBuf>,
        cache: impl Into<PathBuf>,
        logs: impl Into<PathBuf>,
    ) -> Self {
        Self {
            user_data: user_data.into(),
            cache: cache.into(),
            logs: logs.into(),
        }
    }

    /// Derives cache/log roots below an injected userData root.
    pub fn from_user_data(user_data: impl Into<PathBuf>) -> Self {
        let root: PathBuf = user_data.into();
        let cache = root.join("cache");
        let logs = root.join("logs");
        Self {
            user_data: root,
            cache,
            logs,
        }
    }

    /// Platform defaults (Electron `userData`, `cache`, `logs`).
    ///
    /// * Windows: `%APPDATA%\Covenant`, `%LOCALAPPDATA%\Covenant\cache`,
    ///   `userData\logs`.
    /// * macOS: `~/Library/Application Support/Covenant`,
    ///   `~/Library/Caches/Covenant`, `~/Library/Logs/Covenant`.
    /// * Linux: `$XDG_CONFIG_HOME/Covenant`, `$XDG_CACHE_HOME/Covenant`,
    ///   `userData/logs`.
    ///
    /// On any platform where a root cannot be resolved the corresponding path
    /// falls back below `userData`; the function never panics.
    pub fn default() -> Self {
        let user_data = default_user_data();
        let cache = default_cache(&user_data);
        let logs = default_logs(&user_data);
        Self {
            user_data,
            cache,
            logs,
        }
    }

    pub fn user_data(&self) -> &Path {
        &self.user_data
    }

    pub fn cache(&self) -> &Path {
        &self.cache
    }

    pub fn logs(&self) -> &Path {
        &self.logs
    }

    /// `config.json`.
    pub fn config_file(&self) -> PathBuf {
        self.user_data.join("config.json")
    }

    /// `logs/main.log`.
    pub fn log_file(&self) -> PathBuf {
        self.logs.join("main.log")
    }

    /// `secrets/` — generic AES-GCM store.
    pub fn secrets_dir(&self) -> PathBuf {
        self.user_data.join("secrets")
    }

    /// `secrets/master.key` — raw 32-byte AES-256 key.
    pub fn secret_key_file(&self) -> PathBuf {
        self.secrets_dir().join("master.key")
    }

    /// `secrets/<name>.enc`.
    pub fn secret_file(&self, name: &str) -> Result<PathBuf, PathError> {
        if !safe_component(name) || name.contains("..") {
            return Err(PathError::UnsafeName);
        }
        Ok(self.secrets_dir().join(format!("{name}.enc")))
    }

    /// `code/auth.enc` — OpenCode API key (Electron-compatible).
    pub fn code_auth_file(&self) -> PathBuf {
        self.user_data.join("code").join("auth.enc")
    }

    /// `ai/`.
    pub fn ai_dir(&self) -> PathBuf {
        self.user_data.join("ai")
    }

    /// `notes/`.
    pub fn notes_dir(&self) -> PathBuf {
        self.user_data.join("notes")
    }

    /// `notes/<id>/audio/`.
    pub fn note_audio_dir(&self, note_id: &str) -> Result<PathBuf, PathError> {
        if !is_valid_note_id(note_id) {
            return Err(PathError::InvalidNoteId);
        }
        Ok(self.notes_dir().join(note_id).join("audio"))
    }

    /// `notes/<id>/audio/<file>` for a validated target.
    pub fn note_audio_file(&self, target: &NoteProtocolTarget) -> Result<PathBuf, PathError> {
        let directory = self.note_audio_dir(&target.note_id)?;
        if !is_valid_audio_file_name(&target.file_name) {
            return Err(PathError::InvalidFileName);
        }
        Ok(directory.join(&target.file_name))
    }

    /// `paste/blobs/`.
    pub fn paste_blobs_dir(&self) -> PathBuf {
        self.user_data.join("paste").join("blobs")
    }

    /// `paste/blobs/<file>` for a validated clipboard id.
    pub fn paste_image_file(
        &self,
        kind: PasteImageKind,
        id: &str,
    ) -> Result<PathBuf, PathError> {
        Ok(self.paste_blobs_dir().join(paste_image_file_name(kind, id)?))
    }
}

fn default_user_data() -> PathBuf {
    #[cfg(target_os = "linux")]
    let base = dirs::config_dir();
    #[cfg(not(target_os = "linux"))]
    let base = dirs::data_dir();

    base.map(|directory| directory.join(APP_FOLDER))
        .unwrap_or_else(|| PathBuf::from(APP_FOLDER))
}

fn default_cache(user_data: &Path) -> PathBuf {
    dirs::cache_dir()
        .map(|directory| directory.join(APP_FOLDER))
        .unwrap_or_else(|| user_data.join("cache"))
}

fn default_logs(user_data: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = dirs::home_dir() {
            return home.join("Library").join("Logs").join(APP_FOLDER);
        }
    }
    let _ = user_data;
    user_data.join("logs")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_roots_end_with_the_app_folder() {
        let paths = PlatformPaths::default();
        assert_eq!(paths.user_data().file_name(), Some(APP_FOLDER.as_ref()));
        assert!(paths.config_file().ends_with("config.json"));
        assert!(paths.log_file().ends_with("main.log"));
        assert!(paths.cache().ends_with(APP_FOLDER) || paths.cache().ends_with("cache"));
    }

    #[test]
    fn injected_user_data_derives_cache_and_logs() {
        let paths = PlatformPaths::from_user_data("/tmp/covenant-user");
        assert_eq!(paths.cache(), Path::new("/tmp/covenant-user/cache"));
        assert_eq!(paths.logs(), Path::new("/tmp/covenant-user/logs"));
        assert_eq!(
            paths.config_file(),
            Path::new("/tmp/covenant-user/config.json")
        );
        assert_eq!(
            paths.log_file(),
            Path::new("/tmp/covenant-user/logs/main.log")
        );
        assert_eq!(
            paths.secret_key_file(),
            Path::new("/tmp/covenant-user/secrets/master.key")
        );
        assert_eq!(
            paths.code_auth_file(),
            Path::new("/tmp/covenant-user/code/auth.enc")
        );
        assert_eq!(
            paths.paste_blobs_dir(),
            Path::new("/tmp/covenant-user/paste/blobs")
        );
    }

    #[test]
    fn secret_file_names_cannot_escape_the_store() {
        let paths = PlatformPaths::from_user_data("/tmp/covenant-user");
        assert_eq!(
            paths.secret_file("opencode"),
            Ok(Path::new("/tmp/covenant-user/secrets/opencode.enc").to_path_buf())
        );
        assert_eq!(paths.secret_file("../auth"), Err(PathError::UnsafeName));
        assert_eq!(paths.secret_file("a/b"), Err(PathError::UnsafeName));
        assert_eq!(paths.secret_file(""), Err(PathError::UnsafeName));
    }

    #[test]
    fn note_protocol_parses_and_validates_every_component() {
        let target =
            parse_note_protocol_url("covenant-note://audio/note-123/segment-0007.webm")
                .expect("target");
        assert_eq!(target.note_id, "note-123");
        assert_eq!(target.file_name, "segment-0007.webm");
        assert_eq!(
            note_audio_url(&target.note_id, &target.file_name),
            Ok("covenant-note://audio/note-123/segment-0007.webm".to_string())
        );
    }

    #[test]
    fn note_protocol_rejects_bad_hosts_ids_and_files() {
        assert_eq!(
            parse_note_protocol_url("covenant-paste://audio/a/segment-1.webm"),
            Err(PathError::WrongScheme)
        );
        assert_eq!(
            parse_note_protocol_url("covenant-note://video/a/segment-1.webm"),
            Err(PathError::WrongHost)
        );
        assert!(matches!(
            parse_note_protocol_url("covenant-note://audio/../segment-1.webm"),
            Err(PathError::InvalidPath) | Err(PathError::InvalidNoteId)
        ));
        assert_eq!(
            parse_note_protocol_url("covenant-note://audio/a/extra/segment-1.webm"),
            Err(PathError::InvalidPath)
        );
        assert_eq!(
            parse_note_protocol_url("covenant-note://audio/..%2Fconfig/segment-1.webm"),
            Err(PathError::InvalidNoteId)
        );
        assert_eq!(
            parse_note_protocol_url("covenant-note://audio/note/segment-1234567.webm"),
            Err(PathError::InvalidFileName)
        );
        assert_eq!(
            parse_note_protocol_url("covenant-note://audio/note/audio.webm"),
            Err(PathError::InvalidFileName)
        );
        assert_eq!(
            note_audio_url("../x", "segment-1.webm"),
            Err(PathError::InvalidNoteId)
        );
    }

    #[test]
    fn note_audio_path_stays_inside_the_note_directory() {
        let paths = PlatformPaths::from_user_data("/tmp/covenant-user");
        let target =
            parse_note_protocol_url("covenant-note://audio/note-123/segment-0007.webm")
                .expect("target");
        assert_eq!(
            paths.note_audio_file(&target),
            Ok(Path::new(
                "/tmp/covenant-user/notes/note-123/audio/segment-0007.webm"
            )
            .to_path_buf())
        );
        assert_eq!(
            paths.note_audio_dir("../escape"),
            Err(PathError::InvalidNoteId)
        );
    }

    #[test]
    fn paste_protocol_maps_thumb_and_full_hosts() {
        let thumb = parse_paste_protocol_url("covenant-paste://thumb/item-1").expect("thumb");
        assert_eq!(thumb.kind, PasteImageKind::Thumbnail);
        assert_eq!(thumb.id, "item-1");

        let full = parse_paste_protocol_url("covenant-paste://full/item%2D1").expect("full");
        assert_eq!(full.kind, PasteImageKind::Full);
        assert_eq!(full.id, "item-1");

        assert_eq!(
            paste_image_url(PasteImageKind::Thumbnail, "item-1").as_deref(),
            Ok("covenant-paste://thumb/item-1")
        );
        assert_eq!(
            paste_image_file_name(PasteImageKind::Thumbnail, "item-1").as_deref(),
            Ok("item-1.thumb.png")
        );
        assert_eq!(
            paste_image_file_name(PasteImageKind::Full, "item-1").as_deref(),
            Ok("item-1.png")
        );
        assert_eq!(
            paste_full_image_candidates("item-1")
                .expect("candidates")
                .len(),
            6
        );
    }

    #[test]
    fn paste_protocol_rejects_traversal_and_bad_ids() {
        assert_eq!(
            parse_paste_protocol_url("covenant-note://thumb/x"),
            Err(PathError::WrongScheme)
        );
        assert_eq!(
            parse_paste_protocol_url("covenant-paste://thumb/"),
            Err(PathError::InvalidPath)
        );
        assert_eq!(
            parse_paste_protocol_url("covenant-paste://thumb/a/b"),
            Err(PathError::InvalidPath)
        );
        assert_eq!(
            parse_paste_protocol_url("covenant-paste://thumb/..%2Fetc%2Fpasswd"),
            Err(PathError::InvalidPasteId)
        );
        assert_eq!(
            paste_image_file_name(PasteImageKind::Full, "../x"),
            Err(PathError::InvalidPasteId)
        );
    }

    #[test]
    fn paste_image_paths_live_in_the_blob_directory() {
        let paths = PlatformPaths::from_user_data("/tmp/covenant-user");
        assert_eq!(
            paths.paste_image_file(PasteImageKind::Thumbnail, "abc"),
            Ok(Path::new("/tmp/covenant-user/paste/blobs/abc.thumb.png").to_path_buf())
        );
    }
}
