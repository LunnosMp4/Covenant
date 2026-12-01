//! Clipboard history persistence (`paste/`).
//!
//! Layout (Electron compatible):
//!
//! ```text
//! paste/index.json          {version:1, entries:[PasteItemMeta]}
//! paste/items/<id>.json     text/html payloads too large to inline
//! paste/blobs/<id>.png      image bytes
//! paste/blobs/<id>.thumb.png
//! ```
//!
//! Small text payloads (≤ [`PASTE_INLINE_TEXT_LIMIT`], no HTML) stay inline in
//! the index. Images are never base64-encoded into JSON. Retention keeps pinned
//! items forever and applies age before the item cap, like `pasteStore.purge`.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use covenant_core::paste::{
    PasteItemDetail, PasteItemMeta, PasteItemType, PasteManagerSettings, PASTE_INLINE_TEXT_LIMIT,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::json::{
    ensure_dir, now_ms, read_value, remove_file, write_bytes, write_json_compact, StoreError,
};
use crate::paths::DataPaths;

/// Version written to `paste/index.json`.
pub const PASTE_INDEX_VERSION: u32 = 1;

/// `paste/index.json` document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PasteIndex {
    /// Schema version (`1`).
    pub version: u32,
    /// Every stored item (unsorted; the store sorts on read).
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

/// Payload stored in `paste/items/<id>.json` for rich or long text.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedPasteContent {
    /// Plain text, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// HTML markup, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
}

/// Input for [`PasteStore::add`].
#[derive(Debug, Clone, PartialEq)]
pub struct PasteAddInput {
    /// Clipboard item type (`text`, `rich`, `image`, `link`, `file`).
    pub kind: PasteItemType,
    /// Short display preview (already truncated by the capture layer).
    pub preview: String,
    /// Approximate payload size in bytes.
    pub size: u64,
    /// Content hash used for duplicate detection.
    pub hash: String,
    /// Optional search-only text.
    pub search_text: Option<String>,
    /// Creation timestamp; defaults to now.
    pub created_at: Option<i64>,
    /// Application that produced the clipboard content.
    pub source_app: Option<String>,
    /// Link title.
    pub link_title: Option<String>,
    /// Link URL.
    pub link_url: Option<String>,
    /// OCR text for images.
    pub ocr_text: Option<String>,
    /// Character count.
    pub char_count: Option<u64>,
    /// Word count.
    pub word_count: Option<u64>,
    /// Image width in pixels.
    pub image_width: Option<u32>,
    /// Image height in pixels.
    pub image_height: Option<u32>,
    /// File paths for `file` entries.
    pub file_paths: Vec<String>,
    /// Plain text payload.
    pub text: Option<String>,
    /// HTML payload.
    pub html: Option<String>,
    /// Encoded image bytes.
    pub image_buffer: Option<Vec<u8>>,
    /// Downscaled thumbnail bytes.
    pub thumbnail_buffer: Option<Vec<u8>>,
    /// Image extension (`png`, `jpg`, `bmp`); defaults to `png`.
    pub image_ext: Option<String>,
}

impl PasteAddInput {
    /// Creates a minimal text input; other fields can be set with struct update
    /// syntax.
    pub fn new(
        kind: PasteItemType,
        preview: impl Into<String>,
        size: u64,
        hash: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            preview: preview.into(),
            size,
            hash: hash.into(),
            search_text: None,
            created_at: None,
            source_app: None,
            link_title: None,
            link_url: None,
            ocr_text: None,
            char_count: None,
            word_count: None,
            image_width: None,
            image_height: None,
            file_paths: Vec::new(),
            text: None,
            html: None,
            image_buffer: None,
            thumbnail_buffer: None,
            image_ext: None,
        }
    }
}

fn string_field<'a>(object: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

fn finite_u64(value: Option<&Value>) -> Option<u64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite() && *number >= 0.0)
        .map(|number| number as u64)
}

fn finite_i64(value: Option<&Value>) -> Option<i64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
        .map(|number| number as i64)
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '-' || character == '_'
        })
}

