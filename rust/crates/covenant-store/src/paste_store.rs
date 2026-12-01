//! Clipboard history: index, blobs, retention and search.
//!
//! Layout under `<userData>/paste/`:
//!
//! - `index.json` — `{version, entries: PasteItemMeta[]}`, pinned first then
//!   newest, matching the Electron store;
//! - `blobs/blob-<hash>` and `blobs/thumb-<hash>` — raw image bytes, never
//!   base64 in the index;
//! - `items/<id>.json` — `{text?, html?}` payloads when the text is longer than
//!   [`PASTE_INLINE_TEXT_LIMIT`] or carries HTML.
//!
//! Retention never touches pinned entries: age is applied first, then
//! `maxItems` bounds the remaining unpinned entries. Duplicates are detected by
//! [`hash_clip`], which keeps the id (and pin flag) of the previous entry.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use covenant_core::paste::{
    hash_clip, truncate_preview, CapturedClip, PasteItemDetail, PasteItemMeta,
    PasteManagerSettings, PASTE_INLINE_TEXT_LIMIT, PASTE_PREVIEW_LENGTH,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::atomic::{self, ReadStatus};
use crate::paths::StorePaths;
use crate::StoreError;

/// Schema version written into `paste/index.json`.
pub const PASTE_INDEX_VERSION: u32 = 1;

/// Cap on how much payload text is copied into the index for search.
const MAX_SEARCH_TEXT_CHARS: usize = 8_000;

/// `paste/index.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasteIndex {
    /// Document version, currently [`PASTE_INDEX_VERSION`].
    pub version: u32,
    /// Stored metadata, pinned first and newest first.
    pub entries: Vec<PasteItemMeta>,
}

impl Default for PasteIndex {
    fn default() -> Self {
        Self {
            version: PASTE_INDEX_VERSION,
            entries: Vec::new(),
        }
    }
}

/// What to persist for a new clipboard entry.
#[derive(Debug, Clone)]
pub struct PasteAddInput {
    /// Classified clipboard payload.
    pub clip: CapturedClip,
    /// Application the content was copied from, when the platform knows it.
    pub source_app: Option<String>,
    /// OCR text extracted from an image, when OCR ran.
    pub ocr_text: Option<String>,
    /// Thumbnail bytes (≤480 px wide). The platform layer renders them.
    pub thumbnail: Option<Vec<u8>>,
}

impl PasteAddInput {
    /// Plain input around a captured clip.
    pub fn new(clip: CapturedClip) -> Self {
        Self {
            clip,
            source_app: None,
            ocr_text: None,
            thumbnail: None,
        }
    }

    /// Sets the originating application.
    pub fn with_source_app(mut self, source_app: impl Into<String>) -> Self {
        self.source_app = Some(source_app.into());
        self
    }

    /// Sets OCR text extracted from the image.
    pub fn with_ocr_text(mut self, ocr_text: impl Into<String>) -> Self {
        self.ocr_text = Some(ocr_text.into());
        self
    }

    /// Sets the thumbnail bytes.
    pub fn with_thumbnail(mut self, thumbnail: Vec<u8>) -> Self {
        self.thumbnail = Some(thumbnail);
        self
    }
}

/// Result of [`PasteStore::add`].
#[derive(Debug, Clone, PartialEq)]
pub struct PasteAddOutcome {
    /// Stored metadata.
    pub meta: PasteItemMeta,
    /// True when an entry with the same hash already existed and was refreshed.
    pub deduplicated: bool,
}

/// Result of [`PasteStore::purge`].
#[derive(Debug, Clone, PartialEq)]
pub struct PurgeResult {
    /// Entries removed by age or by the item cap.
    pub removed: Vec<PasteItemMeta>,
    /// Entries left after the purge.
    pub remaining: usize,
}

/// Synchronous, mutex-serialized clipboard store.
pub struct PasteStore {
    directory: PathBuf,
    lock: Mutex<()>,
}

impl PasteStore {
    /// Store at `<userData>/paste`.
    pub fn new(paths: &StorePaths) -> Self {
        Self::from_dir(paths.paste_dir())
    }

