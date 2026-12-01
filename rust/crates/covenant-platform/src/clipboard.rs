//! Clipboard capture for the paste manager.
//!
//! Ported from `src/main/paste/clipboardWatcher.ts` (Electron clipboard) and
//! `src/main/paste/clipboardCapture.ts` (classification). The watcher runs on a
//! dedicated thread because every clipboard read is a synchronous OS call, and
//! on X11 it can wait for the owning application to answer.
//!
//! Change detection uses a SHA-256 fingerprint of the snapshot. Images are
//! sampled (length plus the first/last 4 KiB) so a 10 MB screenshot does not
//! get re-hashed every 800 ms; text, HTML and file lists are hashed in full.
//! Classification (files > image > rich > link > text) stays in
//! [`covenant_core::paste::classify_clipboard`]; the callback receives the raw
//! snapshot so the store decides what to persist.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use arboard::Clipboard;
use covenant_core::paste::classify_clipboard;
use sha2::{Digest, Sha256};

use crate::{PlatformError, Result};

pub use covenant_core::paste::RawClipboardSnapshot;

/// Default poll cadence (`clipboardWatcher` uses 800 ms).
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(800);
/// Minimum poll cadence accepted from settings/UI.
pub const MIN_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Maximum poll cadence accepted from settings/UI.
pub const MAX_POLL_INTERVAL: Duration = Duration::from_secs(10);
/// Files beyond this count are ignored (the launcher/history never needs more).
const MAX_FILE_PATHS: usize = 256;
/// Image bytes sampled at each end for the fingerprint.
const IMAGE_SAMPLE_BYTES: usize = 4096;
/// How often the worker checks its stop/pause flags while sleeping.
const IDLE_SLICE: Duration = Duration::from_millis(50);

/// Watcher tuning, mirrored from `PasteManagerSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipboardWatcherConfig {
    /// How often the clipboard is read.
    pub poll_interval: Duration,
    /// Include RGBA images in the snapshot.
    pub capture_images: bool,
    /// Include HTML alongside plain text.
    pub capture_rich_text: bool,
}

impl Default for ClipboardWatcherConfig {
    fn default() -> Self {
        Self {
            poll_interval: DEFAULT_POLL_INTERVAL,
            capture_images: true,
            capture_rich_text: true,
        }
    }
}

impl ClipboardWatcherConfig {
    fn sanitized_interval(&self) -> Duration {
        self.poll_interval
            .clamp(MIN_POLL_INTERVAL, MAX_POLL_INTERVAL)
    }
}

/// Reads the clipboard once, on the calling thread.
///
/// Missing formats are not errors: a text-only clipboard returns an empty
/// `html` and no image. Only a completely unavailable clipboard fails.
pub fn capture_clipboard() -> Result<RawClipboardSnapshot> {
    let mut clipboard =
        Clipboard::new().map_err(|error| PlatformError::Clipboard(error.to_string()))?;
    Ok(read_snapshot(&mut clipboard))
}