fn safe_file_name(name: &str) -> Option<&str> {
    if name.is_empty() || name.len() > 255 {
        return None;
    }
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Some(name),
        _ => None,
    }
}

/// Leniently normalizes one persisted paste metadata row.
pub fn normalize_stored_meta(raw: &Value) -> Option<PasteItemMeta> {
    let object = raw.as_object()?;
    let id = string_field(object, "id")?.trim();
    if !safe_id(id) {
        return None;
    }
    let created_at = finite_i64(object.get("createdAt"))?;

    let mut meta = PasteItemMeta {
        id: id.to_string(),
        kind: PasteItemType::normalize(string_field(object, "type")),
        created_at,
        preview: string_field(object, "preview")
            .unwrap_or_default()
            .to_string(),
        search_text: None,
        pinned: matches!(object.get("pinned"), Some(Value::Bool(true))),
        size: finite_u64(object.get("size")).unwrap_or(0),
        hash: string_field(object, "hash").unwrap_or_default().to_string(),
        source_app: None,
        link_title: None,
        link_url: None,
        ocr_text: None,
        char_count: None,
        word_count: None,
        image_width: None,
        image_height: None,
        blob_file: None,
        thumb_file: None,
        content_file: None,
        inline_text: None,
        file_paths: None,
    };

    if let Some(value) = string_field(object, "searchText") {
        meta.search_text = Some(value.to_string());
    }
    if object.get("sourceApp").is_some() {
        meta.source_app = string_field(object, "sourceApp").map(str::to_string);
    }
    if let Some(value) = string_field(object, "linkTitle") {
        meta.link_title = Some(value.to_string());
    }
    if let Some(value) = string_field(object, "linkUrl") {
        meta.link_url = Some(value.to_string());
    }
    if let Some(value) = string_field(object, "ocrText") {
        meta.ocr_text = Some(value.to_string());
    }
    meta.char_count = finite_u64(object.get("charCount"));
    meta.word_count = finite_u64(object.get("wordCount"));
    meta.image_width = finite_u64(object.get("imageWidth"))
        .filter(|width| *width <= u32::MAX as u64)
        .map(|width| width as u32);
    meta.image_height = finite_u64(object.get("imageHeight"))
        .filter(|height| *height <= u32::MAX as u64)
        .map(|height| height as u32);
    meta.blob_file = string_field(object, "blobFile")
        .and_then(safe_file_name)
        .map(str::to_string);
    meta.thumb_file = string_field(object, "thumbFile")
        .and_then(safe_file_name)
        .map(str::to_string);
    meta.content_file = string_field(object, "contentFile")
        .and_then(safe_file_name)
        .map(str::to_string);
    if let Some(value) = string_field(object, "inlineText") {
        meta.inline_text = Some(value.to_string());
    }
    if let Some(items) = object.get("filePaths").and_then(Value::as_array) {
        let paths: Vec<String> = items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        if !paths.is_empty() {
            meta.file_paths = Some(paths);
        }
    }
    Some(meta)
}

fn pinned_first(a: &PasteItemMeta, b: &PasteItemMeta) -> std::cmp::Ordering {
    b.pinned
        .cmp(&a.pinned)
        .then_with(|| b.created_at.cmp(&a.created_at))
}

/// JSON-file backed clipboard history store.
#[derive(Debug, Clone, PartialEq)]
pub struct PasteStore {
    paths: DataPaths,
    entries: Vec<PasteItemMeta>,
}

impl PasteStore {
    /// Opens the store under `paths`, creating the `items/` and `blobs/`
    /// directories and loading `index.json` (corrupt files degrade to empty).
    pub fn open(paths: DataPaths) -> Result<Self, StoreError> {
        ensure_dir(&paths.paste_items_dir())?;
        ensure_dir(&paths.paste_blobs_dir())?;
        let entries = load_entries(&paths)?;
        Ok(Self { paths, entries })
    }

    /// Opens the store rooted at `root`.
    pub fn open_at(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        Self::open(DataPaths::new(root))
    }

    /// The resolved data paths.
    pub fn paths(&self) -> &DataPaths {
        &self.paths
    }