    /// Store at an explicit directory.
    pub fn from_dir(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            lock: Mutex::new(()),
        }
    }

    /// Paste directory.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// `paste/index.json`.
    pub fn index_file(&self) -> PathBuf {
        self.directory.join("index.json")
    }

    /// `paste/blobs/`.
    pub fn blobs_dir(&self) -> PathBuf {
        self.directory.join("blobs")
    }

    /// `paste/items/`.
    pub fn items_dir(&self) -> PathBuf {
        self.directory.join("items")
    }

    /// Current entries, pinned first then newest.
    pub fn entries(&self) -> Result<Vec<PasteItemMeta>, StoreError> {
        let _guard = self.lock.lock();
        Ok(self.load_index_unlocked()?.entries)
    }

    /// Adds a clip, refreshing the existing entry when the hash matches.
    pub fn add(&self, input: PasteAddInput, now: i64) -> Result<PasteAddOutcome, StoreError> {
        let _guard = self.lock.lock();
        let mut index = self.load_index_unlocked()?;
        let hash = hash_clip(&input.clip);

        let existing = match index.entries.iter().position(|entry| entry.hash == hash) {
            Some(position) => Some(index.entries.remove(position)),
            None => None,
        };

        let (id, pinned, deduplicated) = match &existing {
            Some(entry) => (entry.id.clone(), entry.pinned, true),
            None => (Uuid::new_v4().to_string(), false, false),
        };

        let clip = &input.clip;
        let blob_file = self.write_image_payload(clip, &hash)?;
        let thumb_file = match &input.thumbnail {
            Some(bytes) => {
                let name = format!("thumb-{hash}");
                atomic::write_bytes_atomic(&self.blobs_dir().join(&name), bytes)?;
                Some(name)
            }
            None => None,
        };
        let content_file = self.write_content_payload(clip, &id)?;

        let meta = PasteItemMeta {
            id,
            kind: clip.kind,
            created_at: now,
            preview: truncate_preview(&clip.preview, PASTE_PREVIEW_LENGTH),
            search_text: search_text_for(clip),
            pinned,
            size: clip_size(clip),
            hash: hash.clone(),
            source_app: input.source_app.clone().filter(|value| !value.is_empty()),
            link_title: clip.link_title.clone().filter(|value| !value.is_empty()),
            link_url: clip.link_url.clone().filter(|value| !value.is_empty()),
            ocr_text: input.ocr_text.clone().filter(|value| !value.is_empty()),
            char_count: clip.char_count,
            word_count: clip.word_count,
            image_width: clip.image_width,
            image_height: clip.image_height,
            blob_file,
            thumb_file,
            content_file,
            inline_text: inline_text_for(clip),
            file_paths: if clip.file_paths.is_empty() {
                None
            } else {
                Some(clip.file_paths.clone())
            },
        };

        index.entries.push(meta.clone());
        sort_entries(&mut index.entries);
        self.write_index_unlocked(&index)?;

        Ok(PasteAddOutcome { meta, deduplicated })
    }

    /// Convenience wrapper for [`PasteAddInput::new`].
    pub fn add_clip(&self, clip: &CapturedClip, now: i64) -> Result<PasteAddOutcome, StoreError> {
        self.add(PasteAddInput::new(clip.clone()), now)
    }

    /// Full payload for one item.
    pub fn detail(&self, id: &str) -> Result<Option<PasteItemDetail>, StoreError> {
        let _guard = self.lock.lock();
        let index = self.load_index_unlocked()?;
        let Some(meta) = index.entries.iter().find(|entry| entry.id == id).cloned() else {
            return Ok(None);
        };

        let mut text = meta.inline_text.clone();
        let mut html = None;
        if let Some(relative) = &meta.content_file {
            let Some(path) = resolve_payload_path(&self.directory, relative) else {
                return Err(StoreError::InvalidPasteItem(format!(
                    "unsafe content path: {relative}"
                )));
            };
            if let Some(Value::Object(object)) = atomic::read_json::<Value>(&path)? {
                if let Some(value) = object.get("text").and_then(Value::as_str) {
                    text = Some(value.to_string());
                }
                html = object
                    .get("html")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        }

        Ok(Some(PasteItemDetail { meta, text, html }))
    }

    /// Sets the pin flag; `None` when the item does not exist.
    pub fn set_pinned(&self, id: &str, pinned: bool) -> Result<Option<PasteItemMeta>, StoreError> {
        let _guard = self.lock.lock();
        let mut index = self.load_index_unlocked()?;
        let Some(entry) = index.entries.iter_mut().find(|entry| entry.id == id) else {
            return Ok(None);
        };
        entry.pinned = pinned;
        let meta = entry.clone();
        sort_entries(&mut index.entries);
        self.write_index_unlocked(&index)?;
        Ok(Some(meta))
    }

    /// Flips the pin flag; `None` when the item does not exist.
    pub fn toggle_pin(&self, id: &str) -> Result<Option<PasteItemMeta>, StoreError> {
        let _guard = self.lock.lock();
        let mut index = self.load_index_unlocked()?;
        let Some(entry) = index.entries.iter_mut().find(|entry| entry.id == id) else {
            return Ok(None);
        };
        entry.pinned = !entry.pinned;
        let meta = entry.clone();
        sort_entries(&mut index.entries);
        self.write_index_unlocked(&index)?;
        Ok(Some(meta))
    }

    /// Removes one item and its payload files.
    pub fn delete(&self, id: &str) -> Result<bool, StoreError> {
        let _guard = self.lock.lock();
        let mut index = self.load_index_unlocked()?;
        let Some(position) = index.entries.iter().position(|entry| entry.id == id) else {
            return Ok(false);
        };
        let meta = index.entries.remove(position);
        self.write_index_unlocked(&index)?;
        self.remove_payloads(&meta)?;
        Ok(true)
    }

    /// Removes every item, including pinned ones, and their payloads.
    pub fn clear(&self) -> Result<usize, StoreError> {
        let _guard = self.lock.lock();
        let mut index = self.load_index_unlocked()?;
        let removed = std::mem::take(&mut index.entries);
        self.write_index_unlocked(&index)?;
        for meta in &removed {
            self.remove_payloads(meta)?;
        }
        Ok(removed.len())
    }

    /// Applies the retention policy: age first, then the unpinned item cap.
    pub fn purge(
        &self,
        settings: &PasteManagerSettings,
        now: i64,
    ) -> Result<PurgeResult, StoreError> {
        let _guard = self.lock.lock();
        let mut index = self.load_index_unlocked()?;
        let mut removed = Vec::new();

        if let Some(max_age_days) = settings.max_age_days {
            let max_age_ms = i64::try_from(max_age_days)
                .unwrap_or(i64::MAX)
                .saturating_mul(crate::MS_PER_DAY);
            let cutoff = now.saturating_sub(max_age_ms);
            index.entries.retain(|entry| {
                if !entry.pinned && entry.created_at < cutoff {
                    removed.push(entry.clone());
                    false
                } else {
                    true
                }
            });
        }

        let max_items = usize::try_from(settings.max_items).unwrap_or(usize::MAX);
        let mut unpinned_kept = 0usize;
        let mut kept = Vec::with_capacity(index.entries.len());
        for entry in index.entries {
            if entry.pinned {
                kept.push(entry);
            } else if unpinned_kept < max_items {
                unpinned_kept += 1;
                kept.push(entry);
            } else {
                removed.push(entry);
            }
        }

        index.entries = kept;
        sort_entries(&mut index.entries);
        self.write_index_unlocked(&index)?;
        for meta in &removed {
            self.remove_payloads(meta)?;
        }

        Ok(PurgeResult {
            removed,
            remaining: index.entries.len(),
        })
    }

    /// Case-insensitive search over `searchText`, `preview` and `ocrText`.
    ///
    /// Scoring: a field starting with the needle (3) beats a whole-word match
    /// (2), which beats a plain substring (1). Ties go to pinned then newest.
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<PasteItemMeta>, StoreError> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let _guard = self.lock.lock();
        let index = self.load_index_unlocked()?;
        let mut scored: Vec<(u32, &PasteItemMeta)> = index
            .entries
            .iter()
            .filter_map(|entry| {
                let score = entry_score(entry, &needle);
                (score > 0).then_some((score, entry))
            })
            .collect();
        scored.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| right.1.pinned.cmp(&left.1.pinned))
                .then_with(|| right.1.created_at.cmp(&left.1.created_at))
        });
        Ok(scored
            .into_iter()
            .take(limit)
            .map(|(_, entry)| entry.clone())
            .collect())
    }

    // --- internals (call with the lock held) --------------------------------

    fn load_index_unlocked(&self) -> Result<PasteIndex, StoreError> {
        let outcome = atomic::read_json_tolerant::<Value>(&self.index_file())?;
        if outcome.status != ReadStatus::Loaded {
            return Ok(PasteIndex::default());
        }
        let Some(object) = outcome.value.as_object() else {
            return Ok(PasteIndex::default());
        };
        let version = object
            .get("version")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(PASTE_INDEX_VERSION);
        let mut entries: Vec<PasteItemMeta> = object
            .get("entries")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| serde_json::from_value::<PasteItemMeta>(item.clone()).ok())
                    .filter(|meta| !meta.id.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        for meta in &mut entries {
            meta.preview = truncate_preview(&meta.preview, PASTE_PREVIEW_LENGTH);
        }
        sort_entries(&mut entries);
        Ok(PasteIndex { version, entries })
    }

    fn write_index_unlocked(&self, index: &PasteIndex) -> Result<(), StoreError> {
        atomic::write_json_atomic(&self.index_file(), index)
    }

    fn write_image_payload(
        &self,
        clip: &CapturedClip,
        hash: &str,
    ) -> Result<Option<String>, StoreError> {
        let Some(image) = &clip.image_buffer else {
            return Ok(None);
        };
        let name = format!("blob-{hash}");
        atomic::write_bytes_atomic(&self.blobs_dir().join(&name), image)?;
        Ok(Some(name))
    }

    fn write_content_payload(
        &self,
        clip: &CapturedClip,
        id: &str,
    ) -> Result<Option<String>, StoreError> {
        let text = clip.text.as_deref().unwrap_or("");
        let html = clip.html.as_deref().unwrap_or("");
        let has_html = !html.is_empty();
        let too_long = text.encode_utf16().count() > PASTE_INLINE_TEXT_LIMIT;
        if !has_html && !too_long {
            return Ok(None);
        }
        let relative = format!("items/{id}.json");
        let payload = json!({
            "text": (!text.is_empty()).then_some(text),
            "html": has_html.then_some(html),
        });
        atomic::write_json_compact(&self.directory.join(&relative), &payload)?;
        Ok(Some(relative))
    }

    fn remove_payloads(&self, meta: &PasteItemMeta) -> Result<(), StoreError> {
        let blobs = self.blobs_dir();
        let payloads = [
            (meta.blob_file.as_deref(), &blobs),
            (meta.thumb_file.as_deref(), &blobs),
            (meta.content_file.as_deref(), &self.directory),
        ];
        for (relative, base) in payloads {
            let Some(relative) = relative else {
                continue;
            };
            let Some(path) = resolve_payload_path(base, relative) else {
                continue;
            };
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(StoreError::io(&path, error)),
            }
        }
        Ok(())
    }
}