fn read_snapshot(clipboard: &mut Clipboard) -> RawClipboardSnapshot {
    let text = clipboard.get_text().unwrap_or_default();
    let html = clipboard.get().html().unwrap_or_default();
    let file_paths = clipboard
        .get()
        .file_list()
        .map(|paths| {
            paths
                .into_iter()
                .filter_map(path_to_string)
                .take(MAX_FILE_PATHS)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let image = clipboard.get_image().ok().map(|image| {
        (
            image.bytes.into_owned(),
            image.width as u32,
            image.height as u32,
        )
    });

    let mut formats = Vec::new();
    if !text.is_empty() {
        formats.push("text/plain".to_string());
    }
    if !html.is_empty() {
        formats.push("text/html".to_string());
    }
    if !file_paths.is_empty() {
        formats.push("text/uri-list".to_string());
    }

    let (image_buffer, image_width, image_height) = match image {
        Some((bytes, width, height)) if !bytes.is_empty() => {
            formats.push("image/png".to_string());
            (Some(bytes), Some(width), Some(height))
        }
        _ => (None, None, None),
    };

    RawClipboardSnapshot {
        formats,
        text,
        html,
        file_paths,
        image_buffer,
        image_width,
        image_height,
    }
}

fn path_to_string(path: PathBuf) -> Option<String> {
    let text = path.to_string_lossy().trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn snapshot_is_empty(snapshot: &RawClipboardSnapshot) -> bool {
    snapshot.text.is_empty()
        && snapshot.html.is_empty()
        && snapshot.file_paths.is_empty()
        && snapshot
            .image_buffer
            .as_ref()
            .is_none_or(|bytes| bytes.is_empty())
}

/// Stable change-detection fingerprint for a clipboard snapshot.
///
/// This is **not** a cryptographic content hash: it deliberately samples large
/// images. Two different screenshots that share dimensions and both 4 KiB
/// edges would collide, which is acceptable for "did the clipboard change?".
pub fn snapshot_fingerprint(snapshot: &RawClipboardSnapshot) -> String {
    let mut hasher = Sha256::new();
    hasher.update(snapshot.text.as_bytes());
    hasher.update([0]);
    hasher.update(snapshot.html.as_bytes());
    hasher.update([0]);
    for path in &snapshot.file_paths {
        hasher.update(path.as_bytes());
        hasher.update([0]);
    }
    hasher.update(snapshot.image_width.unwrap_or(0).to_le_bytes());
    hasher.update(snapshot.image_height.unwrap_or(0).to_le_bytes());
    if let Some(image) = &snapshot.image_buffer {
        hasher.update((image.len() as u64).to_le_bytes());
        if image.len() <= IMAGE_SAMPLE_BYTES * 2 {
            hasher.update(image);
        } else {
            if let Some(head) = image.get(..IMAGE_SAMPLE_BYTES) {
                hasher.update(head);
            }
            if let Some(tail) = image.get(image.len() - IMAGE_SAMPLE_BYTES..) {
                hasher.update(tail);
            }
        }
    }
    format!("{:x}", hasher.finalize())
}

/// A clipboard watcher running on its own thread.
///
/// Drop (or [`ClipboardWatcher::stop`]) ends the thread within one idle slice.
pub struct ClipboardWatcher {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ClipboardWatcher {
    /// Starts polling; `on_capture` runs on the watcher thread.
    ///
    /// The callback is only invoked for non-empty snapshots that
    /// [`classify_clipboard`] accepts under the config flags, and only when the
    /// fingerprint differs from the previous read.
    pub fn start<F>(config: ClipboardWatcherConfig, on_capture: F) -> Result<Self>
    where
        F: Fn(RawClipboardSnapshot) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_paused = Arc::clone(&paused);
        let interval = config.sanitized_interval();

        let thread = thread::Builder::new()
            .name("covenant-clipboard".to_string())
            .spawn(move || {
                let mut clipboard = match Clipboard::new() {
                    Ok(clipboard) => clipboard,
                    Err(error) => {
                        tracing::warn!("clipboard watcher disabled: {error}");
                        return;
                    }
                };

                let mut last_fingerprint = String::new();
                let mut has_fingerprint = false;
                let mut resumed = false;

                while !thread_stop.load(Ordering::Relaxed) {
                    if thread_paused.load(Ordering::Relaxed) {
                        resumed = true;
                        sleep_unless_stopped(IDLE_SLICE, &thread_stop);
                        continue;
                    }
                    if resumed {
                        // Re-read the current clipboard after a pause instead of
                        // comparing against content the user may have changed.
                        last_fingerprint.clear();
                        has_fingerprint = false;
                        resumed = false;
                    }

                    let snapshot = read_snapshot(&mut clipboard);
                    let fingerprint = snapshot_fingerprint(&snapshot);
                    if !has_fingerprint || fingerprint != last_fingerprint {
                        has_fingerprint = true;
                        last_fingerprint = fingerprint;
                        let accepted = classify_clipboard(
                            &snapshot,
                            config.capture_images,
                            config.capture_rich_text,
                        )
                        .is_some();
                        if accepted && !snapshot_is_empty(&snapshot) {
                            on_capture(snapshot);
                        }
                    }

                    sleep_unless_stopped(interval, &thread_stop);
                }
            })
            .map_err(|error| PlatformError::Clipboard(error.to_string()))?;

        Ok(Self {
            stop,
            paused,
            thread: Some(thread),
        })
    }

    /// Temporarily stops reading the clipboard (for example while the paste
    /// manager copies an item back, so the app does not capture itself).
    pub fn pause(&self) {
        self.paused.store(true, Ordering::Relaxed);
    }

    /// Resumes polling and re-reads the current clipboard.
    pub fn resume(&self) {
        self.paused.store(false, Ordering::Relaxed);
    }

    /// Whether the watcher is currently paused.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Stops the thread and waits for it to exit.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                tracing::debug!("clipboard watcher thread panicked");
            }
        }
    }
}

