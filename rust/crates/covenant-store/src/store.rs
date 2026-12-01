//! The `preprompts.json` document — the port of the Electron `electron-store`.
//!
//! Every key of the document is rewritten on each mutation, like
//! electron-store does: there is no partial file update. The in-memory copy is
//! authoritative until [`DomainStore::reload`] is called.
//!
//! Reads are defensive: the file is parsed as JSON, then each key is
//! deserialized (or normalized through `covenant-core`) independently, so one
//! invalid task cannot discard the rest of the document.

use std::path::{Path, PathBuf};

use covenant_core::chat::{normalize_conversations, ChatConversation};
use covenant_core::preprompt::{normalize_global_instructions, Preprompt};
use covenant_core::tasks::{GamificationState, Task};
use covenant_core::workflow::Workflow;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::atomic::{self, ReadStatus};
use crate::paths::StorePaths;
use crate::StoreError;

/// Conversations kept in the document (same cap as `covenant-core`).
pub use covenant_core::chat::MAX_CONVERSATIONS;

/// The whole `preprompts.json` document.
///
/// `uiSurfaces` is kept opaque: its shape belongs to the generative-UI crate and
/// changes with the model contract, so the store only round-trips it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StoreDocument {
    /// Task list.
    pub tasks: Vec<Task>,
    /// XP, level and streak.
    pub gamification: GamificationState,
    /// Saved chat conversations (newest first, max [`MAX_CONVERSATIONS`]).
    pub conversations: Vec<ChatConversation>,
    /// Saved workflows.
    pub workflows: Vec<Workflow>,
    /// Saved preprompts.
    pub preprompts: Vec<Preprompt>,
    /// Global system instructions prepended to every chat.
    pub global_instructions: String,
    /// Persisted generative-UI surfaces, if the feature wrote any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_surfaces: Option<Value>,
}