    /// Metadata only, pinned first then newest first.
    pub fn list(&self) -> Vec<PasteItemMeta> {
        let mut entries = self.entries.clone();
        entries.sort_by(pinned_first);
        entries
    }

    /// Looks up one item by id.
    pub fn get(&self, id: &str) -> Option<&PasteItemMeta> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// Hash of the most recently created entry (consecutive duplicate check).
    pub fn most_recent_hash(&self) -> Option<&str> {
        let newest =
            self.entries
                .iter()
                .fold(None::<&PasteItemMeta>, |newest, entry| match newest {
                    Some(current) if current.created_at > entry.created_at => Some(current),
                    _ => Some(entry),
                })?;
        Some(newest.hash.as_str())
    }

    /// Adds one clipboard item.
    ///
    /// Returns `Ok(None)` when `input.hash` equals the most recent entry's hash
    /// (consecutive duplicate, mirroring the watcher's suppression rule).
    pub fn add(&mut self, input: PasteAddInput) -> Result<Option<PasteItemMeta>, StoreError> {
        if !input.hash.trim().is_empty() {
            if self.most_recent_hash() == Some(input.hash.as_str()) {
                return Ok(None);
            }
        }

        let id = Uuid::new_v4().to_string();
        let mut meta = PasteItemMeta {
            id: id.clone(),
            kind: input.kind,
            created_at: match input.created_at {
                Some(value) => value,
                None => now_ms(),
            },
            preview: input.preview.clone(),
            search_text: input.search_text.clone().filter(|value| !value.is_empty()),
            pinned: false,
            size: input.size,
            hash: input.hash.clone(),
            source_app: input.source_app.clone(),
            link_title: input.link_title.clone().filter(|value| !value.is_empty()),
            link_url: input.link_url.clone().filter(|value| !value.is_empty()),
            ocr_text: input.ocr_text.clone().filter(|value| !value.is_empty()),
            char_count: input.char_count,
            word_count: input.word_count,
            image_width: input.image_width,
            image_height: input.image_height,
            blob_file: None,
            thumb_file: None,
            content_file: None,
            inline_text: None,
            file_paths: if input.file_paths.is_empty() {
                None
            } else {
                Some(input.file_paths.clone())
            },
        };

        let image = input
            .image_buffer
            .as_deref()
            .filter(|bytes| !bytes.is_empty());
        if let Some(image) = image {
            let extension = match input
                .image_ext
                .as_deref()
                .map(|value| {
                    value
                        .chars()
                        .filter(|character| character.is_ascii_alphanumeric())
                        .collect::<String>()
                        .to_ascii_lowercase()
                })
                .filter(|value| !value.is_empty())
            {
                Some(value) => value,
                None => String::from("png"),
            };
            let blob_file = format!("{id}.{extension}");
            write_bytes(&self.paths.paste_blob_file(&blob_file), image)?;
            meta.blob_file = Some(blob_file);

            if let Some(thumbnail) = input
                .thumbnail_buffer
                .as_deref()
                .filter(|bytes| !bytes.is_empty())
            {
                let thumb_file = format!("{id}.thumb.png");
                write_bytes(&self.paths.paste_blob_file(&thumb_file), thumbnail)?;
                meta.thumb_file = Some(thumb_file);
            }
        } else {
            let text = input.text.as_deref().filter(|value| !value.is_empty());
            let html = input.html.as_deref().filter(|value| !value.is_empty());
            let needs_file =
                html.is_some() || text.is_some_and(|value| value.len() > PASTE_INLINE_TEXT_LIMIT);
            if needs_file {
                let content_file = format!("{id}.json");
                let payload = PersistedPasteContent {
                    text: text.map(str::to_string),
                    html: html.map(str::to_string),
                };
                write_json_compact(&self.paths.paste_item_file(&content_file), &payload)?;
                meta.content_file = Some(content_file);
            } else if let Some(text) = text {
                meta.inline_text = Some(text.to_string());
            }
        }

        self.entries.push(meta.clone());
        self.persist()?;
        Ok(Some(meta))
    }

