//! `ipc/notes.ts` — notes CRUD.
//!
//! Meetings (`notes:meeting:*`), AI recap streaming (`notes:ai`) and
//! re-transcription need the audio capture and the OpenAI transcription
//! endpoints; they answer `NOT_IMPLEMENTED` with the missing owner crate.

use std::sync::Arc;

use covenant_core::notes::{to_note_meta, Note, NoteMeta};
use covenant_core::protocol::{NotesCommand, NotesEvent, UiError};

use crate::commands::Dispatcher;

impl Dispatcher {
    pub(crate) async fn notes(&self, command: NotesCommand) {
        match command {
            NotesCommand::List => self.list_notes().await,
            NotesCommand::Load(id) => self.load_note(id).await,
            NotesCommand::Create(input) => self.create_note(*input).await,
            NotesCommand::Save(input) => self.save_note(*input).await,
            NotesCommand::Delete(id) => self.delete_note(id).await,
            NotesCommand::TogglePin { id, pinned } => self.toggle_pin(id, pinned).await,
            NotesCommand::StartMeeting { .. } => self.not_implemented(
                "notes.meeting.start",
                "Meeting capture needs covenant-platform audio + microphone permissions.",
            ),
            NotesCommand::StopMeeting(_) => self.not_implemented(
                "notes.meeting.stop",
                "Meeting capture needs covenant-platform audio + OpenAI transcription.",
            ),
            NotesCommand::AppendMeetingSegment { .. } => self.not_implemented(
                "notes.meeting.segment",
                "Meeting capture needs covenant-platform audio + OpenAI transcription.",
            ),
            NotesCommand::Retranscribe(_) => self.not_implemented(
                "notes.meeting.retranscribe",
                "Re-transcription needs the OpenAI audio endpoint (covenant-ai).",
            ),
        }
    }

    async fn list_notes(&self) {
        let store = Arc::clone(&self.services.notes);
        match self.blocking("list notes", move || store.list()).await {
            Ok(notes) => self.ui.notes(NotesEvent::Listed(notes)),
            Err(error) => self.ui.error(error),
        }
    }

    async fn load_note(&self, id: String) {
        let store = Arc::clone(&self.services.notes);
        match self.blocking("load note", move || store.read(&id)).await {
            Ok(Some(note)) => self.ui.notes(NotesEvent::Loaded(Box::new(note))),
            Ok(None) => self.note_not_found(),
            Err(error) => self.ui.error(error),
        }
    }

    async fn create_note(&self, input: covenant_core::notes::NoteCreateInput) {
        let store = Arc::clone(&self.services.notes);
        let now = covenant_store::now_ms();
        match self
            .blocking("create note", move || store.create(input, now))
            .await
        {
            Ok(note) => self.emit_saved(&note),
            Err(error) => self.ui.error(error),
        }
    }

    async fn save_note(&self, input: covenant_core::notes::NoteSaveInput) {
        let store = Arc::clone(&self.services.notes);
        let now = covenant_store::now_ms();
        match self
            .blocking("save note", move || store.save(input, now))
            .await
        {
            Ok(note) => self.emit_saved(&note),
            Err(error) => self.ui.error(error),
        }
    }

    async fn delete_note(&self, id: String) {
        let store = Arc::clone(&self.services.notes);
        let deleted = id.clone();
        match self
            .blocking("delete note", move || store.delete(&id))
            .await
        {
            Ok(true) => self.ui.notes(NotesEvent::Deleted(deleted)),
            Ok(false) => self.note_not_found(),
            Err(error) => self.ui.error(error),
        }
    }

    async fn toggle_pin(&self, id: String, pinned: bool) {
        let store = Arc::clone(&self.services.notes);
        let now = covenant_store::now_ms();
        let target = id.clone();
        let result = self
            .blocking("pin note", move || {
                // `toggle_pin` flips the flag, so only call it when the stored
                // value differs from the requested one.
                match store.read(&target)? {
                    Some(note) if note.pinned == pinned => Ok(None),
                    Some(_) => store.toggle_pin(&target, now).map(Some),
                    None => Err(covenant_store::StoreError::NoteNotFound(target)),
                }
            })
            .await;
        match result {
            Ok(Some(note)) => self.emit_saved(&note),
            Ok(None) => {
                let store = Arc::clone(&self.services.notes);
                match self.blocking("read note", move || store.read(&id)).await {
                    Ok(Some(note)) => self.emit_saved(&note),
                    Ok(None) => self.note_not_found(),
                    Err(error) => self.ui.error(error),
                }
            }
            Err(error) => self.ui.error(error),
        }
    }