impl Drop for ClipboardWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

fn sleep_unless_stopped(duration: Duration, stop: &AtomicBool) {
    let mut remaining = duration;
    while !remaining.is_zero() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let slice = remaining.min(IDLE_SLICE);
        thread::sleep(slice);
        remaining = remaining.saturating_sub(slice);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_image_byte(snapshot: &mut RawClipboardSnapshot, index: usize, value: u8) {
        if let Some(byte) = snapshot
            .image_buffer
            .as_mut()
            .and_then(|bytes| bytes.get_mut(index))
        {
            *byte = value;
        }
    }

    fn snapshot(text: &str, html: &str, files: &[&str]) -> RawClipboardSnapshot {
        RawClipboardSnapshot {
            formats: Vec::new(),
            text: text.to_string(),
            html: html.to_string(),
            file_paths: files.iter().map(|path| (*path).to_string()).collect(),
            image_buffer: None,
            image_width: None,
            image_height: None,
        }
    }

    #[test]
    fn fingerprints_are_stable_and_content_sensitive() {
        let left = snapshot("hello", "<b>hello</b>", &["/tmp/a.txt"]);
        let right = left.clone();
        assert_eq!(snapshot_fingerprint(&left), snapshot_fingerprint(&right));
        assert_eq!(snapshot_fingerprint(&left).len(), 64);

        let mut changed_text = left.clone();
        changed_text.text = "hello!".to_string();
        assert_ne!(
            snapshot_fingerprint(&left),
            snapshot_fingerprint(&changed_text)
        );

        let mut changed_html = left.clone();
        changed_html.html = "<i>hello</i>".to_string();
        assert_ne!(
            snapshot_fingerprint(&left),
            snapshot_fingerprint(&changed_html)
        );

        let mut changed_files = left.clone();
        changed_files.file_paths = vec!["/tmp/b.txt".to_string()];
        assert_ne!(
            snapshot_fingerprint(&left),
            snapshot_fingerprint(&changed_files)
        );
    }

    #[test]
    fn image_fingerprints_use_dimensions_and_sampled_bytes() {
        let mut image = snapshot("", "", &[]);
        image.image_buffer = Some(vec![7u8; 10_000]);
        image.image_width = Some(100);
        image.image_height = Some(100);
        let first = snapshot_fingerprint(&image);

        let mut resized = image.clone();
        resized.image_width = Some(101);
        assert_ne!(first, snapshot_fingerprint(&resized));

        let mut head_changed = image.clone();
        set_image_byte(&mut head_changed, 0, 8);
        assert_ne!(first, snapshot_fingerprint(&head_changed));

        let mut tail_changed = image.clone();
        let last_index = tail_changed
            .image_buffer
            .as_ref()
            .map(|bytes| bytes.len().saturating_sub(1));
        if let Some(index) = last_index {
            set_image_byte(&mut tail_changed, index, 9);
        }
        assert_ne!(first, snapshot_fingerprint(&tail_changed));

        let mut extra = image.clone();
        extra.image_buffer = Some(vec![7u8; 10_001]);
        assert_ne!(first, snapshot_fingerprint(&extra));
    }

    #[test]
    fn empty_detection_covers_every_payload() {
        assert!(snapshot_is_empty(&RawClipboardSnapshot::default()));
        assert!(snapshot_is_empty(&snapshot("", "", &[])));
        assert!(!snapshot_is_empty(&snapshot("x", "", &[])));
        assert!(!snapshot_is_empty(&snapshot("", "<p></p>", &[])));
        assert!(!snapshot_is_empty(&snapshot("", "", &["/tmp/x"])));
        let mut image = snapshot("", "", &[]);
        image.image_buffer = Some(vec![1]);
        assert!(!snapshot_is_empty(&image));
    }

    #[test]
    fn classification_accepts_text_and_rejects_blank_snapshots() {
        let text = snapshot("some notes", "", &[]);
        assert!(classify_clipboard(&text, true, true).is_some());
        assert!(classify_clipboard(&RawClipboardSnapshot::default(), true, true).is_none());
        assert!(classify_clipboard(&snapshot("", "", &[]), true, true).is_none());
    }
}
