//! Crash-safe JSON and binary persistence.
//!
//! Every write goes to a temporary file in the destination directory, is
//! flushed with `fsync`, renamed over the destination and (on Unix) followed by
//! an `fsync` of the parent directory. Reads tolerate the two failure modes the
//! Electron stores tolerate: a missing file yields [`Default`], and a corrupt
//! file is quarantined as `<name>.corrupt-<timestamp>` then replaced by its
//! `.bak` snapshot when one parses.
//!
//! The helpers never panic: every filesystem or serialization failure is
//! returned as a [`StoreError`], and callers decide whether it is fatal.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

/// Monotonic suffix for temporary file names (avoids collisions between
/// concurrent writers in the same process).
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Errors surfaced by the store crate.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// A filesystem operation failed. `action` is a short verb such as `read`.
    #[error("failed to {action} {path:?}: {source}")]
    Io {
        /// Short description of the attempted operation.
        action: &'static str,
        /// File or directory involved.
        path: PathBuf,
        /// Underlying operating-system error.
        #[source]
        source: io::Error,
    },

    /// A value could not be serialized to or deserialized from JSON.
    #[error("invalid JSON at {path:?}: {source}")]
    Json {
        /// File involved.
        path: PathBuf,
        /// Underlying JSON error.
        #[source]
        source: serde_json::Error,
    },

    /// A note id failed the `/^[a-zA-Z0-9-]{1,80}$/` validation.
    #[error("invalid note id: {0:?}")]
    InvalidNoteId(String),

    /// A domain rule rejected the payload; the message is user-visible.
    #[error("{0}")]
    Validation(String),

    /// Persisted data could not be normalized into a usable record.
    #[error("invalid {kind} data: {message}")]
    InvalidData {
        /// Record kind, for example `note` or `workflow`.
        kind: &'static str,
        /// Human-readable explanation.
        message: String,
    },

    /// A binary payload exceeds the limit for its kind.
    #[error("{kind} exceeds the {limit} byte limit")]
    TooLarge {
        /// Record kind, for example `meeting segment`.
        kind: &'static str,
        /// Maximum accepted size in bytes.
        limit: u64,
    },
}

impl StoreError {
    /// Wraps an [`io::Error`] with the path and action that produced it.
    pub fn io(action: &'static str, path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            action,
            path: path.into(),
            source,
        }
    }
}

/// Current wall-clock time in epoch milliseconds.
pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// The backup path used by [`write_json`]: `<file>.bak` (`config.json.bak`).
pub fn backup_path(path: &Path) -> PathBuf {
    with_suffix(path, ".bak")
}

/// Reads and parses a JSON file.
///
/// * missing file → `Ok(None)`
/// * valid file → `Ok(Some(value))`
/// * corrupt file → the `.bak` snapshot when it parses, else `None`; the
///   corrupt file is renamed to `<file>.corrupt-<timestamp>` first.
pub fn read_value(path: &Path) -> Result<Option<Value>, StoreError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StoreError::io("read", path, error)),
    };

    match serde_json::from_slice::<Value>(&bytes) {
        Ok(value) => Ok(Some(value)),
        Err(primary) => {
            tracing::warn!(
                path = %path.display(),
                error = %primary,
                "store file is corrupt; trying the backup snapshot"
            );
            let recovered = read_backup(path)?;
            quarantine_corrupt(path)?;
            Ok(recovered)
        }
    }
}

/// Reads a JSON file, returning `T::default()` when it is missing or corrupt.
///
/// A file that parses as JSON but does not match `T` (for example after a
/// schema downgrade) also yields the default instead of an error.
pub fn read_json<T>(path: &Path) -> Result<T, StoreError>
where
    T: DeserializeOwned + Default,
{
    read_json_or(path, T::default())
}

/// Reads a JSON file, returning `default` when it is missing or corrupt.
pub fn read_json_or<T>(path: &Path, default: T) -> Result<T, StoreError>
where
    T: DeserializeOwned,
{
    let Some(value) = read_value(path)? else {
        return Ok(default);
    };
    match serde_json::from_value(value) {
        Ok(parsed) => Ok(parsed),
        Err(error) => {
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "store file does not match the expected schema; using defaults"
            );
            Ok(default)
        }
    }
}

