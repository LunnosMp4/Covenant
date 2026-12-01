//! Notes on disk.
//!
//! Layout under the userData root:
//!
//! ```text
//! notes/<id>/note.json     compact, Electron-compatible Note document
//! notes/<id>/content.md    plain Markdown mirror of the body
//! notes/<id>/audio/segment-0000.webm
//! notes-index.json         lightweight NoteMeta index
//! ```
//!
//! Note ids become folder names, so every public entry point validates them
//! with [`covenant_core::notes::is_valid_note_id`] before touching the
//! filesystem (path-traversal hardening). Title, body, tag and segment limits
//! are enforced by `covenant-core` normalizers.

use std::path::PathBuf;

use covenant_core::notes::{
    is_valid_note_id, normalize_note_kind, normalize_note_with_fallback, normalize_tags,
    sort_note_metas, to_note_meta, MeetingMeta, MeetingStatus, Note, NoteCreateInput, NoteKind,
    NoteMeta, NoteSaveInput, MAX_MEETING_SEGMENT_BYTES, MAX_NOTE_CONTENT_LENGTH,
    MAX_NOTE_TITLE_LENGTH, NOTE_PREVIEW_LENGTH,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::json::{
    ensure_dir, now_ms, read_text, read_value, remove_dir_all, write_bytes, write_json,
    write_json_compact, write_text, StoreError,
};
use crate::paths::DataPaths;

/// `notes-index.json` document (`{notes: NoteMeta[]}`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NoteIndex {
    /// Metadata for every note, usually sorted pinned-first / newest-first.
    pub notes: Vec<NoteMeta>,
}

fn string_field<'a>(object: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

fn finite_i64(value: Option<&Value>) -> Option<i64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
        .map(|number| number as i64)
}

/// Leniently normalizes one persisted [`NoteMeta`] row.
///
/// Invalid ids are dropped (they cannot map to a folder); everything else is
/// repaired like the electron-store schema would.
pub fn normalize_note_meta(raw: &Value) -> Option<NoteMeta> {
    let object = raw.as_object()?;
    let id = string_field(object, "id")?.trim();
    if !is_valid_note_id(id) {
        return None;
    }

    let kind = if object.get("kind").is_some() {
        normalize_note_kind(string_field(object, "kind"))
    } else if object.get("meetingStatus").is_some() {
        NoteKind::Meeting
    } else {
        NoteKind::Note
    };

    let created_at = finite_i64(object.get("createdAt")).unwrap_or(0);
    let updated_at = finite_i64(object.get("updatedAt"))
        .unwrap_or(created_at)
        .max(created_at);
    let fallback_title = if kind == NoteKind::Meeting {
        "Untitled meeting"
    } else {
        "Untitled note"
    };
    let title = string_field(object, "title")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.chars().take(MAX_NOTE_TITLE_LENGTH).collect::<String>())
        .unwrap_or_else(|| fallback_title.to_string());
    let preview: String = string_field(object, "preview")
        .unwrap_or_default()
        .chars()
        .take(NOTE_PREVIEW_LENGTH)
        .collect();
    let meeting_status =
        string_field(object, "meetingStatus").map(|value| MeetingStatus::parse(Some(value)));
    let meeting_duration_ms = finite_i64(object.get("meetingDurationMs"));
    let meeting_segment_count = finite_i64(object.get("meetingSegmentCount"))
        .filter(|count| *count >= 0)
        .map(|count| count as u32);

    Some(NoteMeta {
        id: id.to_string(),
        title,
        created_at,
        updated_at,
        pinned: matches!(object.get("pinned"), Some(Value::Bool(true))),
        tags: normalize_tags(object.get("tags")),
        kind,
        preview,
        meeting_status,
        meeting_duration_ms,
        meeting_segment_count,
    })
}

/// Validates a note id before it is used as a folder name.
pub fn validate_note_id(id: &str) -> Result<(), StoreError> {
    let trimmed = id.trim();
    if is_valid_note_id(trimmed) {
        Ok(())
    } else {
        Err(StoreError::InvalidNoteId(id.to_string()))
    }
}