    /// Loads the full payload of an item (`inlineText` or `items/<id>.json`).
    pub fn detail(&self, id: &str) -> Result<Option<PasteItemDetail>, StoreError> {
        let Some(meta) = self.get(id).cloned() else {
            return Ok(None);
        };
        if let Some(text) = meta.inline_text.clone() {
            return Ok(Some(PasteItemDetail {
                meta,
                text: Some(text),
                html: None,
            }));
        }
        if let Some(content_file) = meta.content_file.clone() {
            if let Some(value) = read_value(&self.paths.paste_item_file(&content_file))? {
                if let Ok(content) = serde_json::from_value::<PersistedPasteContent>(value) {
                    return Ok(Some(PasteItemDetail {
                        meta,
                        text: content.text,
                        html: content.html,
                    }));
                }
            }
        }
        Ok(Some(PasteItemDetail {
            meta,
            text: None,
            html: None,
        }))
    }

    /// Case-insensitive search over preview, search text and OCR text.
    ///
    /// Empty queries return the full list. Results keep pinned-first order.
    pub fn search(&self, query: &str) -> Vec<PasteItemMeta> {
        let needle = query.trim().to_lowercase();
        let mut results: Vec<PasteItemMeta> = self
            .entries
            .iter()
            .filter(|meta| {
                needle.is_empty()
                    || meta.preview.to_lowercase().contains(&needle)
                    || meta
                        .search_text
                        .as_deref()
                        .is_some_and(|text| text.to_lowercase().contains(&needle))
                    || meta
                        .ocr_text
                        .as_deref()
                        .is_some_and(|text| text.to_lowercase().contains(&needle))
            })
            .cloned()
            .collect();
        results.sort_by(pinned_first);
        results
    }

    /// Pins or unpins an item. Returns `None` for an unknown id.
    pub fn set_pinned(
        &mut self,
        id: &str,
        pinned: bool,
    ) -> Result<Option<PasteItemMeta>, StoreError> {
        let Some(index) = self.entries.iter().position(|entry| entry.id == id) else {
            return Ok(None);
        };
        if self.entries[index].pinned == pinned {
            return Ok(Some(self.entries[index].clone()));
        }
        self.entries[index].pinned = pinned;
        self.persist()?;
        Ok(Some(self.entries[index].clone()))
    }

    /// Deletes one item and its payload files.
    pub fn delete(&mut self, id: &str) -> Result<bool, StoreError> {
        let Some(index) = self.entries.iter().position(|entry| entry.id == id) else {
            return Ok(false);
        };
        let removed = self.entries.remove(index);
        self.remove_files(&removed)?;
        self.persist()?;
        Ok(true)
    }

    /// Removes items, optionally preserving pinned ones. Returns the count.
    pub fn clear(&mut self, keep_pinned: bool) -> Result<usize, StoreError> {
        let mut kept = Vec::new();
        let mut removed = Vec::new();
        for entry in self.entries.drain(..) {
            if keep_pinned && entry.pinned {
                kept.push(entry);
            } else {
                removed.push(entry);
            }
        }
        self.entries = kept;
        for entry in &removed {
            self.remove_files(entry)?;
        }
        self.persist()?;
        Ok(removed.len())
    }

    /// Enforces `maxAgeDays` then `maxItems`, never removing pinned items.
    ///
    /// Like the Electron store, the item cap applies to unpinned entries only;
    /// pinned entries are always kept.
    pub fn purge(
        &mut self,
        settings: &PasteManagerSettings,
        now_ms: i64,
    ) -> Result<usize, StoreError> {
        let max_age_ms = settings
            .max_age_days
            .map(|days| days as i64 * 24 * 60 * 60 * 1000);

        let mut remove_ids: HashSet<String> = HashSet::new();
        let mut unpinned_newest_first: Vec<&PasteItemMeta> =
            self.entries.iter().filter(|entry| !entry.pinned).collect();
        unpinned_newest_first.sort_by_key(|entry| std::cmp::Reverse(entry.created_at));

        if let Some(max_age_ms) = max_age_ms {
            for entry in &unpinned_newest_first {
                if now_ms.saturating_sub(entry.created_at) > max_age_ms {
                    remove_ids.insert(entry.id.clone());
                }
            }
        }

        let survivors: Vec<&PasteItemMeta> = unpinned_newest_first
            .into_iter()
            .filter(|entry| !remove_ids.contains(&entry.id))
            .collect();
        if survivors.len() > settings.max_items as usize {
            for entry in survivors.into_iter().skip(settings.max_items as usize) {
                remove_ids.insert(entry.id.clone());
            }
        }

        if remove_ids.is_empty() {
            return Ok(0);
        }

        let mut kept = Vec::new();
        let mut removed = Vec::new();
        for entry in self.entries.drain(..) {
            if remove_ids.contains(&entry.id) {
                removed.push(entry);
            } else {
                kept.push(entry);
            }
        }
        self.entries = kept;
        for entry in &removed {
            self.remove_files(entry)?;
        }
        self.persist()?;
        Ok(removed.len())
    }