/// Atomically writes pretty JSON (two-space indent, trailing newline) and
/// snapshots the previous contents to `<file>.bak` first.
pub fn write_json<T>(path: &Path, value: &T) -> Result<(), StoreError>
where
    T: Serialize + ?Sized,
{
    let bytes = serde_json::to_vec_pretty(value).map_err(|source| StoreError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    let mut payload = bytes;
    payload.push(b'\n');
    write_atomic(path, &payload, true)
}

/// Atomically writes compact JSON without touching the `.bak` snapshot.
///
/// Used for hot paths that rewrite large payloads (notes autosave, paste
/// index) where keeping a full second copy would double the write cost.
pub fn write_json_compact<T>(path: &Path, value: &T) -> Result<(), StoreError>
where
    T: Serialize + ?Sized,
{
    let bytes = serde_json::to_vec(value).map_err(|source| StoreError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    write_atomic(path, &bytes, false)
}

/// Atomically writes UTF-8 text without a backup copy.
pub fn write_text(path: &Path, text: &str) -> Result<(), StoreError> {
    write_atomic(path, text.as_bytes(), false)
}

/// Atomically writes raw bytes without a backup copy (blobs, audio segments).
pub fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    write_atomic(path, bytes, false)
}

/// Reads a UTF-8 text file, or `None` when it does not exist.
pub fn read_text(path: &Path) -> Result<Option<String>, StoreError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StoreError::io("read", path, error)),
    }
}

/// Reads a binary file, or `None` when it does not exist.
pub fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StoreError::io("read", path, error)),
    }
}

/// Creates a directory (and its parents). A blank path is a no-op.
pub fn ensure_dir(path: &Path) -> Result<(), StoreError> {
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    fs::create_dir_all(path).map_err(|error| StoreError::io("create directory", path, error))
}

/// Removes a file, returning `false` when it was already absent.
pub fn remove_file(path: &Path) -> Result<bool, StoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(StoreError::io("remove", path, error)),
    }
}

/// Removes a directory recursively, returning `false` when it was absent.
pub fn remove_dir_all(path: &Path) -> Result<bool, StoreError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(StoreError::io("remove directory", path, error)),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn read_backup(path: &Path) -> Result<Option<Value>, StoreError> {
    let backup = backup_path(path);
    match fs::read(&backup) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) => Ok(Some(value)),
            Err(error) => {
                tracing::warn!(
                    path = %backup.display(),
                    error = %error,
                    "backup snapshot is not valid JSON"
                );
                Ok(None)
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StoreError::io("read backup", backup.as_path(), error)),
    }
}

fn quarantine_corrupt(path: &Path) -> Result<(), StoreError> {
    let target = unique_corrupt_path(path);
    match fs::rename(path, &target) {
        Ok(()) => {
            tracing::warn!(
                source = %path.display(),
                target = %target.display(),
                "quarantined corrupt store file"
            );
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StoreError::io("quarantine", path, error)),
    }
}

fn unique_corrupt_path(path: &Path) -> PathBuf {
    let timestamp = Utc::now().timestamp_millis();
    let mut candidate = with_suffix(path, &format!(".corrupt-{timestamp}"));
    let mut index = 1u32;
    while candidate.exists() {
        candidate = with_suffix(path, &format!(".corrupt-{timestamp}-{index}"));
        index = index.saturating_add(1);
    }
    candidate
}

fn create_parent(path: &Path) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            ensure_dir(parent)?;
        }
    }
    Ok(())
}

fn backup_existing(path: &Path) -> Result<(), StoreError> {
    let backup = backup_path(path);
    match fs::copy(path, &backup) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StoreError::io("back up", path, error)),
    }
}

fn temp_path(path: &Path) -> PathBuf {
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = path.file_name().unwrap_or(OsStr::new("store"));
    let temp_name = format!(".{}.{pid}.{sequence}.tmp", name.to_string_lossy());
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(temp_name),
        _ => PathBuf::from(temp_name),
    }
}

