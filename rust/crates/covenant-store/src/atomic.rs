//! Atomic JSON files and debounced writers.
//!
//! A write goes to a uniquely named temporary file **in the same directory**
//! (so the rename stays on one filesystem), is `fsync`ed, then renamed over the
//! destination. On Unix the parent directory is `fsync`ed too. Readers therefore
//! only ever observe the old or the new document, never a partial one.
//!
//! Reads are tolerant by design, matching the Electron store: a corrupt file is
//! copied to `<file>.bak` and the caller gets [`Default`] instead of an error.
//! [`CoalescedWriter`] adds the 250 ms debounce the app used for hot files
//! (paste index, usage ledger) while keeping the last submitted value.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::StoreError;

/// Default quiet period before a coalesced write hits the disk.
pub const DEFAULT_WRITE_DEBOUNCE: Duration = Duration::from_millis(250);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Where a tolerant read got its value from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadStatus {
    /// The file does not exist; the default value was returned.
    Missing,
    /// The file parsed cleanly.
    Loaded,
    /// The file was corrupt: it was copied to `<file>.bak` and the default value
    /// was returned.
    Recovered,
}

/// Result of [`read_json_tolerant`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadOutcome<T> {
    /// Parsed value, or [`Default`] when missing/corrupt.
    pub value: T,
    /// How the value was obtained.
    pub status: ReadStatus,
}

/// Reads and parses a JSON file, `None` when it does not exist.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, StoreError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StoreError::io(path, error)),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| StoreError::json(path, error))
}

/// Reads a JSON file, backing up a corrupt one and falling back to default.
pub fn read_json_tolerant<T: DeserializeOwned + Default>(
    path: &Path,
) -> Result<ReadOutcome<T>, StoreError> {
    match fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(ReadOutcome {
            value: T::default(),
            status: ReadStatus::Missing,
        }),
        Err(error) => Err(StoreError::io(path, error)),
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(value) => Ok(ReadOutcome {
                value,
                status: ReadStatus::Loaded,
            }),
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "corrupt JSON file, backing it up and using the default value"
                );
                backup_corrupt(path)?;
                Ok(ReadOutcome {
                    value: T::default(),
                    status: ReadStatus::Recovered,
                })
            }
        },
    }
}

/// Copies a corrupt file to `<file>.bak`. Returns the backup path, or `None`
/// when the file disappeared in the meantime.
pub fn backup_corrupt(path: &Path) -> Result<Option<PathBuf>, StoreError> {
    match fs::metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StoreError::io(path, error)),
        Ok(_) => {}
    }
    let target = backup_path(path);
    fs::copy(path, &target).map_err(|error| StoreError::io(&target, error))?;
    Ok(Some(target))
}

/// `<file>.bak`, next to the original.
pub fn backup_path(path: &Path) -> PathBuf {
    let mut raw = path.as_os_str().to_os_string();
    raw.push(".bak");
    PathBuf::from(raw)
}

/// Writes pretty JSON (two-space indent) atomically.
pub fn write_json_atomic<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<(), StoreError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| StoreError::json(path, error))?;
    write_bytes_atomic(path, &bytes)
}

/// Writes compact JSON atomically (note records, paste payloads).
pub fn write_json_compact<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<(), StoreError> {
    let bytes = serde_json::to_vec(value).map_err(|error| StoreError::json(path, error))?;
    write_bytes_atomic(path, &bytes)
}

/// Writes bytes atomically: temp file in the same directory, `fsync`, rename.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let parent = parent_dir(path);
    fs::create_dir_all(parent).map_err(|error| StoreError::io(parent, error))?;
    let temp = temp_path(path);

    let write_result = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        });
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(StoreError::io(&temp, error));
    }

    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(StoreError::io(path, error));
    }
    sync_dir(parent);
    Ok(())
}

fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

fn temp_path(path: &Path) -> PathBuf {
    let parent = parent_dir(path);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "covenant".to_string());
    let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{name}.{}.{sequence}.tmp", std::process::id()))
}

fn sync_dir(directory: &Path) {
    #[cfg(unix)]
    {
        if let Ok(handle) = File::open(directory) {
            // Best effort: some filesystems reject directory fsync.
            let _ = handle.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
    }
}

struct WriterState<T> {
    pending: Option<T>,
    flushing: bool,
    last_error: Option<String>,
}

/// Debounced writer that keeps only the last submitted value.
///
/// The first [`submit`](Self::submit) starts a single background thread; each
/// quiet period of `delay` writes the latest value. Writes are serialized under
/// the same lock as submissions, so [`flush_now`](Self::flush_now) can never be
/// overtaken by a stale background write.
pub struct CoalescedWriter<T: Send + Serialize> {
    path: PathBuf,
    delay: Duration,
    state: Arc<Mutex<WriterState<T>>>,
}

impl<T: Send + Serialize> Clone for CoalescedWriter<T> {
    fn clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            delay: self.delay,
            state: Arc::clone(&self.state),
        }
    }
}