fn sort_entries(entries: &mut [PasteItemMeta]) {
    entries.sort_by(|left, right| {
        right
            .pinned
            .cmp(&left.pinned)
            .then_with(|| right.created_at.cmp(&left.created_at))
    });
}

fn clip_size(clip: &CapturedClip) -> u64 {
    if clip.size > 0 {
        return clip.size;
    }
    let text = clip.text.as_deref().map_or(0, |value| value.len() as u64);
    let html = clip.html.as_deref().map_or(0, |value| value.len() as u64);
    let image = clip
        .image_buffer
        .as_ref()
        .map_or(0, |value| value.len() as u64);
    text.saturating_add(html).saturating_add(image)
}

fn search_text_for(clip: &CapturedClip) -> Option<String> {
    let source = clip
        .text
        .as_deref()
        .or(clip.link_title.as_deref())
        .unwrap_or(clip.preview.as_str())
        .trim();
    if source.is_empty() {
        return None;
    }
    Some(source.chars().take(MAX_SEARCH_TEXT_CHARS).collect())
}

fn inline_text_for(clip: &CapturedClip) -> Option<String> {
    let text = clip.text.as_deref()?;
    if text.is_empty() || text.encode_utf16().count() > PASTE_INLINE_TEXT_LIMIT {
        return None;
    }
    if clip.html.as_deref().is_some_and(|html| !html.is_empty()) {
        return None;
    }
    Some(text.to_string())
}