    /// Readable image path for an item (`thumb` falls back to the full blob).
    pub fn image_path(&self, id: &str, thumb: bool) -> Option<PathBuf> {
        let meta = self.get(id)?;
        let file = if thumb {
            meta.thumb_file.as_deref().or(meta.blob_file.as_deref())?
        } else {
            meta.blob_file.as_deref()?
        };
        let path = self.paths.paste_blob_file(file);
        path.is_file().then_some(path)
    }

    /// Writes the index immediately (mutations already flush, this is for
    /// callers that batch work and want an explicit commit point).
    pub fn flush(&self) -> Result<(), StoreError> {
        self.persist()
    }

    fn persist(&self) -> Result<(), StoreError> {
        write_json_compact(
            &self.paths.paste_index_file(),
            &PasteIndex {
                version: PASTE_INDEX_VERSION,
                entries: self.entries.clone(),
            },
        )
    }

    fn remove_files(&self, meta: &PasteItemMeta) -> Result<(), StoreError> {
        if let Some(file) = &meta.blob_file {
            remove_file(&self.paths.paste_blob_file(file))?;
        }
        if let Some(file) = &meta.thumb_file {
            remove_file(&self.paths.paste_blob_file(file))?;
        }
        if let Some(file) = &meta.content_file {
            remove_file(&self.paths.paste_item_file(file))?;
        }
        Ok(())
    }
}