fn write_atomic(path: &Path, bytes: &[u8], keep_backup: bool) -> Result<(), StoreError> {
    create_parent(path)?;
    if keep_backup {
        backup_existing(path)?;
    }

    let temp = temp_path(path);
    let result = write_temp_and_rename(path, &temp, bytes);

    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_temp_and_rename(path: &Path, temp: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let mut file = File::create(temp).map_err(|error| StoreError::io("create", temp, error))?;
    file.write_all(bytes)
        .map_err(|error| StoreError::io("write", temp, error))?;
    file.sync_all()
        .map_err(|error| StoreError::io("sync", temp, error))?;
    drop(file);
    fs::rename(temp, path).map_err(|error| StoreError::io("replace", path, error))?;
    sync_parent(path).map_err(|error| StoreError::io("sync directory", path, error))?;
    Ok(())
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => File::open(parent)?.sync_all(),
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
fn sync_parent(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn missing_files_fall_back_to_default() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("nested").join("config.json");
        let value: Value = read_json(&path).expect("read");
        assert_eq!(value, Value::Null);
        assert!(!path.exists());
    }

    #[test]
    fn pretty_roundtrip_and_trailing_newline() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("data.json");
        write_json(&path, &json!({"a": 1, "b": [true, null]})).expect("write");
        let raw = fs::read_to_string(&path).expect("read raw");
        assert!(raw.contains("\n  \"a\": 1"));
        assert!(raw.ends_with('\n'));
        let value: Value = read_json(&path).expect("read");
        assert_eq!(value, json!({"a": 1, "b": [true, null]}));
    }

    #[test]
    fn overwrite_is_atomic_and_leaves_no_temp_files() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("store.json");
        write_json_compact(&path, &json!({"version": 1})).expect("first");
        write_json_compact(&path, &json!({"version": 2})).expect("second");

        let names: Vec<String> = fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["store.json".to_string()]);
        let value: Value = read_json(&path).expect("read");
        assert_eq!(value, json!({"version": 2}));
    }

    #[test]
    fn corrupt_files_are_quarantined_and_defaulted() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("index.json");
        fs::write(&path, b"{not json").expect("seed corrupt");

        let value: Value = read_json(&path).expect("read");
        assert_eq!(value, Value::Null);
        assert!(!path.exists());

        let quarantined = fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("index.json.corrupt-")
            })
            .count();
        assert_eq!(quarantined, 1);
    }

    #[test]
    fn corrupt_files_recover_from_backup() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("store.json");
        write_json(&path, &json!({"generation": 1})).expect("first");
        write_json(&path, &json!({"generation": 2})).expect("second");
        assert!(backup_path(&path).exists());

        fs::write(&path, b"oops").expect("corrupt main");
        let value: Value = read_json(&path).expect("read");
        assert_eq!(value, json!({"generation": 1}));
        assert!(!path.exists());
    }

    #[test]
    fn schema_mismatch_returns_default_without_quarantine() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("data.json");
        fs::write(&path, br#"{"count": "many"}"#).expect("seed");

        #[derive(Debug, Default, serde::Deserialize, PartialEq)]
        struct Data {
            #[allow(dead_code)]
            count: u32,
        }

        let value: Data = read_json(&path).expect("read");
        assert_eq!(value, Data::default());
        assert!(path.exists());
    }

    #[test]
    fn text_and_binary_roundtrip_and_removal() {
        let dir = TempDir::new().expect("temp dir");
        let text = dir.path().join("notes").join("a.md");
        write_text(&text, "# Hello").expect("write text");
        assert_eq!(
            read_text(&text).expect("read text").as_deref(),
            Some("# Hello")
        );

        let blob = dir.path().join("blobs").join("a.bin");
        write_bytes(&blob, &[0, 1, 2, 255]).expect("write bytes");
        assert_eq!(
            read_bytes(&blob).expect("read bytes").as_deref(),
            Some(&[0, 1, 2, 255][..])
        );

        assert!(remove_file(&blob).expect("remove blob"));
        assert!(!remove_file(&blob).expect("remove blob twice"));
        assert!(remove_dir_all(&dir.path().join("notes")).expect("remove dir"));
        assert!(!remove_dir_all(&dir.path().join("notes")).expect("remove dir twice"));
    }

    #[test]
    fn invalid_note_ids_are_reported_with_the_value() {
        let error = StoreError::InvalidNoteId("../etc".into());
        assert!(error.to_string().contains("../etc"));
    }
}
