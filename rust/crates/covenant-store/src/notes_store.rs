//! Notes on disk: one Markdown file, one full record and an index.
//!
//! Layout under `<userData>/notes/`:
//!
//! - `<id>.md` — the Markdown body, so notes stay readable and editable in any
//!   editor;
//! - `<id>.json` — the complete [`Note`] (meeting status, segments, transcript,
//!   recap). The `.md` file only carries the body, so meetings need this record
//!   to round-trip;
//! - `<id>/segment-NNNN.webm` — meeting audio, max
//!   [`MAX_MEETING_SEGMENT_BYTES`] per file;
//! - `index.json` — `NoteMeta[]`, sorted pinned-first then most recently
//!   updated. It is rebuilt from the records when missing or corrupt.
//!
//! Ids are validated with [`is_valid_note_id`] before any path is built, so a
//! renderer-supplied id can never escape the notes directory.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use covenant_core::notes::{
    is_valid_note_id, normalize_note, normalize_note_with_fallback, sort_note_metas, to_note_meta,
    Note, NoteCreateInput, NoteKind, NoteMeta, NoteSaveInput, MAX_MEETING_SEGMENT_BYTES,
};
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::atomic::{self, ReadStatus};
use crate::paths::StorePaths;
use crate::StoreError;

const NOTE_RECORD_EXTENSION: &str = "json";
const NOTE_CONTENT_EXTENSION: &str = "md";
/// `segment-\d{1,6}.webm`: six digits is the widest the format allows.
const MAX_AUDIO_SEGMENT_INDEX: u32 = 999_999;

/// Synchronous, mutex-serialized note repository.
pub struct NotesStore {
    directory: PathBuf,
    lock: Mutex<()>,
}

impl NotesStore {
    /// Store at `<userData>/notes`.
    pub fn new(paths: &StorePaths) -> Self {
        Self::from_dir(paths.notes_dir())
    }

