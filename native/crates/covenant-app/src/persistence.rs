//! Adapter between the app reducer and `covenant-store`.
//!
//! Every operation degrades gracefully: a missing/corrupt store is logged and
//! the app keeps working in memory. No filesystem access happens on the UI
//! thread for large payloads; note/paste reads are small and synchronous, while
//! chat streaming stays async.

use std::path::PathBuf;

use covenant_core::chat::ChatConversation;
use covenant_core::config::AppConfig;
use covenant_core::notes::{NoteCreateInput, NoteSaveInput};
use covenant_core::tasks::{GamificationState, Task};
use covenant_core::tasks::ClearCompletedResult;
use covenant_core::notes::NoteMeta;
use covenant_core::paste::PasteItemMeta;
use covenant_store::{AppStore, ConfigStore, DataPaths, NoteStore, PasteStore};

pub struct Persistence {
    paths: DataPaths,
    config: ConfigStore,
    app: Option<AppStore>,
    notes: NoteStore,
    paste: Option<PasteStore>,
}

impl Persistence {
    pub fn open(root: PathBuf) -> (Self, AppConfig) {
        let paths = DataPaths::new(root);
        let config_store = ConfigStore::from_paths(&paths);
        let config = match config_store.load() {
            Ok(config) => config,
            Err(error) => {
                tracing::warn!(%error, "config load failed; using defaults");
                AppConfig::default()
            }
        };
        let app = AppStore::from_paths(&paths)
            .map_err(|error| tracing::warn!(%error, "store load failed"))
            .ok();
        let notes = NoteStore::new(paths.clone());
        let paste = PasteStore::open(paths.clone())
            .map_err(|error| tracing::warn!(%error, "paste store unavailable"))
            .ok();
        (
            Self {
                paths,
                config: config_store,
                app,
                notes,
                paste,
            },
            config,
        )
    }

    pub fn paths(&self) -> &DataPaths {
        &self.paths
    }

    pub fn save_config(&self, config: &AppConfig) {
        if let Err(error) = self.config.save(config) {
            tracing::warn!(%error, "config save failed");
        }
    }

    // -- conversations -----------------------------------------------------

    pub fn conversations(&self) -> Vec<ChatConversation> {
        self.app
            .as_ref()
            .map(|store| store.conversations())
            .unwrap_or_default()
    }

    pub fn save_conversation(&mut self, conversation: &ChatConversation) {
        let Some(store) = self.app.as_mut() else {
            return;
        };
        let Ok(value) = serde_json::to_value(conversation) else {
            return;
        };
        if let Err(error) = store.save_conversation(&value, crate::state::now_ms()) {
            tracing::warn!(%error, "conversation save failed");
        }
    }

    pub fn delete_conversation(&mut self, id: &str) {
        if let Some(store) = self.app.as_mut() {
            if let Err(error) = store.delete_conversation(id) {
                tracing::warn!(%error, "conversation delete failed");
            }
        }
    }

    // -- tasks -------------------------------------------------------------

    pub fn tasks(&self) -> Vec<Task> {
        self.app
            .as_ref()
            .map(|store| store.tasks().to_vec())
            .unwrap_or_default()
    }

    pub fn gamification(&self) -> GamificationState {
        self.app
            .as_ref()
            .map(AppStore::gamification)
            .unwrap_or_default()
    }

    pub fn add_task(&mut self, title: &str, now_ms: i64) -> Option<Task> {
        let store = self.app.as_mut()?;
        match store.add_task(title, false, now_ms) {
            Ok(task) => Some(task),
            Err(error) => {
                tracing::warn!(%error, "task add failed");
                None
            }
        }
    }

    pub fn toggle_task(&mut self, id: &str) -> Vec<Task> {
        let Some(store) = self.app.as_mut() else {
            return Vec::new();
        };
        store.toggle_task(id).unwrap_or_else(|error| {
            tracing::warn!(%error, "task toggle failed");
            Vec::new()
        })
    }

    pub fn delete_task(&mut self, id: &str) -> Vec<Task> {
        let Some(store) = self.app.as_mut() else {
            return Vec::new();
        };
        store.delete_task(id).unwrap_or_else(|error| {
            tracing::warn!(%error, "task delete failed");
            Vec::new()
        })
    }

    pub fn clear_completed(&mut self) -> Option<ClearCompletedResult> {
        let store = self.app.as_mut()?;
        match store.clear_completed() {
            Ok(result) => Some(result),
            Err(error) => {
                tracing::warn!(%error, "clear completed failed");
                None
            }
        }
    }

    // -- notes -------------------------------------------------------------

    pub fn note_metas(&self) -> Vec<NoteMeta> {
        self.notes.list_metas().unwrap_or_else(|error| {
            tracing::warn!(%error, "notes index load failed");
            Vec::new()
        })
    }

    pub fn read_note(&self, id: &str) -> Option<covenant_core::notes::Note> {
        match self.notes.read(id) {
            Ok(note) => note,
            Err(error) => {
                tracing::warn!(%error, "note read failed");
                None
            }
        }
    }

    pub fn create_note(&self) -> Option<covenant_core::notes::Note> {
        match self.notes.create(&NoteCreateInput::default()) {
            Ok(note) => Some(note),
            Err(error) => {
                tracing::warn!(%error, "note create failed");
                None
            }
        }
    }

    pub fn save_note(&self, id: &str, title: &str, content: &str) -> Option<covenant_core::notes::Note> {
        let input = NoteSaveInput {
            id: id.to_string(),
            title: Some(title.to_string()),
            content: Some(content.to_string()),
            pinned: None,
            tags: None,
        };
        match self.notes.save(&input) {
            Ok(note) => note,
            Err(error) => {
                tracing::warn!(%error, "note save failed");
                None
            }
        }
    }

    pub fn delete_note(&self, id: &str) -> Vec<NoteMeta> {
        self.notes.delete(id).unwrap_or_else(|error| {
            tracing::warn!(%error, "note delete failed");
            Vec::new()
        })
    }

    // -- clipboard ---------------------------------------------------------

    pub fn paste_items(&self) -> Vec<PasteItemMeta> {
        self.paste
            .as_ref()
            .map(PasteStore::list)
            .unwrap_or_default()
    }

    pub fn paste_detail(&self, id: &str) -> Option<covenant_core::paste::PasteItemDetail> {
        let store = self.paste.as_ref()?;
        match store.detail(id) {
            Ok(detail) => detail,
            Err(error) => {
                tracing::warn!(%error, "paste detail failed");
                None
            }
        }
    }
}