impl StoreDocument {
    /// Rebuilds a document from raw JSON, dropping invalid entries per key.
    pub fn from_value(raw: &Value, now: i64) -> Self {
        let object = raw.as_object();
        let field = |key: &str| object.and_then(|map| map.get(key));

        let tasks = field("tasks")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| serde_json::from_value::<Task>(item.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();

        let gamification = field("gamification")
            .and_then(|value| serde_json::from_value::<GamificationState>(value.clone()).ok())
            .unwrap_or_default();

        let conversations = normalize_conversations(field("conversations"), now);

        let workflows = field("workflows")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| serde_json::from_value::<Workflow>(item.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();

        let preprompts = field("preprompts")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| serde_json::from_value::<Preprompt>(item.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();

        let global_instructions = field("globalInstructions")
            .and_then(Value::as_str)
            .map(normalize_global_instructions)
            .unwrap_or_default();

        let ui_surfaces = field("uiSurfaces").cloned();

        Self {
            tasks,
            gamification,
            conversations,
            workflows,
            preprompts,
            global_instructions,
            ui_surfaces,
        }
    }
}

/// Typed access to `preprompts.json`.
pub struct DomainStore {
    path: PathBuf,
    state: Mutex<Option<StoreDocument>>,
}

impl DomainStore {
    /// Store at `<userData>/preprompts.json`.
    pub fn new(paths: &StorePaths) -> Self {
        Self::from_path(paths.preprompts_file())
    }

    /// Store at an explicit path.
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            state: Mutex::new(None),
        }
    }

    /// Backing file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Drops the in-memory copy and re-reads the file.
    pub fn reload(&self) -> Result<StoreDocument, StoreError> {
        let mut state = self.state.lock();
        let document = self.load()?;
        *state = Some(document.clone());
        Ok(document)
    }

    /// Full document (cloned; the in-memory copy is loaded once).
    pub fn document(&self) -> Result<StoreDocument, StoreError> {
        let mut state = self.state.lock();
        if let Some(document) = state.as_ref() {
            return Ok(document.clone());
        }
        let document = self.load()?;
        *state = Some(document.clone());
        Ok(document)
    }

    /// Task list.
    pub fn tasks(&self) -> Result<Vec<Task>, StoreError> {
        Ok(self.document()?.tasks)
    }

    /// Replaces the task list.
    pub fn set_tasks(&self, tasks: Vec<Task>) -> Result<(), StoreError> {
        self.update(move |document| {
            document.tasks = tasks;
        })
    }

    /// Gamification state.
    pub fn gamification(&self) -> Result<GamificationState, StoreError> {
        Ok(self.document()?.gamification)
    }

    /// Replaces the gamification state.
    pub fn set_gamification(&self, state: GamificationState) -> Result<(), StoreError> {
        self.update(move |document| {
            document.gamification = state;
        })
    }

    /// Conversations, newest first (max [`MAX_CONVERSATIONS`]).
    pub fn conversations(&self) -> Result<Vec<ChatConversation>, StoreError> {
        Ok(self.document()?.conversations)
    }

    /// Inserts or replaces a conversation, then keeps the newest 20.
    pub fn upsert_conversation(
        &self,
        conversation: ChatConversation,
    ) -> Result<Vec<ChatConversation>, StoreError> {
        self.update(move |document| {
            let id = conversation.id.clone();
            document.conversations.retain(|existing| existing.id != id);
            document.conversations.push(conversation);
            sort_conversations(&mut document.conversations);
            document.conversations.truncate(MAX_CONVERSATIONS);
            document.conversations.clone()
        })
    }

    /// Removes a conversation; returns whether it existed.
    pub fn delete_conversation(&self, id: &str) -> Result<bool, StoreError> {
        self.update(|document| {
            let before = document.conversations.len();
            document.conversations.retain(|existing| existing.id != id);
            document.conversations.len() != before
        })
    }

    /// Workflows in stored order.
    pub fn workflows(&self) -> Result<Vec<Workflow>, StoreError> {
        Ok(self.document()?.workflows)
    }

    /// Replaces the workflow list.
    pub fn set_workflows(&self, workflows: Vec<Workflow>) -> Result<(), StoreError> {
        self.update(move |document| {
            document.workflows = workflows;
        })
    }

    /// Inserts or replaces a workflow.
    pub fn upsert_workflow(&self, workflow: Workflow) -> Result<Vec<Workflow>, StoreError> {
        self.update(move |document| {
            let id = workflow.id.clone();
            document.workflows.retain(|existing| existing.id != id);
            document.workflows.push(workflow);
            document.workflows.clone()
        })
    }

    /// Removes a workflow; returns whether it existed.
    pub fn delete_workflow(&self, id: &str) -> Result<bool, StoreError> {
        self.update(|document| {
            let before = document.workflows.len();
            document.workflows.retain(|existing| existing.id != id);
            document.workflows.len() != before
        })
    }

    /// Preprompts in stored order.
    pub fn preprompts(&self) -> Result<Vec<Preprompt>, StoreError> {
        Ok(self.document()?.preprompts)
    }

    /// Replaces the preprompt list.
    pub fn set_preprompts(&self, preprompts: Vec<Preprompt>) -> Result<(), StoreError> {
        self.update(move |document| {
            document.preprompts = preprompts;
        })
    }

    /// Inserts or replaces a preprompt.
    pub fn upsert_preprompt(&self, preprompt: Preprompt) -> Result<Vec<Preprompt>, StoreError> {
        self.update(move |document| {
            let id = preprompt.id.clone();
            document.preprompts.retain(|existing| existing.id != id);
            document.preprompts.push(preprompt);
            document.preprompts.clone()
        })
    }

    /// Removes a preprompt; returns whether it existed.
    pub fn delete_preprompt(&self, id: &str) -> Result<bool, StoreError> {
        self.update(|document| {
            let before = document.preprompts.len();
            document.preprompts.retain(|existing| existing.id != id);
            document.preprompts.len() != before
        })
    }

    /// Global instructions (trimmed).
    pub fn global_instructions(&self) -> Result<String, StoreError> {
        Ok(self.document()?.global_instructions)
    }

    /// Stores global instructions after trimming; returns the stored value.
    pub fn set_global_instructions(&self, instructions: &str) -> Result<String, StoreError> {
        let normalized = normalize_global_instructions(instructions);
        self.update(|document| {
            document.global_instructions = normalized.clone();
            normalized.clone()
        })
    }

    /// Persisted generative-UI surfaces, if any.
    pub fn ui_surfaces(&self) -> Result<Option<Value>, StoreError> {
        Ok(self.document()?.ui_surfaces)
    }

    /// Persists or clears the generative-UI surfaces blob.
    pub fn set_ui_surfaces(&self, value: Option<Value>) -> Result<(), StoreError> {
        self.update(move |document| {
            document.ui_surfaces = value;
        })
    }

    fn load(&self) -> Result<StoreDocument, StoreError> {
        let outcome = atomic::read_json_tolerant::<Value>(&self.path)?;
        if outcome.status == ReadStatus::Recovered {
            tracing::warn!(
                path = %self.path.display(),
                "store document was corrupt; starting from defaults"
            );
        }
        Ok(StoreDocument::from_value(&outcome.value, crate::now_ms()))
    }

    /// Read-modify-write under one lock; the cache only advances once the write
    /// succeeded.
    fn update<F, R>(&self, change: F) -> Result<R, StoreError>
    where
        F: FnOnce(&mut StoreDocument) -> R,
    {
        let mut guard = self.state.lock();
        let mut document = match guard.as_ref() {
            Some(document) => document.clone(),
            None => self.load()?,
        };
        let result = change(&mut document);
        atomic::write_json_atomic(&self.path, &document)?;
        *guard = Some(document);
        Ok(result)
    }
}

fn sort_conversations(conversations: &mut [ChatConversation]) {
    conversations.sort_by_key(|conversation| std::cmp::Reverse(conversation.updated_at));
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::chat::{ChatMessage, ChatRole};
    use covenant_core::tasks::TaskTier;
    use covenant_core::workflow::WorkflowLanguage;
    use serde_json::json;

    fn conversation(id: &str, updated_at: i64) -> ChatConversation {
        ChatConversation {
            id: id.to_string(),
            title: format!("Conversation {id}"),
            created_at: updated_at - 1,
            updated_at,
            messages: vec![ChatMessage {
                id: format!("{id}-m1"),
                role: ChatRole::User,
                content: "hello".to_string(),
                created_at: updated_at,
                reasoning: None,
                reasoning_title: None,
                steps: None,
                usage: None,
                model: None,
                sources: None,
                stopped: None,
                images: None,
                parts: None,
            }],
            system_prompt: None,
            terminal_session_id: None,
        }
    }

    fn task(id: &str) -> Task {
        Task {
            id: id.to_string(),
            title: format!("Task {id}"),
            done: false,
            created_at: 1,
            evaluating: None,
            tier: Some(TaskTier::Easy),
            xp_reward: Some(50),
            estimated_minutes: Some(10),
            category_tag: None,
            action_type: None,
            rationale: None,
        }
    }

    #[test]
    fn missing_document_has_defaults() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = DomainStore::from_path(temp.path().join("preprompts.json"));
        let document = store.document().expect("document");
        assert!(document.tasks.is_empty());
        assert_eq!(document.gamification, GamificationState::initial());
        assert!(document.conversations.is_empty());
        assert_eq!(document.global_instructions, "");
        assert!(document.ui_surfaces.is_none());
    }