/// File-backed note storage plus the `notes-index.json` metadata index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteStore {
    paths: DataPaths,
}

impl NoteStore {
    /// Creates a store for an explicit userData layout.
    pub fn new(paths: DataPaths) -> Self {
        Self { paths }
    }

    /// Creates a store rooted at `root`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self::new(DataPaths::new(root))
    }

    /// The resolved data paths.
    pub fn paths(&self) -> &DataPaths {
        &self.paths
    }

    // -- Index --------------------------------------------------------------

    /// Loads `notes-index.json` (lenient, sorted pinned-first/newest-first).
    ///
    /// A missing or corrupt file yields an empty index. Corrupt files are
    /// quarantined by [`crate::json::read_value`].
    pub fn load_index(&self) -> Result<Vec<NoteMeta>, StoreError> {
        let Some(value) = read_value(&self.paths.notes_index_file())? else {
            return Ok(Vec::new());
        };
        let items = match value {
            Value::Object(mut object) => object
                .remove("notes")
                .and_then(|notes| notes.as_array().cloned())
                .unwrap_or_default(),
            // Be tolerant of a bare array written by older tools.
            Value::Array(items) => items,
            _ => Vec::new(),
        };
        let mut notes: Vec<NoteMeta> = items.iter().filter_map(normalize_note_meta).collect();
        sort_note_metas(&mut notes);
        Ok(notes)
    }

    /// Replaces and persists the whole metadata index.
    pub fn save_index(&self, notes: &[NoteMeta]) -> Result<Vec<NoteMeta>, StoreError> {
        let mut sorted: Vec<NoteMeta> = notes
            .iter()
            .filter(|meta| is_valid_note_id(meta.id.trim()))
            .cloned()
            .collect();
        sort_note_metas(&mut sorted);
        write_json(
            &self.paths.notes_index_file(),
            &NoteIndex {
                notes: sorted.clone(),
            },
        )?;
        Ok(sorted)
    }

    /// One-shot migration from the legacy `preprompts.notes` key.
    ///
    /// Seeds the index only when it is currently empty; returns whether it
    /// wrote anything.
    pub fn seed_from_legacy(&self, legacy: &[NoteMeta]) -> Result<bool, StoreError> {
        if legacy.is_empty() || !self.load_index()?.is_empty() {
            return Ok(false);
        }
        let seeds: Vec<NoteMeta> = legacy
            .iter()
            .filter(|meta| is_valid_note_id(meta.id.trim()))
            .cloned()
            .collect();
        if seeds.is_empty() {
            return Ok(false);
        }
        self.save_index(&seeds)?;
        Ok(true)
    }

    /// Upserts one metadata row (sorted pinned-first / newest-first).
    pub fn upsert_meta(&self, meta: &NoteMeta) -> Result<Vec<NoteMeta>, StoreError> {
        let mut notes = self.load_index()?;
        notes.retain(|item| item.id != meta.id);
        notes.push(meta.clone());
        self.save_index(&notes)
    }

    /// Removes one metadata row from the index.
    pub fn remove_meta(&self, id: &str) -> Result<Vec<NoteMeta>, StoreError> {
        let mut notes = self.load_index()?;
        notes.retain(|item| item.id != id);
        self.save_index(&notes)
    }

    /// Scans `notes/` and rebuilds the index from `note.json` files.
    pub fn rebuild_index(&self) -> Result<Vec<NoteMeta>, StoreError> {
        let entries = match std::fs::read_dir(self.paths.notes_dir()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return self.save_index(&[]);
            }
            Err(error) => {
                return Err(StoreError::io(
                    "read directory",
                    self.paths.notes_dir(),
                    error,
                ));
            }
        };
        let mut metas = Vec::new();
        for entry in entries {
            let entry = entry
                .map_err(|error| StoreError::io("read directory", self.paths.notes_dir(), error))?;
            if !entry.path().is_dir() {
                continue;
            }
            let Some(id) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !is_valid_note_id(&id) {
                continue;
            }
            if let Some(note) = self.read(&id)? {
                metas.push(to_note_meta(&note));
            }
        }
        self.save_index(&metas)
    }

    // -- Notes --------------------------------------------------------------

    /// The note folder, after id validation.
    pub fn note_dir(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_note_id(id)?;
        Ok(self.paths.note_dir(id.trim()))
    }

    /// The note audio folder, after id validation.
    pub fn audio_dir(&self, id: &str) -> Result<PathBuf, StoreError> {
        validate_note_id(id)?;
        Ok(self.paths.note_audio_dir(id.trim()))
    }

    /// Creates a note, writes `note.json` + `content.md`, updates the index.
    pub fn create(&self, input: &NoteCreateInput) -> Result<Note, StoreError> {
        let now = now_ms();
        let id = Uuid::new_v4().to_string();
        let payload = json!({
            "id": id,
            "title": input.title,
            "content": input.content.clone().unwrap_or_default(),
            "createdAt": now,
            "updatedAt": now,
            "pinned": false,
            "tags": input.tags.clone().unwrap_or_default(),
            "kind": input.kind,
            "meeting": input.meeting,
        });
        let note = normalize_note_with_fallback(&payload, &id, now).ok_or_else(|| {
            StoreError::InvalidData {
                kind: "note",
                message: "could not normalize the new note".into(),
            }
        })?;
        self.persist(&note)?;
        Ok(note)
    }

    /// Reads one note, preferring a non-empty `content.md` over the embedded
    /// body so external edits are visible.
    pub fn read(&self, id: &str) -> Result<Option<Note>, StoreError> {
        validate_note_id(id)?;
        let id = id.trim();
        let Some(value) = read_value(&self.paths.note_file(id))? else {
            return Ok(None);
        };
        let Some(mut object) = value.as_object().cloned() else {
            return Ok(None);
        };
        // Trust the folder name over the stored id so a copied file cannot
        // redirect later writes to another note folder.
        object.insert("id".into(), Value::String(id.to_string()));
        let Some(mut note) = normalize_note_with_fallback(&Value::Object(object), id, now_ms())
        else {
            return Ok(None);
        };
        if let Some(content) = read_text(&self.paths.note_content_file(id))? {
            if !content.is_empty() {
                note.content = content.chars().take(MAX_NOTE_CONTENT_LENGTH).collect();
            }
        }
        Ok(Some(note))
    }

    /// Applies user-editable fields and persists the normalized note.
    pub fn save(&self, input: &NoteSaveInput) -> Result<Option<Note>, StoreError> {
        validate_note_id(&input.id)?;
        let id = input.id.trim();
        let Some(existing) = self.read(id)? else {
            return Ok(None);
        };
        let next = Note {
            id: id.to_string(),
            title: input.title.clone().unwrap_or(existing.title),
            content: input.content.clone().unwrap_or(existing.content),
            created_at: existing.created_at,
            updated_at: now_ms(),
            pinned: input.pinned.unwrap_or(existing.pinned),
            tags: input.tags.clone().unwrap_or(existing.tags),
            kind: existing.kind,
            meeting: existing.meeting,
        };
        let normalized = self.normalize_or_error(next)?;
        self.persist(&normalized)?;
        Ok(Some(normalized))
    }

    /// Deletes a note folder recursively and updates the index.
    pub fn delete(&self, id: &str) -> Result<Vec<NoteMeta>, StoreError> {
        validate_note_id(id)?;
        let id = id.trim();
        remove_dir_all(&self.paths.note_dir(id))?;
        self.remove_meta(id)
    }

    /// All metadata rows, sorted pinned-first then newest-first.
    pub fn list_metas(&self) -> Result<Vec<NoteMeta>, StoreError> {
        self.load_index()
    }

    // -- Meeting audio ------------------------------------------------------

    /// Path of one meeting segment (validated id and index formatting).
    pub fn segment_path(&self, id: &str, index: u32) -> Result<PathBuf, StoreError> {
        validate_note_id(id)?;
        Ok(self.paths.note_segment_file(id.trim(), index))
    }

    /// Writes a meeting audio segment, enforcing the 24 MiB cap.
    pub fn save_meeting_segment(
        &self,
        id: &str,
        index: u32,
        bytes: &[u8],
    ) -> Result<PathBuf, StoreError> {
        if bytes.len() as u64 > MAX_MEETING_SEGMENT_BYTES {
            return Err(StoreError::TooLarge {
                kind: "meeting segment",
                limit: MAX_MEETING_SEGMENT_BYTES,
            });
        }
        let path = self.segment_path(id, index)?;
        write_bytes(&path, bytes)?;
        Ok(path)
    }

    /// Reads a meeting audio segment, or `None` when it is absent.
    pub fn read_meeting_segment(
        &self,
        id: &str,
        index: u32,
    ) -> Result<Option<Vec<u8>>, StoreError> {
        let path = self.segment_path(id, index)?;
        crate::json::read_bytes(&path)
    }

    /// Removes the whole audio folder for a note (used when `keepAudio=false`).
    pub fn delete_audio(&self, id: &str) -> Result<bool, StoreError> {
        let directory = self.audio_dir(id)?;
        remove_dir_all(&directory)
    }

    // -- Meeting metadata ---------------------------------------------------

    /// Applies a main-process-owned mutation to the meeting metadata.
    pub fn update_meeting(
        &self,
        id: &str,
        updater: impl FnOnce(&mut MeetingMeta),
    ) -> Result<Option<Note>, StoreError> {
        validate_note_id(id)?;
        let id = id.trim();
        let Some(mut note) = self.read(id)? else {
            return Ok(None);
        };
        let Some(mut meeting) = note.meeting.take() else {
            return Ok(None);
        };
        updater(&mut meeting);
        note.meeting = Some(meeting);
        note.updated_at = now_ms();
        let normalized = self.normalize_or_error(note)?;
        self.persist(&normalized)?;
        Ok(Some(normalized))
    }

    /// Writes the recap into the body and marks the meeting completed.
    pub fn apply_recap(
        &self,
        id: &str,
        recap: &str,
        title: Option<&str>,
    ) -> Result<Option<Note>, StoreError> {
        validate_note_id(id)?;
        let id = id.trim();
        let Some(mut note) = self.read(id)? else {
            return Ok(None);
        };
        let Some(mut meeting) = note.meeting.take() else {
            return Ok(None);
        };
        meeting.recap = Some(recap.to_string());
        meeting.status = MeetingStatus::Completed;
        meeting.error = None;
        note.meeting = Some(meeting);
        note.content = recap.to_string();
        if let Some(title) = title.map(str::trim).filter(|value| !value.is_empty()) {
            note.title = title.to_string();
        }
        note.updated_at = now_ms();
        let normalized = self.normalize_or_error(note)?;
        self.persist(&normalized)?;
        Ok(Some(normalized))
    }

    /// Rewrites interrupted meetings (`recording`/`transcribing`/`summarizing`)
    /// to `error` on startup, keeping segments and transcripts.
    pub fn mark_interrupted_meetings(&self) -> Result<usize, StoreError> {
        let mut touched = 0usize;
        for meta in self.load_index()? {
            let interrupted = matches!(
                meta.meeting_status,
                Some(MeetingStatus::Recording)
                    | Some(MeetingStatus::Transcribing)
                    | Some(MeetingStatus::Summarizing)
            );
            if !interrupted {
                continue;
            }
            let Some(mut note) = self.read(&meta.id)? else {
                continue;
            };
            let Some(mut meeting) = note.meeting.take() else {
                continue;
            };
            let message = if meta.meeting_status == Some(MeetingStatus::Recording) {
                "Recording interrupted before it could be finalized."
            } else {
                "Processing was interrupted. You can retry transcription or generate the recap again."
            };
            let now = now_ms();
            meeting.status = MeetingStatus::Error;
            meeting.ended_at = Some(meeting.ended_at.unwrap_or(now));
            meeting.error = Some(message.to_string());
            note.meeting = Some(meeting);
            note.updated_at = now;
            let normalized = self.normalize_or_error(note)?;
            self.persist(&normalized)?;
            touched += 1;
        }
        Ok(touched)
    }

    // -- Internals ----------------------------------------------------------

    fn normalize_or_error(&self, note: Note) -> Result<Note, StoreError> {
        let value = serde_json::to_value(&note).map_err(|source| StoreError::Json {
            path: self.paths.note_file(&note.id),
            source,
        })?;
        normalize_note_with_fallback(&value, &note.id, now_ms()).ok_or_else(|| {
            StoreError::InvalidData {
                kind: "note",
                message: format!("could not normalize note {:?}", note.id),
            }
        })
    }

    fn persist(&self, note: &Note) -> Result<(), StoreError> {
        ensure_dir(&self.paths.note_audio_dir(&note.id))?;
        write_json_compact(&self.paths.note_file(&note.id), note)?;
        write_text(&self.paths.note_content_file(&note.id), &note.content)?;
        self.upsert_meta(&to_note_meta(note))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn store() -> (TempDir, NoteStore) {
        let dir = TempDir::new().expect("temp dir");
        let store = NoteStore::at(dir.path().join("Covenant"));
        (dir, store)
    }

    fn create_note(store: &NoteStore, title: &str) -> Note {
        store
            .create(&NoteCreateInput {
                title: Some(title.into()),
                content: Some("Body".into()),
                ..Default::default()
            })
            .expect("create")
    }

    #[test]
    fn create_writes_note_content_and_index() {
        let (_dir, store) = store();
        let note = create_note(&store, "  Shopping list  ");
        assert_eq!(note.title, "Shopping list");
        assert_eq!(note.content, "Body");
        assert!(store.paths().note_file(&note.id).is_file());
        assert!(store.paths().note_content_file(&note.id).is_file());
        assert!(store.paths().note_audio_dir(&note.id).is_dir());

        let metas = store.list_metas().expect("index");
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].id, note.id);
        assert_eq!(metas[0].preview, "Body");
    }

    #[test]
    fn meetings_get_default_metadata() {
        let (_dir, store) = store();
        let note = store
            .create(&NoteCreateInput {
                title: Some("Standup".into()),
                kind: Some(NoteKind::Meeting),
                meeting: Some(json!({
                    "status": "recording",
                    "startedAt": 123,
                    "sources": {"microphone": true, "system": false}
                })),
                ..Default::default()
            })
            .expect("create meeting");
        assert_eq!(note.kind, NoteKind::Meeting);
        let meeting = note.meeting.expect("meeting meta");
        assert_eq!(meeting.status, MeetingStatus::Recording);
        assert_eq!(meeting.started_at, 123);
        assert_eq!(meeting.transcription_model, "gpt-4o-transcribe-diarize");
        assert!(meeting.sources.microphone);
        assert!(!meeting.sources.system);
    }

    #[test]
    fn invalid_ids_never_touch_the_filesystem() {
        let (_dir, store) = store();
        assert!(matches!(
            store.read("../escape"),
            Err(StoreError::InvalidNoteId(_))
        ));
        assert!(matches!(
            store.save(&NoteSaveInput {
                id: "a/b".into(),
                ..Default::default()
            }),
            Err(StoreError::InvalidNoteId(_))
        ));
        assert!(matches!(
            store.delete(""),
            Err(StoreError::InvalidNoteId(_))
        ));
        assert!(matches!(
            store.save_meeting_segment("bad id", 0, &[1]),
            Err(StoreError::InvalidNoteId(_))
        ));
    }

    #[test]
    fn save_merges_fields_and_enforces_limits() {
        let (_dir, store) = store();
        let note = create_note(&store, "Original");
        let long_title = "t".repeat(MAX_NOTE_TITLE_LENGTH + 25);
        let long_content = "c".repeat(MAX_NOTE_CONTENT_LENGTH + 10);
        let saved = store
            .save(&NoteSaveInput {
                id: note.id.clone(),
                title: Some(long_title),
                content: Some(long_content),
                pinned: Some(true),
                tags: Some(vec![
                    " Work ".into(),
                    "work".into(),
                    "   ".into(),
                    "x".repeat(60),
                ]),
            })
            .expect("save")
            .expect("exists");
        assert_eq!(saved.title.chars().count(), MAX_NOTE_TITLE_LENGTH);
        assert_eq!(saved.content.chars().count(), MAX_NOTE_CONTENT_LENGTH);
        assert!(saved.pinned);
        assert_eq!(saved.tags, vec!["Work".to_string(), "x".repeat(40)]);

        let reloaded = store.read(&note.id).expect("read").expect("exists");
        assert!(reloaded.pinned);
        let metas = store.list_metas().expect("metas");
        assert!(metas[0].pinned);
    }

    #[test]
    fn content_md_edits_are_read_back() {
        let (_dir, store) = store();
        let note = create_note(&store, "Draft");
        write_text(
            &store.paths().note_content_file(&note.id),
            "# Edited outside",
        )
        .expect("edit");
        let reread = store.read(&note.id).expect("read").expect("exists");
        assert_eq!(reread.content, "# Edited outside");
    }

    #[test]
    fn delete_removes_folder_and_metadata() {
        let (_dir, store) = store();
        let note = create_note(&store, "Temporary");
        let metas = store.delete(&note.id).expect("delete");
        assert!(metas.is_empty());
        assert!(!store.paths().note_dir(&note.id).exists());
        assert!(store.read(&note.id).expect("read").is_none());
    }

    #[test]
    fn index_repairs_partial_rows_and_quarantines_corruption() {
        let (_dir, store) = store();
        write_json(
            &store.paths().notes_index_file(),
            &json!({
                "notes": [
                    {"id": "valid", "title": " Valid ", "createdAt": 2, "updatedAt": 3, "pinned": true, "kind": "note", "preview": "p"},
                    {"id": "../bad", "title": "Bad", "createdAt": 1, "updatedAt": 1},
                    {"id": "meeting", "title": "", "createdAt": 4, "updatedAt": 5, "meetingStatus": "completed", "meetingDurationMs": 1000, "meetingSegmentCount": 3}
                ]
            }),
        )
        .expect("seed");
        let metas = store.load_index().expect("index");
        assert_eq!(metas.len(), 2);
        assert_eq!(metas[0].id, "valid");
        assert!(metas[0].pinned);
        assert_eq!(metas[1].id, "meeting");
        assert_eq!(metas[1].kind, NoteKind::Meeting);
        assert_eq!(metas[1].title, "Untitled meeting");
        assert_eq!(metas[1].meeting_status, Some(MeetingStatus::Completed));
        assert_eq!(metas[1].meeting_segment_count, Some(3));

        std::fs::write(store.paths().notes_index_file(), b"{oops").expect("corrupt");
        assert!(store.load_index().expect("index").is_empty());
        let quarantined = std::fs::read_dir(store.paths().root())
            .expect("dir")
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("notes-index.json.corrupt-")
            });
        assert!(quarantined);
    }

    #[test]
    fn legacy_notes_seed_an_empty_index_once() {
        let (_dir, store) = store();
        let legacy = [NoteMeta {
            id: "legacy".into(),
            title: "Old".into(),
            created_at: 1,
            updated_at: 2,
            pinned: false,
            tags: vec![],
            kind: NoteKind::Note,
            preview: "old".into(),
            meeting_status: None,
            meeting_duration_ms: None,
            meeting_segment_count: None,
        }];
        assert!(store.seed_from_legacy(&legacy).expect("seed"));
        assert_eq!(store.list_metas().expect("index").len(), 1);
        assert!(!store.seed_from_legacy(&legacy).expect("second seed"));
    }

    #[test]
    fn meeting_segments_roundtrip_and_enforce_the_size_cap() {
        let (_dir, store) = store();
        let note = store
            .create(&NoteCreateInput {
                kind: Some(NoteKind::Meeting),
                ..Default::default()
            })
            .expect("create");
        let path = store
            .save_meeting_segment(&note.id, 0, &[1, 2, 3, 4])
            .expect("segment");
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("segment-0000.webm")
        );
        assert_eq!(
            store.read_meeting_segment(&note.id, 0).expect("read"),
            Some(vec![1, 2, 3, 4])
        );

        let oversized = vec![0u8; MAX_MEETING_SEGMENT_BYTES as usize + 1];
        assert!(matches!(
            store.save_meeting_segment(&note.id, 1, &oversized),
            Err(StoreError::TooLarge { .. })
        ));
        assert!(store.delete_audio(&note.id).expect("delete audio"));
        assert!(store
            .read_meeting_segment(&note.id, 0)
            .expect("read")
            .is_none());
    }

    #[test]
    fn update_meeting_and_apply_recap_persist() {
        let (_dir, store) = store();
        let note = store
            .create(&NoteCreateInput {
                kind: Some(NoteKind::Meeting),
                meeting: Some(json!({"status": "recording", "startedAt": 1})),
                ..Default::default()
            })
            .expect("create");
        let updated = store
            .update_meeting(&note.id, |meeting| {
                meeting.status = MeetingStatus::Transcribing;
                meeting.transcript = "hello".into();
            })
            .expect("update")
            .expect("meeting");
        assert_eq!(
            updated.meeting.as_ref().map(|meeting| meeting.status),
            Some(MeetingStatus::Transcribing)
        );

        let recapped = store
            .apply_recap(&note.id, "## Recap\n\n- item", Some("Weekly sync"))
            .expect("recap")
            .expect("meeting");
        assert_eq!(recapped.title, "Weekly sync");
        assert_eq!(recapped.content, "## Recap\n\n- item");
        let meeting = recapped.meeting.expect("meeting");
        assert_eq!(meeting.status, MeetingStatus::Completed);
        assert_eq!(meeting.recap.as_deref(), Some("## Recap\n\n- item"));
        assert!(meeting.error.is_none());
    }

    #[test]
    fn interrupted_meetings_are_marked_as_errors() {
        let (_dir, store) = store();
        let note = store
            .create(&NoteCreateInput {
                kind: Some(NoteKind::Meeting),
                meeting: Some(json!({"status": "recording", "startedAt": 1})),
                ..Default::default()
            })
            .expect("create");
        store
            .upsert_meta(&NoteMeta {
                id: note.id.clone(),
                meeting_status: Some(MeetingStatus::Recording),
                ..to_note_meta(&note)
            })
            .expect("meta");

        assert_eq!(store.mark_interrupted_meetings().expect("mark"), 1);
        let reread = store.read(&note.id).expect("read").expect("exists");
        let meeting = reread.meeting.expect("meeting");
        assert_eq!(meeting.status, MeetingStatus::Error);
        assert_eq!(
            meeting.error.as_deref(),
            Some("Recording interrupted before it could be finalized.")
        );
        assert!(meeting.ended_at.is_some());
    }

    #[test]
    fn rebuild_index_scans_note_folders() {
        let (_dir, store) = store();
        let first = create_note(&store, "First");
        let second = create_note(&store, "Second");
        store.save_index(&[]).expect("clear index");
        let metas = store.rebuild_index().expect("rebuild");
        assert_eq!(metas.len(), 2);
        assert!(metas.iter().any(|meta| meta.id == first.id));
        assert!(metas.iter().any(|meta| meta.id == second.id));
    }
}