fn load_entries(paths: &DataPaths) -> Result<Vec<PasteItemMeta>, StoreError> {
    let Some(value) = read_value(&paths.paste_index_file())? else {
        return Ok(Vec::new());
    };
    let items = match value {
        Value::Object(mut object) => object
            .remove("entries")
            .and_then(|entries| entries.as_array().cloned())
            .unwrap_or_default(),
        Value::Array(items) => items,
        _ => Vec::new(),
    };
    Ok(items.iter().filter_map(normalize_stored_meta).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn store() -> (TempDir, PasteStore) {
        let dir = TempDir::new().expect("temp dir");
        let store = PasteStore::open_at(dir.path().join("Covenant")).expect("open");
        (dir, store)
    }

    fn text_input(text: &str, hash: &str) -> PasteAddInput {
        PasteAddInput {
            text: Some(text.into()),
            char_count: Some(text.chars().count() as u64),
            ..PasteAddInput::new(PasteItemType::Text, text, text.len() as u64, hash)
        }
    }

    #[test]
    fn open_creates_the_expected_directories() {
        let (_dir, mut store) = store();
        assert!(store.paths().paste_items_dir().is_dir());
        assert!(store.paths().paste_blobs_dir().is_dir());
        assert!(store.list().is_empty());
    }

    #[test]
    fn short_text_is_stored_inline_and_survives_reload() {
        let (_dir, mut store) = store();
        let meta = store
            .add(text_input("hello clipboard", "hash-1"))
            .expect("add")
            .expect("new");
        assert_eq!(meta.inline_text.as_deref(), Some("hello clipboard"));
        assert!(meta.content_file.is_none());

        let detail = store.detail(&meta.id).expect("detail").expect("found");
        assert_eq!(detail.text.as_deref(), Some("hello clipboard"));

        let reloaded = PasteStore::open(store.paths().clone()).expect("reload");
        assert_eq!(reloaded.list().len(), 1);
        assert_eq!(reloaded.list()[0].hash, "hash-1");
    }

    #[test]
    fn long_or_rich_text_goes_to_a_content_file() {
        let (_dir, mut store) = store();
        let long = "x".repeat(PASTE_INLINE_TEXT_LIMIT + 1);
        let meta = store
            .add(PasteAddInput {
                search_text: Some("long".into()),
                ..text_input(&long, "hash-long")
            })
            .expect("add")
            .expect("new");
        let content_file = meta.content_file.clone().expect("content file");
        assert!(meta.inline_text.is_none());
        assert!(store.paths().paste_item_file(&content_file).is_file());

        let rich = store
            .add(PasteAddInput {
                html: Some("<b>hi</b>".into()),
                ..text_input("hi", "hash-rich")
            })
            .expect("add")
            .expect("new");
        assert!(rich.content_file.is_some());
        let detail = store.detail(&rich.id).expect("detail").expect("found");
        assert_eq!(detail.html.as_deref(), Some("<b>hi</b>"));
        assert_eq!(detail.text.as_deref(), Some("hi"));
    }

    #[test]
    fn images_write_blobs_and_thumbnails() {
        let (_dir, mut store) = store();
        let meta = store
            .add(PasteAddInput {
                image_buffer: Some(vec![137, 80, 78, 71]),
                thumbnail_buffer: Some(vec![1, 2, 3]),
                image_width: Some(640),
                image_height: Some(480),
                image_ext: Some("PNG".into()),
                ..PasteAddInput::new(PasteItemType::Image, "image", 4, "hash-image")
            })
            .expect("add")
            .expect("new");
        let expected_blob = format!("{}.png", meta.id);
        let expected_thumb = format!("{}.thumb.png", meta.id);
        assert_eq!(meta.blob_file.as_deref(), Some(expected_blob.as_str()));
        assert_eq!(meta.thumb_file.as_deref(), Some(expected_thumb.as_str()));
        assert!(store.image_path(&meta.id, false).is_some());
        assert!(store.image_path(&meta.id, true).is_some());
        let detail = store.detail(&meta.id).expect("detail").expect("found");
        assert!(detail.text.is_none());
    }

    #[test]
    fn consecutive_duplicate_hashes_are_ignored() {
        let (_dir, mut store) = store();
        assert!(store.add(text_input("one", "same")).expect("add").is_some());
        assert!(store
            .add(text_input("one again", "same"))
            .expect("add")
            .is_none());
        assert!(store
            .add(text_input("two", "different"))
            .expect("add")
            .is_some());
        // Re-copying an older payload is a legitimate new entry.
        assert!(store.add(text_input("one", "same")).expect("add").is_some());
        assert_eq!(store.list().len(), 3);
    }

    #[test]
    fn list_is_pinned_first_and_search_is_case_insensitive() {
        let (_dir, mut store) = store();
        let older = store
            .add(PasteAddInput {
                created_at: Some(10),
                ..text_input("Deploy notes", "h1")
            })
            .expect("add")
            .expect("new");
        let newer = store
            .add(PasteAddInput {
                created_at: Some(20),
                ocr_text: Some("Invoice TOTAL".into()),
                ..text_input("receipt", "h2")
            })
            .expect("add")
            .expect("new");

        let listed = store.list();
        assert_eq!(listed[0].id, newer.id);
        assert_eq!(listed[1].id, older.id);

        store
            .set_pinned(&older.id, true)
            .expect("pin")
            .expect("found");
        assert_eq!(store.list()[0].id, older.id);

        let matches = store.search("tOtAl");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id, newer.id);
        assert_eq!(store.search("deploy").len(), 1);
        assert_eq!(store.search("missing").len(), 0);
        assert_eq!(store.search("   ").len(), 2);
    }

    #[test]
    fn retention_applies_age_then_cap_and_keeps_pinned_items() {
        let (_dir, mut store) = store();
        let day = 24 * 60 * 60 * 1000;
        let pinned_old = store
            .add(PasteAddInput {
                created_at: Some(0),
                ..text_input("keep me", "h-pin")
            })
            .expect("add")
            .expect("new");
        store
            .set_pinned(&pinned_old.id, true)
            .expect("pin")
            .expect("found");

        for (index, created_at) in [10 * day, 20 * day, 30 * day].into_iter().enumerate() {
            store
                .add(PasteAddInput {
                    created_at: Some(created_at),
                    ..text_input(&format!("item {index}"), &format!("h{index}"))
                })
                .expect("add")
                .expect("new");
        }

        let settings = PasteManagerSettings {
            max_items: 1,
            max_age_days: Some(15),
            ..Default::default()
        };
        // now = 30 days: the 10-day item is older than 15 days, then the cap
        // keeps only the newest unpinned survivor (30 days). The pinned item is
        // untouched even though it is the oldest.
        let removed = store.purge(&settings, 30 * day).expect("purge");
        assert_eq!(removed, 2);
        let remaining = store.list();
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().any(|meta| meta.id == pinned_old.id));
        assert!(remaining.iter().any(|meta| meta.created_at == 30 * day));
    }

    #[test]
    fn clear_can_preserve_pinned_entries() {
        let (_dir, mut store) = store();
        let pinned = store
            .add(text_input("pin", "h1"))
            .expect("add")
            .expect("new");
        store
            .set_pinned(&pinned.id, true)
            .expect("pin")
            .expect("found");
        store
            .add(text_input("drop", "h2"))
            .expect("add")
            .expect("new");
        assert_eq!(store.clear(true).expect("clear"), 1);
        assert_eq!(store.list().len(), 1);
        assert_eq!(store.list()[0].id, pinned.id);
        assert_eq!(store.clear(false).expect("clear all"), 1);
        assert!(store.list().is_empty());
    }

    #[test]
    fn delete_removes_index_entry_and_payload_files() {
        let (_dir, mut store) = store();
        let meta = store
            .add(text_input(&"y".repeat(PASTE_INLINE_TEXT_LIMIT + 5), "h1"))
            .expect("add")
            .expect("new");
        let content_file = meta.content_file.clone().expect("content file");
        let path = store.paths().paste_item_file(&content_file);
        assert!(path.is_file());
        assert!(store.delete(&meta.id).expect("delete"));
        assert!(!path.exists());
        assert!(store.list().is_empty());
        assert!(!store.delete(&meta.id).expect("delete again"));
    }

    #[test]
    fn corrupt_index_falls_back_to_empty_and_unsafe_file_refs_are_dropped() {
        let (_dir, mut store) = store();
        write_json_compact(
            &store.paths().paste_index_file(),
            &serde_json::json!({
                "version": 1,
                "entries": [
                    {"id": "good", "type": "text", "createdAt": 1, "preview": "p", "pinned": false, "size": 1, "hash": "h", "contentFile": "../../etc/passwd"},
                    {"id": "../bad", "type": "text", "createdAt": 1, "preview": "p", "pinned": false, "size": 1, "hash": "h"},
                    "nonsense"
                ]
            }),
        )
        .expect("seed");
        let reloaded = PasteStore::open(store.paths().clone()).expect("reload");
        let entries = reloaded.list();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "good");
        assert!(entries[0].content_file.is_none());

        std::fs::write(store.paths().paste_index_file(), b"{broken").expect("corrupt");
        let fallback = PasteStore::open(store.paths().clone()).expect("reload");
        assert!(fallback.list().is_empty());
    }

    #[test]
    fn image_thumb_falls_back_to_the_full_blob() {
        let (_dir, mut store) = store();
        let meta = store
            .add(PasteAddInput {
                image_buffer: Some(vec![1, 2, 3]),
                ..PasteAddInput::new(PasteItemType::Image, "image", 3, "h")
            })
            .expect("add")
            .expect("new");
        assert!(meta.thumb_file.is_none());
        assert_eq!(
            store.image_path(&meta.id, true),
            store.image_path(&meta.id, false)
        );
        assert!(store.image_path("unknown", false).is_none());
    }
}