    /// Store at an explicit directory.
    pub fn from_dir(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            lock: Mutex::new(()),
        }
    }

    /// Notes directory.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// `notes/index.json`.
    pub fn index_file(&self) -> PathBuf {
        self.directory.join("index.json")
    }

    /// `notes/<id>.md`.
    pub fn content_file(&self, id: &str) -> PathBuf {
        self.directory
            .join(format!("{id}.{NOTE_CONTENT_EXTENSION}"))
    }

    /// `notes/<id>.json`.
    pub fn record_file(&self, id: &str) -> PathBuf {
        self.directory.join(format!("{id}.{NOTE_RECORD_EXTENSION}"))
    }

    /// `notes/<id>/` (meeting audio).
    pub fn audio_dir(&self, id: &str) -> PathBuf {
        self.directory.join(id)
    }

    /// `notes/<id>/segment-NNNN.webm`.
    pub fn audio_segment_path(&self, id: &str, index: u32) -> PathBuf {
        self.audio_dir(id).join(audio_segment_name(index))
    }

    /// Sorted metadata for every note.
    pub fn list(&self) -> Result<Vec<NoteMeta>, StoreError> {
        let _guard = self.lock.lock();
        self.load_index_unlocked()
    }

    /// One note, `None` when it does not exist.
    pub fn read(&self, id: &str) -> Result<Option<Note>, StoreError> {
        validate_id(id)?;
        let _guard = self.lock.lock();
        self.read_note_unlocked(id)
    }

    /// Creates a note with a fresh UUID. Meetings without an explicit
    /// `meeting` payload start as `recording`.
    pub fn create(&self, input: NoteCreateInput, now: i64) -> Result<Note, StoreError> {
        let _guard = self.lock.lock();
        let id = Uuid::new_v4().to_string();
        let kind = input.kind.unwrap_or(NoteKind::Note);
        let mut object = Map::new();
        object.insert("id".to_string(), Value::String(id.clone()));
        object.insert("kind".to_string(), Value::String(kind.as_str().to_string()));
        if let Some(title) = input.title {
            object.insert("title".to_string(), Value::String(title));
        }
        if let Some(content) = input.content {
            object.insert("content".to_string(), Value::String(content));
        }
        if let Some(tags) = input.tags {
            object.insert(
                "tags".to_string(),
                serde_json::to_value(tags)
                    .map_err(|error| StoreError::json(self.record_file(&id), error))?,
            );
        }
        match input.meeting {
            Some(meeting) => {
                object.insert("meeting".to_string(), meeting);
            }
            None if kind == NoteKind::Meeting => {
                object.insert(
                    "meeting".to_string(),
                    json!({ "status": "recording", "startedAt": now }),
                );
            }
            None => {}
        }
        object.insert("createdAt".to_string(), json!(now));
        object.insert("updatedAt".to_string(), json!(now));

        let note = normalize_note(&Value::Object(object), now)
            .ok_or_else(|| StoreError::InvalidNoteId(id.clone()))?;
        self.persist_note_unlocked(&note)?;
        self.upsert_meta_unlocked(&note)?;
        Ok(note)
    }

    /// Partial update; every field goes through `normalize_note`.
    pub fn save(&self, input: NoteSaveInput, now: i64) -> Result<Note, StoreError> {
        validate_id(&input.id)?;
        let _guard = self.lock.lock();
        let existing = self
            .read_note_unlocked(&input.id)?
            .ok_or_else(|| StoreError::NoteNotFound(input.id.clone()))?;

        let mut object = match serde_json::to_value(&existing) {
            Ok(Value::Object(map)) => map,
            Ok(_) => Map::new(),
            Err(error) => return Err(StoreError::json(self.record_file(&input.id), error)),
        };
        if let Some(title) = input.title {
            object.insert("title".to_string(), Value::String(title));
        }
        if let Some(content) = input.content {
            object.insert("content".to_string(), Value::String(content));
        }
        if let Some(pinned) = input.pinned {
            object.insert("pinned".to_string(), Value::Bool(pinned));
        }
        if let Some(tags) = input.tags {
            object.insert(
                "tags".to_string(),
                serde_json::to_value(tags)
                    .map_err(|error| StoreError::json(self.record_file(&input.id), error))?,
            );
        }
        object.insert("updatedAt".to_string(), json!(now.max(existing.updated_at)));

        let note = normalize_note_with_fallback(&Value::Object(object), &input.id, now)
            .ok_or_else(|| StoreError::InvalidNoteId(input.id.clone()))?;
        self.persist_note_unlocked(&note)?;
        self.upsert_meta_unlocked(&note)?;
        Ok(note)
    }

    /// Flips the pin flag and refreshes `updatedAt`.
    pub fn toggle_pin(&self, id: &str, now: i64) -> Result<Note, StoreError> {
        validate_id(id)?;
        let _guard = self.lock.lock();
        let mut note = self
            .read_note_unlocked(id)?
            .ok_or_else(|| StoreError::NoteNotFound(id.to_string()))?;
        note.pinned = !note.pinned;
        note.updated_at = now.max(note.updated_at);
        self.persist_note_unlocked(&note)?;
        self.upsert_meta_unlocked(&note)?;
        Ok(note)
    }

    /// Deletes the note body, record, audio directory and index entry.
    pub fn delete(&self, id: &str) -> Result<bool, StoreError> {
        validate_id(id)?;
        let _guard = self.lock.lock();

        let record = self.record_file(id);
        let content = self.content_file(id);
        let audio = self.audio_dir(id);
        let mut existed = false;
        for file in [&record, &content] {
            if remove_file_if_exists(file)? {
                existed = true;
            }
        }
        match fs::remove_dir_all(&audio) {
            Ok(()) => existed = true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(StoreError::io(&audio, error)),
        }

        let mut metas = self.load_index_unlocked()?;
        let before = metas.len();
        metas.retain(|meta| meta.id != id);
        if metas.len() != before {
            existed = true;
        }
        self.write_index_unlocked(&metas)?;
        Ok(existed)
    }

    /// Writes one meeting audio segment atomically; returns the file name.
    pub fn write_audio_segment(
        &self,
        id: &str,
        index: u32,
        bytes: &[u8],
    ) -> Result<String, StoreError> {
        validate_id(id)?;
        if index > MAX_AUDIO_SEGMENT_INDEX {
            return Err(StoreError::InvalidInput(format!(
                "audio segment index {index} exceeds {MAX_AUDIO_SEGMENT_INDEX}"
            )));
        }
        if bytes.len() as u64 > MAX_MEETING_SEGMENT_BYTES {
            return Err(StoreError::InvalidInput(format!(
                "audio segment is {} bytes, limit is {MAX_MEETING_SEGMENT_BYTES}",
                bytes.len()
            )));
        }
        let path = self.audio_segment_path(id, index);
        atomic::write_bytes_atomic(&path, bytes)?;
        Ok(audio_segment_name(index))
    }

    /// Reads one meeting audio segment, `None` when absent.
    pub fn read_audio_segment(&self, id: &str, index: u32) -> Result<Option<Vec<u8>>, StoreError> {
        validate_id(id)?;
        let path = self.audio_segment_path(id, index);
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(StoreError::io(&path, error)),
        }
    }

    /// Rebuilds `index.json` from the note records on disk.
    pub fn rebuild_index(&self) -> Result<Vec<NoteMeta>, StoreError> {
        let _guard = self.lock.lock();
        self.rebuild_index_unlocked()
    }

    // --- internals (call with the lock held) --------------------------------

    fn read_note_unlocked(&self, id: &str) -> Result<Option<Note>, StoreError> {
        let outcome = atomic::read_json_tolerant::<Value>(&self.record_file(id))?;
        if outcome.status == ReadStatus::Loaded {
            if let Some(note) = normalize_note_with_fallback(&outcome.value, id, crate::now_ms()) {
                return Ok(Some(note));
            }
        }
        self.read_markdown_unlocked(id)
    }

    fn read_markdown_unlocked(&self, id: &str) -> Result<Option<Note>, StoreError> {
        let path = self.content_file(id);
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(StoreError::io(&path, error)),
        };
        let updated_at = fs::metadata(&path)
            .ok()
            .as_ref()
            .map(metadata_ms)
            .unwrap_or_else(crate::now_ms);
        let raw = json!({
            "id": id,
            "content": content,
            "createdAt": updated_at,
            "updatedAt": updated_at,
        });
        Ok(normalize_note_with_fallback(&raw, id, updated_at))
    }

    fn persist_note_unlocked(&self, note: &Note) -> Result<(), StoreError> {
        atomic::write_json_compact(&self.record_file(&note.id), note)?;
        atomic::write_bytes_atomic(&self.content_file(&note.id), note.content.as_bytes())
    }

    fn load_index_unlocked(&self) -> Result<Vec<NoteMeta>, StoreError> {
        let outcome = atomic::read_json_tolerant::<Value>(&self.index_file())?;
        let mut metas = match outcome.status {
            ReadStatus::Loaded => parse_metas(&outcome.value),
            ReadStatus::Missing | ReadStatus::Recovered => self.rebuild_index_unlocked()?,
        };
        sort_note_metas(&mut metas);
        Ok(metas)
    }

    fn rebuild_index_unlocked(&self) -> Result<Vec<NoteMeta>, StoreError> {
        let index_file = self.index_file();
        let mut metas = Vec::new();
        let entries = match fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.write_index_unlocked(&metas)?;
                return Ok(metas);
            }
            Err(error) => return Err(StoreError::io(&self.directory, error)),
        };
        for entry in entries {
            let entry = entry.map_err(|error| StoreError::io(&self.directory, error))?;
            let path = entry.path();
            if path == index_file || path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if !is_valid_note_id(id) {
                continue;
            }
            if let Some(note) = self.read_note_unlocked(id)? {
                metas.push(to_note_meta(&note));
            }
        }
        sort_note_metas(&mut metas);
        self.write_index_unlocked(&metas)?;
        Ok(metas)
    }

    fn upsert_meta_unlocked(&self, note: &Note) -> Result<(), StoreError> {
        let mut metas = self.load_index_unlocked()?;
        metas.retain(|meta| meta.id != note.id);
        metas.push(to_note_meta(note));
        sort_note_metas(&mut metas);
        self.write_index_unlocked(&metas)
    }

    fn write_index_unlocked(&self, metas: &[NoteMeta]) -> Result<(), StoreError> {
        atomic::write_json_atomic(&self.index_file(), &metas)
    }
}