    fn emit_saved(&self, note: &Note) {
        let meta: NoteMeta = to_note_meta(note);
        self.ui.notes(NotesEvent::Saved(Box::new(meta)));
        self.ui.notes(NotesEvent::Loaded(Box::new(note.clone())));
    }

    fn note_not_found(&self) {
        self.ui
            .error(UiError::new("NOTE_NOT_FOUND", "Unknown note id."));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_support::{temp_root, Harness};
    use covenant_core::notes::{NoteCreateInput, NoteSaveInput};
    use covenant_core::protocol::{AppCommand, AppEvent};

    fn harness(name: &str) -> Harness {
        Harness::new(temp_root(name), crate::chat_backend::default_backend())
    }

    fn saved(events: &[AppEvent]) -> Option<NoteMeta> {
        events.iter().find_map(|event| match event {
            AppEvent::Notes(NotesEvent::Saved(meta)) => Some((**meta).clone()),
            _ => None,
        })
    }

    #[tokio::test]
    async fn create_list_and_delete_a_note() {
        let mut harness = harness("notes-crud");
        harness
            .run(AppCommand::Notes(NotesCommand::Create(Box::new(
                NoteCreateInput {
                    title: Some("Port notes".into()),
                    content: Some("Remember the meeting recap.".into()),
                    ..NoteCreateInput::default()
                },
            ))))
            .await;
        let events = harness.events();
        let meta = saved(&events).expect("saved");
        assert_eq!(meta.title, "Port notes");
        let id = meta.id.clone();

        harness.run(AppCommand::Notes(NotesCommand::List)).await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Notes(NotesEvent::Listed(notes)) if notes.len() == 1
        )));

        harness
            .run(AppCommand::Notes(NotesCommand::Load(id.clone())))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Notes(NotesEvent::Loaded(note)) if note.title == "Port notes"
        )));

        harness
            .run(AppCommand::Notes(NotesCommand::Delete(id.clone())))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Notes(NotesEvent::Deleted(deleted)) if *deleted == id
        )));
    }

    #[tokio::test]
    async fn saving_updates_the_title() {
        let mut harness = harness("notes-save");
        harness
            .run(AppCommand::Notes(NotesCommand::Create(Box::new(
                NoteCreateInput {
                    title: Some("Before".into()),
                    ..NoteCreateInput::default()
                },
            ))))
            .await;
        let meta = saved(&harness.events()).expect("saved");

        harness
            .run(AppCommand::Notes(NotesCommand::Save(Box::new(
                NoteSaveInput {
                    id: meta.id,
                    title: Some("After".into()),
                    ..NoteSaveInput::default()
                },
            ))))
            .await;
        let meta = saved(&harness.events()).expect("saved");
        assert_eq!(meta.title, "After");
    }

    #[tokio::test]
    async fn pinning_honours_the_requested_value() {
        let mut harness = harness("notes-pin");
        harness
            .run(AppCommand::Notes(NotesCommand::Create(Box::new(
                NoteCreateInput {
                    title: Some("Pinned".into()),
                    ..NoteCreateInput::default()
                },
            ))))
            .await;
        let meta = saved(&harness.events()).expect("saved");

        harness
            .run(AppCommand::Notes(NotesCommand::TogglePin {
                id: meta.id.clone(),
                pinned: true,
            }))
            .await;
        let meta_after = saved(&harness.events()).expect("saved");
        assert!(meta_after.pinned);

        // Asking for the same value is idempotent.
        harness
            .run(AppCommand::Notes(NotesCommand::TogglePin {
                id: meta.id.clone(),
                pinned: true,
            }))
            .await;
        let meta_after = saved(&harness.events()).expect("saved");
        assert!(meta_after.pinned);
    }

    #[tokio::test]
    async fn unknown_notes_report_not_found() {
        let mut harness = harness("notes-missing");
        harness
            .run(AppCommand::Notes(NotesCommand::Load("missing".into())))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Error(error) if error.code == "NOTE_NOT_FOUND"
        )));
    }

    #[tokio::test]
    async fn meetings_are_not_implemented() {
        let mut harness = harness("notes-meeting");
        harness
            .run(AppCommand::Notes(NotesCommand::StartMeeting {
                title: None,
                capture_system_audio: false,
            }))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Error(error) if error.code == "NOT_IMPLEMENTED"
        )));
    }
}