impl<T: Send + Serialize> CoalescedWriter<T> {
    /// Writer with the default 250 ms debounce.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::with_delay(path, DEFAULT_WRITE_DEBOUNCE)
    }

    /// Writer with a custom debounce (tests use a few milliseconds).
    pub fn with_delay(path: impl Into<PathBuf>, delay: Duration) -> Self {
        Self {
            path: path.into(),
            delay,
            state: Arc::new(Mutex::new(WriterState {
                pending: None,
                flushing: false,
                last_error: None,
            })),
        }
    }

    /// Destination file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// True while a value is waiting for the next flush.
    pub fn is_pending(&self) -> bool {
        self.state.lock().pending.is_some()
    }

    /// Error from the most recent background write, if it failed.
    pub fn last_error(&self) -> Option<String> {
        self.state.lock().last_error.clone()
    }

    fn write_pending(path: &Path, state: &mut WriterState<T>) -> Result<(), StoreError> {
        let Some(value) = state.pending.take() else {
            return Ok(());
        };
        match write_json_atomic(path, &value) {
            Ok(()) => {
                state.last_error = None;
                Ok(())
            }
            Err(error) => {
                state.last_error = Some(error.to_string());
                Err(error)
            }
        }
    }
}

impl<T: Send + Serialize> CoalescedWriter<T> {
    /// Writes the pending value synchronously (drop and shutdown path).
    pub fn flush_now(&self) -> Result<(), StoreError> {
        let mut state = self.state.lock();
        Self::write_pending(&self.path, &mut state)
    }
}

impl<T: Send + Serialize + 'static> CoalescedWriter<T> {
    /// Queues `value`, replacing any value not yet written.
    ///
    /// Returns an error only when the background thread cannot be spawned.
    pub fn submit(&self, value: T) -> Result<(), StoreError> {
        let start_thread = {
            let mut state = self.state.lock();
            state.pending = Some(value);
            if state.flushing {
                false
            } else {
                state.flushing = true;
                true
            }
        };
        if !start_thread {
            return Ok(());
        }

        let writer = self.clone();
        let spawn = thread::Builder::new()
            .name("covenant-store-writer".to_string())
            .spawn(move || writer.run());
        if let Err(error) = spawn {
            let mut state = self.state.lock();
            state.flushing = false;
            return Err(StoreError::io(&self.path, error));
        }
        Ok(())
    }

    fn run(&self) {
        loop {
            thread::sleep(self.delay);
            let mut state = self.state.lock();
            let result = Self::write_pending(&self.path, &mut state);
            if let Err(error) = result {
                tracing::warn!(
                    path = %self.path.display(),
                    %error,
                    "coalesced write failed"
                );
            }
            if state.pending.is_none() {
                state.flushing = false;
                return;
            }
        }
    }
}

impl<T: Send + Serialize> Drop for CoalescedWriter<T> {
    fn drop(&mut self) {
        // Flush whatever is still pending; the background thread can only write
        // what it took from `pending`, so this never races with a newer value.
        let _ = self.flush_now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn wait_until(mut predicate: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if predicate() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn round_trip_and_missing_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("data").join("value.json");
        let value: Option<Value> = read_json(&path).expect("missing read");
        assert!(value.is_none());

        write_json_atomic(&path, &json!({ "hello": "world" })).expect("write");
        let value: Option<Value> = read_json(&path).expect("read");
        assert_eq!(value, Some(json!({ "hello": "world" })));
    }

    #[test]
    fn missing_directories_are_created() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("a").join("b").join("c.json");
        write_json_atomic(&path, &vec![1, 2, 3]).expect("write");
        assert!(path.is_file());
    }

    #[test]
    fn corrupt_file_is_backed_up() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("broken.json");
        fs::write(&path, b"{ not json").expect("seed");

        let outcome = read_json_tolerant::<Value>(&path).expect("tolerant read");
        assert_eq!(outcome.status, ReadStatus::Recovered);
        assert_eq!(outcome.value, Value::Null);

        let backup = backup_path(&path);
        assert_eq!(fs::read(&backup).expect("backup"), b"{ not json");
    }

    #[test]
    fn tolerant_read_reports_missing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("absent.json");
        let outcome = read_json_tolerant::<Vec<String>>(&path).expect("read");
        assert_eq!(outcome.status, ReadStatus::Missing);
        assert!(outcome.value.is_empty());
    }

    #[test]
    fn concurrent_writers_leave_a_valid_document() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("concurrent.json");

        std::thread::scope(|scope| {
            for writer in 0..8 {
                let path = path.clone();
                scope.spawn(move || {
                    for sequence in 0..25 {
                        write_json_atomic(
                            &path,
                            &json!({ "writer": writer, "sequence": sequence }),
                        )
                        .expect("concurrent write");
                    }
                });
            }
        });

        let value: Value = read_json(&path).expect("read").expect("present");
        assert!(value["writer"].is_number());
        assert!(value["sequence"].is_number());
    }

    #[test]
    fn coalesced_writer_keeps_the_last_value() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("coalesced.json");
        let writer = CoalescedWriter::with_delay(path.clone(), Duration::from_millis(10));

        for sequence in 0..50 {
            writer
                .submit(json!({ "sequence": sequence }))
                .expect("submit");
        }
        assert!(writer.is_pending());

        let read = || read_json::<Value>(&path).ok().flatten();
        assert!(wait_until(|| {
            matches!(read(), Some(value) if value["sequence"] == 49)
        }));
        assert!(writer.last_error().is_none());
    }

    #[test]
    fn coalesced_flush_is_synchronous() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("flush.json");
        let writer = CoalescedWriter::with_delay(path.clone(), Duration::from_secs(60));
        writer
            .submit(json!({ "value": "flushed" }))
            .expect("submit");
        writer.flush_now().expect("flush");

        let value: Value = read_json(&path).expect("read").expect("present");
        assert_eq!(value["value"], "flushed");
        assert!(!writer.is_pending());
    }
}