/// `segment-NNNN.webm`, zero-padded to four digits.
pub fn audio_segment_name(index: u32) -> String {
    format!("segment-{index:04}.webm")
}

fn validate_id(id: &str) -> Result<(), StoreError> {
    if is_valid_note_id(id) {
        Ok(())
    } else {
        Err(StoreError::InvalidNoteId(id.to_string()))
    }
}

fn parse_metas(raw: &Value) -> Vec<NoteMeta> {
    match raw.as_array() {
        Some(items) => items
            .iter()
            .filter_map(|item| serde_json::from_value::<NoteMeta>(item.clone()).ok())
            .filter(|meta| is_valid_note_id(&meta.id))
            .collect(),
        None => Vec::new(),
    }
}

fn metadata_ms(meta: &fs::Metadata) -> i64 {
    meta.created()
        .or_else(|_| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or_default()
}

fn remove_file_if_exists(path: &Path) -> Result<bool, StoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(StoreError::io(path, error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::notes::{MeetingStatus, NoteKind};
    use serde_json::json;

    fn store(temp: &tempfile::TempDir) -> NotesStore {
        NotesStore::from_dir(temp.path().join("notes"))
    }

    fn create_plain(store: &NotesStore, title: &str, content: &str) -> Note {
        store
            .create(
                NoteCreateInput {
                    title: Some(title.to_string()),
                    content: Some(content.to_string()),
                    tags: Some(vec!["Dev".to_string(), "dev".to_string()]),
                    ..NoteCreateInput::default()
                },
                1_000,
            )
            .expect("create note")
    }

    #[test]
    fn create_writes_markdown_record_and_index() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let note = create_plain(&store, "Shopping", "# List\n- milk");

        assert!(store.content_file(&note.id).is_file());
        assert!(store.record_file(&note.id).is_file());
        assert_eq!(
            store
                .content_file(&note.id)
                .extension()
                .and_then(|ext| ext.to_str()),
            Some("md")
        );
        assert_eq!(
            fs::read_to_string(store.content_file(&note.id)).expect("body"),
            "# List\n- milk"
        );
        assert_eq!(note.tags, vec!["Dev".to_string()]);

        let metas = store.list().expect("list");
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, note.id);
        assert_eq!(metas[0].title, "Shopping");
        assert_eq!(metas[0].preview, "List - milk");
    }

    #[test]
    fn save_applies_partial_updates_and_limits() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let note = create_plain(&store, "Title", "body");

        let saved = store
            .save(
                NoteSaveInput {
                    id: note.id.clone(),
                    title: Some("  ".to_string()),
                    content: Some("new body".to_string()),
                    pinned: Some(true),
                    tags: Some(vec!["Ops".to_string()]),
                },
                2_000,
            )
            .expect("save");
        assert_eq!(saved.title, "Untitled note");
        assert_eq!(saved.content, "new body");
        assert!(saved.pinned);
        assert_eq!(saved.tags, vec!["Ops".to_string()]);
        assert_eq!(saved.updated_at, 2_000);

        let long_title = "a".repeat(250);
        let truncated = store
            .save(
                NoteSaveInput {
                    id: note.id.clone(),
                    title: Some(long_title),
                    ..NoteSaveInput::default()
                },
                3_000,
            )
            .expect("save long title");
        assert_eq!(
            truncated.title.chars().count(),
            covenant_core::notes::MAX_NOTE_TITLE_LENGTH
        );

        let read_back = store.read(&note.id).expect("read").expect("present");
        assert_eq!(read_back.content, "new body");
        assert!(read_back.pinned);
    }

    #[test]
    fn meetings_round_trip_through_the_record() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let note = store
            .create(
                NoteCreateInput {
                    title: Some("Weekly sync".to_string()),
                    kind: Some(NoteKind::Meeting),
                    meeting: Some(json!({
                        "status": "completed",
                        "startedAt": 100,
                        "endedAt": 200,
                        "durationMs": 100,
                        "segments": [
                            { "index": 0, "file": "segment-0000.webm", "durationMs": 100, "transcript": "hello" }
                        ],
                        "transcriptionModel": "gpt-4o-transcribe-diarize"
                    })),
                    ..NoteCreateInput::default()
                },
                1_000,
            )
            .expect("create meeting");

        let meeting = note.meeting.as_ref().expect("meeting meta");
        assert_eq!(meeting.status, MeetingStatus::Completed);
        assert_eq!(meeting.transcript, "hello");

        let read_back = store.read(&note.id).expect("read").expect("present");
        let meeting = read_back.meeting.as_ref().expect("meeting meta");
        assert_eq!(meeting.segments.len(), 1);
        assert_eq!(meeting.duration_ms, Some(100));
        assert_eq!(read_back.kind, NoteKind::Meeting);

        let meta = &store.list().expect("list")[0];
        assert_eq!(meta.meeting_status, Some(MeetingStatus::Completed));
        assert_eq!(meta.meeting_duration_ms, Some(100));
        assert_eq!(meta.meeting_segment_count, Some(1));
    }

    #[test]
    fn meeting_without_payload_starts_recording() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let note = store
            .create(
                NoteCreateInput {
                    kind: Some(NoteKind::Meeting),
                    ..NoteCreateInput::default()
                },
                42,
            )
            .expect("create");
        let meeting = note.meeting.as_ref().expect("meeting");
        assert_eq!(meeting.status, MeetingStatus::Recording);
        assert_eq!(meeting.started_at, 42);
    }

    #[test]
    fn pin_sorts_first_and_delete_removes_everything() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let first = create_plain(&store, "First", "one");
        let second = create_plain(&store, "Second", "two");

        let pinned = store.toggle_pin(&first.id, 2_000).expect("pin");
        assert!(pinned.pinned);
        let metas = store.list().expect("list");
        assert_eq!(metas[0].id, first.id);

        let segment = store
            .write_audio_segment(&first.id, 3, b"webm")
            .expect("segment");
        assert_eq!(segment, "segment-0003.webm");
        assert!(store.audio_segment_path(&first.id, 3).is_file());
        assert_eq!(
            store.read_audio_segment(&first.id, 3).expect("read"),
            Some(b"webm".to_vec())
        );

        assert!(store.delete(&first.id).expect("delete"));
        assert!(!store.delete(&first.id).expect("delete again"));
        assert!(!store.content_file(&first.id).exists());
        assert!(!store.record_file(&first.id).exists());
        assert!(!store.audio_dir(&first.id).exists());
        let metas = store.list().expect("list");
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, second.id);
    }

    #[test]
    fn invalid_ids_and_missing_notes_are_rejected() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        assert!(matches!(
            store.read("../config"),
            Err(StoreError::InvalidNoteId(_))
        ));
        assert!(matches!(
            store.toggle_pin("..", 1),
            Err(StoreError::InvalidNoteId(_))
        ));
        let missing = store.save(
            NoteSaveInput {
                id: "does-not-exist".to_string(),
                ..NoteSaveInput::default()
            },
            1,
        );
        assert!(matches!(missing, Err(StoreError::NoteNotFound(_))));
    }

    #[test]
    fn oversized_audio_segments_are_rejected() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let note = create_plain(&store, "Audio", "");
        let too_big = vec![0u8; MAX_MEETING_SEGMENT_BYTES as usize + 1];
        let result = store.write_audio_segment(&note.id, 0, &too_big);
        assert!(matches!(result, Err(StoreError::InvalidInput(_))));
        assert!(!store.audio_segment_path(&note.id, 0).exists());
    }

    #[test]
    fn missing_index_is_rebuilt_from_records() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let note = create_plain(&store, "Rebuilt", "content");
        fs::remove_file(store.index_file()).expect("drop index");

        let metas = store.list().expect("list");
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, note.id);
        assert!(store.index_file().is_file());
    }

    #[test]
    fn corrupt_record_falls_back_to_the_markdown_body() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        let note = create_plain(&store, "Recover", "still here");
        fs::write(store.record_file(&note.id), b"{ broken").expect("corrupt");

        let read_back = store.read(&note.id).expect("read").expect("present");
        assert_eq!(read_back.content, "still here");
        assert_eq!(read_back.kind, NoteKind::Note);
    }
}