fn entry_score(meta: &PasteItemMeta, needle: &str) -> u32 {
    [
        meta.search_text.as_deref(),
        Some(meta.preview.as_str()),
        meta.ocr_text.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(|field| field_score(field, needle))
    .max()
    .unwrap_or(0)
}

fn field_score(haystack: &str, needle: &str) -> u32 {
    let haystack = haystack.to_lowercase();
    if !haystack.contains(needle) {
        return 0;
    }
    if haystack.starts_with(needle) {
        return 3;
    }
    if haystack
        .split(|character: char| !character.is_alphanumeric())
        .any(|word| word == needle)
    {
        return 2;
    }
    1
}

/// Joins an index-relative payload path, refusing traversal.
fn resolve_payload_path(root: &Path, relative: &str) -> Option<PathBuf> {
    let relative = Path::new(relative);
    if relative.is_absolute()
        || relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir
                    | Component::RootDir
                    | Component::Prefix(_)
                    | Component::CurDir
            )
        })
    {
        return None;
    }
    Some(root.join(relative))
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::paste::PasteItemType;

    fn store(temp: &tempfile::TempDir) -> PasteStore {
        PasteStore::from_dir(temp.path().join("paste"))
    }

    fn text_clip(text: &str) -> CapturedClip {
        let mut clip = CapturedClip::new(PasteItemType::Text, text, text.len() as u64);
        clip.text = Some(text.to_string());
        clip.char_count = Some(text.encode_utf16().count() as u64);
        clip
    }

    #[test]
    fn short_text_is_inline_and_long_text_is_a_payload_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);

        let short = store
            .add(PasteAddInput::new(text_clip("hello")), 1_000)
            .expect("short")
            .meta;
        assert_eq!(short.inline_text.as_deref(), Some("hello"));
        assert!(short.content_file.is_none());
        let detail = store.detail(&short.id).expect("detail").expect("present");
        assert_eq!(detail.text.as_deref(), Some("hello"));

        let long_text = "x".repeat(PASTE_INLINE_TEXT_LIMIT + 1);
        let long = store
            .add(PasteAddInput::new(text_clip(&long_text)), 2_000)
            .expect("long")
            .meta;
        assert!(long.inline_text.is_none());
        let relative = long.content_file.clone().expect("content file");
        assert_eq!(relative, format!("items/{}.json", long.id));
        assert!(store.directory().join(&relative).is_file());
        let detail = store.detail(&long.id).expect("detail").expect("present");
        assert_eq!(detail.text.as_deref(), Some(long_text.as_str()));
    }

    #[test]
    fn duplicates_are_refreshed_by_hash() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let clip = text_clip("same content");

        let first = store
            .add(PasteAddInput::new(clip.clone()), 1_000)
            .expect("first");
        assert!(!first.deduplicated);
        let _pinned = store.set_pinned(&first.meta.id, true).expect("pin");

        let second = store
            .add(PasteAddInput::new(clip), 2_000)
            .expect("duplicate");
        assert!(second.deduplicated);
        assert_eq!(second.meta.id, first.meta.id);
        assert_eq!(second.meta.created_at, 2_000);
        assert!(second.meta.pinned);

        let entries = store.entries().expect("entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, first.meta.id);
    }

    #[test]
    fn images_write_blob_and_thumbnail() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let mut clip = CapturedClip::new(PasteItemType::Image, "diagram", 3);
        clip.image_buffer = Some(vec![1, 2, 3]);
        clip.image_width = Some(64);
        clip.image_height = Some(32);

        let outcome = store
            .add(
                PasteAddInput::new(clip)
                    .with_source_app("Covenant")
                    .with_thumbnail(vec![9, 9]),
                1_000,
            )
            .expect("image");
        let meta = outcome.meta;
        let blob = meta.blob_file.clone().expect("blob");
        let thumb = meta.thumb_file.clone().expect("thumb");
        assert_eq!(blob, format!("blob-{}", meta.hash));
        assert_eq!(thumb, format!("thumb-{}", meta.hash));
        assert_eq!(
            fs::read(store.blobs_dir().join(&blob)).expect("blob bytes"),
            vec![1, 2, 3]
        );
        assert!(store.blobs_dir().join(&thumb).is_file());
        assert_eq!(meta.image_width, Some(64));
        assert_eq!(meta.image_height, Some(32));
        assert_eq!(meta.source_app.as_deref(), Some("Covenant"));
    }

    #[test]
    fn purge_applies_age_then_cap_and_keeps_pinned() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let now = 10 * crate::MS_PER_DAY;

        let pinned = store
            .add(PasteAddInput::new(text_clip("pinned")), 0)
            .expect("pinned")
            .meta;
        store.set_pinned(&pinned.id, true).expect("pin");
        store
            .add(PasteAddInput::new(text_clip("old")), 0)
            .expect("old");
        store
            .add(PasteAddInput::new(text_clip("a")), now - 2_000)
            .expect("a");
        store
            .add(PasteAddInput::new(text_clip("b")), now - 1_000)
            .expect("b");

        let settings = PasteManagerSettings {
            max_items: 1,
            max_age_days: Some(1),
            ..PasteManagerSettings::default()
        };
        let result = store.purge(&settings, now).expect("purge");
        assert_eq!(result.removed.len(), 2);
        assert_eq!(result.remaining, 2);

        let entries = store.entries().expect("entries");
        assert_eq!(entries.len(), 2);
        assert!(entries[0].pinned);
        assert_eq!(entries[0].id, pinned.id);
        assert_eq!(entries[1].inline_text.as_deref(), Some("b"));
    }

    #[test]
    fn search_ranks_prefix_then_whole_word_then_substring() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        for (index, text) in ["cargo build", "run cargo", "encargo"].iter().enumerate() {
            store
                .add(PasteAddInput::new(text_clip(text)), 1_000 + index as i64)
                .expect("add");
        }

        let results = store.search("cargo", 10).expect("search");
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].preview, "cargo build");
        assert_eq!(results[1].preview, "run cargo");
        assert_eq!(results[2].preview, "encargo");

        let limited = store.search("cargo", 1).expect("search");
        assert_eq!(limited.len(), 1);
        assert!(store.search("   ", 10).expect("blank").is_empty());
        assert!(store.search("cargo", 0).expect("zero").is_empty());
    }

    #[test]
    fn search_includes_ocr_text() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let mut clip = CapturedClip::new(PasteItemType::Image, "screenshot", 2);
        clip.image_buffer = Some(vec![1, 2]);
        store
            .add(
                PasteAddInput::new(clip).with_ocr_text("Invoice total 42"),
                1_000,
            )
            .expect("image");
        let results = store.search("invoice", 10).expect("search");
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn delete_and_clear_remove_payloads() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let mut clip = CapturedClip::new(PasteItemType::Image, "image", 3);
        clip.image_buffer = Some(vec![4, 5, 6]);
        let image = store
            .add(PasteAddInput::new(clip).with_thumbnail(vec![7]), 1_000)
            .expect("image")
            .meta;
        let blob = store
            .blobs_dir()
            .join(image.blob_file.clone().expect("blob"));

        assert!(store.delete(&image.id).expect("delete"));
        assert!(!blob.exists());
        assert!(!store.delete(&image.id).expect("delete again"));
        assert!(store.entries().expect("entries").is_empty());

        let text = store
            .add(PasteAddInput::new(text_clip("one")), 2_000)
            .expect("text")
            .meta;
        let pinned = store
            .add(PasteAddInput::new(text_clip("two")), 3_000)
            .expect("text")
            .meta;
        store.set_pinned(&pinned.id, true).expect("pin");
        assert_eq!(store.clear().expect("clear"), 2);
        assert!(store.entries().expect("entries").is_empty());
        assert!(store.detail(&text.id).expect("detail").is_none());
    }

    #[test]
    fn detail_rejects_traversal_paths() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let mut index = PasteIndex {
            version: PASTE_INDEX_VERSION,
            entries: Vec::new(),
        };
        let mut meta = store
            .add(PasteAddInput::new(text_clip("safe")), 1_000)
            .expect("add")
            .meta;
        meta.content_file = Some("../config.json".to_string());
        index.entries.push(meta.clone());
        atomic::write_json_atomic(&store.index_file(), &index).expect("write index");

        let result = store.detail(&meta.id);
        assert!(matches!(result, Err(StoreError::InvalidPasteItem(_))));
    }
}