    #[test]
    fn tasks_and_gamification_round_trip() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("preprompts.json");
        let store = DomainStore::from_path(path.clone());
        store
            .set_tasks(vec![task("t1"), task("t2")])
            .expect("tasks");
        let state = GamificationState {
            current_level: 4,
            current_xp: 120,
            ..GamificationState::initial()
        };
        store.set_gamification(state.clone()).expect("gamification");

        let reloaded = DomainStore::from_path(path.clone());
        assert_eq!(
            reloaded.tasks().expect("tasks"),
            vec![task("t1"), task("t2")]
        );
        assert_eq!(reloaded.gamification().expect("gamification"), state);

        let raw: Value = atomic::read_json(&path).expect("read").expect("file");
        assert_eq!(raw["tasks"][0]["title"], "Task t1");
        assert_eq!(raw["gamification"]["currentXP"], 120);
    }

    #[test]
    fn conversations_are_capped_and_sorted() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = DomainStore::from_path(temp.path().join("preprompts.json"));

        for index in 0..25 {
            store
                .upsert_conversation(conversation(&format!("c{index}"), 1_000 + index))
                .expect("upsert");
        }

        let conversations = store.conversations().expect("conversations");
        assert_eq!(conversations.len(), MAX_CONVERSATIONS);
        assert_eq!(conversations[0].id, "c24");
        assert_eq!(conversations[19].id, "c5");
        assert!(conversations
            .windows(2)
            .all(|pair| pair[0].updated_at >= pair[1].updated_at));
    }

    #[test]
    fn conversation_upsert_replaces_and_delete_reports() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = DomainStore::from_path(temp.path().join("preprompts.json"));
        store
            .upsert_conversation(conversation("c1", 10))
            .expect("insert");
        let mut edited = conversation("c1", 20);
        edited.title = "Edited".to_string();
        store.upsert_conversation(edited).expect("replace");

        let conversations = store.conversations().expect("conversations");
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].title, "Edited");

        assert!(store.delete_conversation("c1").expect("delete"));
        assert!(!store.delete_conversation("c1").expect("delete again"));
        assert!(store.conversations().expect("conversations").is_empty());
    }

    #[test]
    fn workflows_preprompts_and_instructions_round_trip() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("preprompts.json");
        let store = DomainStore::from_path(path.clone());

        let workflow = Workflow {
            id: "w1".to_string(),
            title: "Build".to_string(),
            language: WorkflowLanguage::Shell,
            custom_command: None,
            content: "cargo build".to_string(),
        };
        store.upsert_workflow(workflow.clone()).expect("workflow");
        let preprompt = Preprompt {
            id: "p1".to_string(),
            title: "Shorter".to_string(),
            content: "Be brief.".to_string(),
        };
        store
            .upsert_preprompt(preprompt.clone())
            .expect("preprompt");
        assert_eq!(
            store
                .set_global_instructions("  Always test.  ")
                .expect("instructions"),
            "Always test."
        );
        store
            .set_ui_surfaces(Some(json!({ "surface": 1 })))
            .expect("ui");

        let reloaded = DomainStore::from_path(path.clone());
        assert_eq!(reloaded.workflows().expect("workflows"), vec![workflow]);
        assert_eq!(reloaded.preprompts().expect("preprompts"), vec![preprompt]);
        assert_eq!(
            reloaded.global_instructions().expect("instructions"),
            "Always test."
        );
        assert_eq!(
            reloaded.ui_surfaces().expect("ui"),
            Some(json!({ "surface": 1 }))
        );

        assert!(reloaded.delete_workflow("w1").expect("delete workflow"));
        assert!(reloaded.delete_preprompt("p1").expect("delete preprompt"));
        reloaded.set_ui_surfaces(None).expect("clear ui");
        let reloaded = DomainStore::from_path(path.clone())
            .reload()
            .expect("reload");
        assert!(reloaded.workflows.is_empty());
        assert!(reloaded.preprompts.is_empty());
        assert!(reloaded.ui_surfaces.is_none());
    }

    #[test]
    fn invalid_entries_are_dropped_per_key() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("preprompts.json");
        atomic::write_json_atomic(
            &path,
            &json!({
                "tasks": [ { "id": "ok", "title": "Fine", "done": false, "createdAt": 1 }, { "title": "no id" } ],
                "workflows": [ { "id": "w", "title": "x", "language": "nope", "content": "" } ],
                "globalInstructions": 42,
                "unknownKey": true
            }),
        )
        .expect("seed");

        let document = DomainStore::from_path(path.clone())
            .document()
            .expect("document");
        assert_eq!(document.tasks.len(), 1);
        assert_eq!(document.tasks[0].id, "ok");
        assert!(document.workflows.is_empty());
        assert_eq!(document.global_instructions, "");
    }

    #[test]
    fn corrupt_document_is_backed_up() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("preprompts.json");
        std::fs::write(&path, b"{ broken").expect("seed");

        let document = DomainStore::from_path(path.clone())
            .document()
            .expect("document");
        assert!(document.tasks.is_empty());
        assert!(atomic::backup_path(&path).is_file());
    }
}
