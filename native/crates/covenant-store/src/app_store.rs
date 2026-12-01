//! The app domain store (`store.json`, the port of the Electron
//! `electron-store` named `preprompts`).
//!
//! One pretty JSON document holds every non-config domain collection:
//! preprompts and global instructions, workflows, chat conversations, tasks and
//! gamification, the legacy note index, Covenant Code projects/connections and
//! the legacy usage ledger. Keys and defaults match `src/main/store/appStore.ts`
//! so an existing `preprompts.json` can be imported unchanged.
//!
//! Per-domain mutation helpers validate input with `covenant-core`, persist the
//! document and return the updated collection.

use std::path::{Path, PathBuf};

use covenant_core::chat::{normalize_conversations, ChatConversation};
use covenant_core::code::{normalize_code_project, CodeProject};
use covenant_core::notes::{sort_note_metas, NoteMeta};
use covenant_core::preprompt::{
    delete_preprompt, normalize_global_instructions, save_preprompt, Preprompt, PrepromptInput,
};
use covenant_core::tasks::{
    apply_completion, apply_task_evaluation as apply_evaluation_to_task,
    evaluate_task_heuristically, recompute_gamification, today_local_date, yesterday_local_date,
    ClearCompletedResult, GamificationState, Task, TaskActionType, TaskCategory, TaskEvaluation,
    TaskTier,
};
use covenant_core::workflow::{delete_workflow, save_workflow, Workflow, WorkflowInput};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::json::{now_ms, read_value, write_json, StoreError};
use crate::note_store::normalize_note_meta;
use crate::paths::DataPaths;
use crate::usage_ledger::{normalize_usage_entry, AiUsageEntry};

/// Maximum number of Covenant Code projects kept in the store.
pub const MAX_CODE_PROJECTS: usize = 50;
/// Maximum number of Covenant Code connections kept in the store.
pub const MAX_CODE_CONNECTIONS: usize = 50;
/// Sentinel id of the local Covenant Code connection.
pub const LOCAL_CONNECTION_ID: &str = "local";

/// Kind of Covenant Code connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeConnectionKind {
    /// OpenCode runs on this machine.
    #[default]
    Local,
    /// OpenCode runs on a remote host reached over SSH.
    Ssh,
}

impl CodeConnectionKind {
    /// Persisted id (`local` / `ssh`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Ssh => "ssh",
        }
    }

    /// Parses a persisted id; unknown values are `None`.
    pub fn parse(value: Option<&str>) -> Option<Self> {
        match value {
            Some("local") => Some(Self::Local),
            Some("ssh") => Some(Self::Ssh),
            _ => None,
        }
    }
}

/// SSH authentication method (secrets themselves live encrypted elsewhere).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeSshAuthMethod {
    /// Password stored in `code/ssh.enc`.
    Password,
    /// Private key referenced by path.
    Key,
    /// Delegate to a running SSH agent.
    Agent,
}

impl CodeSshAuthMethod {
    /// Parses a persisted id; unknown values are `None`.
    pub fn parse(value: Option<&str>) -> Option<Self> {
        match value {
            Some("password") => Some(Self::Password),
            Some("key") => Some(Self::Key),
            Some("agent") => Some(Self::Agent),
            _ => None,
        }
    }

    /// Persisted id (`password` / `key` / `agent`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Key => "key",
            Self::Agent => "agent",
        }
    }
}

/// A Covenant Code connection descriptor (never contains secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeConnection {
    /// Stable connection id.
    pub id: String,
    /// Local or SSH.
    pub kind: CodeConnectionKind,
    /// Display name.
    pub name: String,
    /// SSH host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// SSH port (defaults to 22 in the network layer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// SSH username.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// SSH authentication method.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<CodeSshAuthMethod>,
    /// Private key path for [`CodeSshAuthMethod::Key`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key_path: Option<String>,
    /// Trusted host-key fingerprint (TOFU).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key_fingerprint: Option<String>,
    /// Creation timestamp in epoch milliseconds.
    pub created_at: i64,
}

impl CodeConnection {
    /// The default local connection (`This computer`).
    pub fn local() -> Self {
        Self {
            id: LOCAL_CONNECTION_ID.into(),
            kind: CodeConnectionKind::Local,
            name: "This computer".into(),
            host: None,
            port: None,
            username: None,
            auth_method: None,
            private_key_path: None,
            host_key_fingerprint: None,
            created_at: 0,
        }
    }
}

impl Default for CodeConnection {
    fn default() -> Self {
        Self::local()
    }
}

/// Complete app-store document (`store.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppStoreDoc {
    /// Selectable system prompts / `@mentions`.
    pub preprompts: Vec<Preprompt>,
    /// Instructions appended to every chat and recap call.
    pub global_instructions: String,
    /// Saved workflows.
    pub workflows: Vec<Workflow>,
    /// Chat conversations (max [`covenant_core::chat::MAX_CONVERSATIONS`]).
    pub conversations: Vec<ChatConversation>,
    /// Task list.
    pub tasks: Vec<Task>,
    /// XP, level and streak state.
    pub gamification: GamificationState,
    /// Legacy note metadata; authoritative index lives in `notes-index.json`.
    pub notes: Vec<NoteMeta>,
    /// Covenant Code projects.
    pub code_projects: Vec<CodeProject>,
    /// Covenant Code connections.
    pub code_connections: Vec<CodeConnection>,
    /// Active Covenant Code connection id.
    pub code_active_connection_id: String,
    /// Legacy usage entries; authoritative ledger lives in `ai-usage.json`.
    pub ai_usage_entries: Vec<AiUsageEntry>,
}

impl Default for AppStoreDoc {
    fn default() -> Self {
        Self {
            preprompts: Vec::new(),
            global_instructions: String::new(),
            workflows: Vec::new(),
            conversations: Vec::new(),
            tasks: Vec::new(),
            gamification: GamificationState::initial(),
            notes: Vec::new(),
            code_projects: Vec::new(),
            code_connections: Vec::new(),
            code_active_connection_id: LOCAL_CONNECTION_ID.into(),
            ai_usage_entries: Vec::new(),
        }
    }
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

fn finite_u64(value: Option<&Value>) -> Option<u64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite() && *number >= 0.0)
        .map(|number| number as u64)
}

fn normalize_gamification(raw: Option<&Value>) -> GamificationState {
    let Some(object) = raw.and_then(Value::as_object) else {
        return GamificationState::initial();
    };
    let state = GamificationState {
        current_level: finite_i64(object.get("currentLevel")).unwrap_or(1),
        current_xp: finite_i64(object.get("currentXP")).unwrap_or(0),
        total_lifetime_xp: finite_i64(object.get("totalLifetimeXP")).unwrap_or(0),
        streak_days: finite_i64(object.get("streakDays")).unwrap_or(0),
        last_active_date: string_field(object, "lastActiveDate").map(str::to_string),
    };
    recompute_gamification(&state)
}

fn normalize_task(raw: &Value) -> Option<Task> {
    let object = raw.as_object()?;
    let id = string_field(object, "id")?.trim();
    if id.is_empty() {
        return None;
    }
    let title = string_field(object, "title")
        .unwrap_or_default()
        .to_string();
    Some(Task {
        id: id.to_string(),
        title,
        done: matches!(object.get("done"), Some(Value::Bool(true))),
        created_at: finite_i64(object.get("createdAt"))?,
        evaluating: object.get("evaluating").and_then(Value::as_bool),
        tier: string_field(object, "tier")
            .filter(|value| !value.trim().is_empty())
            .map(|value| TaskTier::parse(Some(value))),
        xp_reward: finite_i64(object.get("xpReward")),
        estimated_minutes: finite_i64(object.get("estimatedMinutes")),
        category_tag: string_field(object, "categoryTag")
            .filter(|value| !value.trim().is_empty())
            .map(|value| TaskCategory::parse(Some(value))),
        action_type: string_field(object, "actionType")
            .filter(|value| !value.trim().is_empty())
            .map(|value| TaskActionType::parse(Some(value))),
        rationale: string_field(object, "rationale").map(str::to_string),
    })
}

fn normalize_code_connection(raw: &Value, now: i64) -> Option<CodeConnection> {
    let object = raw.as_object()?;
    let id = string_field(object, "id")?.trim();
    if id.is_empty() {
        return None;
    }
    let kind = CodeConnectionKind::parse(string_field(object, "kind"))?;
    let name = string_field(object, "name")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if kind == CodeConnectionKind::Local {
                "This computer".into()
            } else {
                id.to_string()
            }
        });
    let port = finite_u64(object.get("port"))
        .filter(|port| (1..=u16::MAX as u64).contains(port))
        .map(|port| port as u16);
    Some(CodeConnection {
        id: id.to_string(),
        kind,
        name,
        host: string_field(object, "host")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        port,
        username: string_field(object, "username")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        auth_method: CodeSshAuthMethod::parse(string_field(object, "authMethod")),
        private_key_path: string_field(object, "privateKeyPath")
            .map(str::to_string)
            .filter(|value| !value.trim().is_empty()),
        host_key_fingerprint: string_field(object, "hostKeyFingerprint")
            .map(str::to_string)
            .filter(|value| !value.trim().is_empty()),
        created_at: finite_i64(object.get("createdAt")).unwrap_or(now),
    })
}

impl AppStoreDoc {
    /// Leniently normalizes an untrusted document (missing/corrupt fields are
    /// repaired, invalid records dropped).
    pub fn from_value(raw: &Value, now_ms: i64) -> Self {
        let Some(object) = raw.as_object() else {
            return Self::default();
        };

        let preprompts = object
            .get("preprompts")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| serde_json::from_value::<Preprompt>(item.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();

        let workflows = object
            .get("workflows")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| serde_json::from_value::<Workflow>(item.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();

        // `normalize_conversations` treats non-objects as empty conversations,
        // so filter those first to avoid inventing "New chat" rows.
        let conversations_payload =
            object
                .get("conversations")
                .and_then(Value::as_array)
                .map(|items| {
                    Value::Array(
                        items
                            .iter()
                            .filter(|item| item.is_object())
                            .cloned()
                            .collect(),
                    )
                });
        let conversations = normalize_conversations(conversations_payload.as_ref(), now_ms);

        let tasks = object
            .get("tasks")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(normalize_task).collect())
            .unwrap_or_default();

        let mut notes: Vec<NoteMeta> = object
            .get("notes")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(normalize_note_meta).collect())
            .unwrap_or_default();
        sort_note_metas(&mut notes);

        let mut code_projects: Vec<CodeProject> = object
            .get("codeProjects")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| normalize_code_project(item, now_ms))
                    .collect()
            })
            .unwrap_or_default();
        code_projects.truncate(MAX_CODE_PROJECTS);

        let mut code_connections: Vec<CodeConnection> = object
            .get("codeConnections")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| normalize_code_connection(item, now_ms))
                    .collect()
            })
            .unwrap_or_default();
        code_connections.truncate(MAX_CODE_CONNECTIONS);

        let code_active_connection_id = string_field(object, "codeActiveConnectionId")
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(LOCAL_CONNECTION_ID)
            .to_string();

        let ai_usage_entries = object
            .get("aiUsageEntries")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(normalize_usage_entry).collect())
            .unwrap_or_default();

        Self {
            preprompts,
            global_instructions: string_field(object, "globalInstructions")
                .unwrap_or_default()
                .to_string(),
            workflows,
            conversations,
            tasks,
            gamification: normalize_gamification(object.get("gamification")),
            notes,
            code_projects,
            code_connections,
            code_active_connection_id,
            ai_usage_entries,
        }
    }
}

/// Loaded `store.json` with mutation helpers that persist after every change.
#[derive(Debug, Clone, PartialEq)]
pub struct AppStore {
    path: PathBuf,
    doc: AppStoreDoc,
}

impl AppStore {
    /// Loads `path`, normalizing partial or legacy documents.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        Self::load_at(path, now_ms())
    }

    /// Loads `path` with an injected clock (deterministic tests).
    pub fn load_at(path: impl Into<PathBuf>, now_ms: i64) -> Result<Self, StoreError> {
        let path = path.into();
        let value = read_value(&path)?;
        let doc = value
            .as_ref()
            .map(|value| AppStoreDoc::from_value(value, now_ms))
            .unwrap_or_default();
        Ok(Self { path, doc })
    }

    /// Loads the standard `store.json` under `paths`.
    pub fn from_paths(paths: &DataPaths) -> Result<Self, StoreError> {
        Self::load_at(paths.app_store_file(), now_ms())
    }

    /// Loads the standard `store.json` with an injected clock.
    pub fn from_paths_at(paths: &DataPaths, now_ms: i64) -> Result<Self, StoreError> {
        Self::load_at(paths.app_store_file(), now_ms)
    }

    /// The `store.json` path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read-only access to the whole document.
    pub fn doc(&self) -> &AppStoreDoc {
        &self.doc
    }

    /// Replaces the whole document (normalized) and persists it.
    pub fn replace_doc(&mut self, doc: AppStoreDoc) -> Result<(), StoreError> {
        self.doc = doc;
        self.save()
    }

    /// Persists the document as pretty JSON (with a `.bak` snapshot).
    pub fn save(&self) -> Result<(), StoreError> {
        write_json(&self.path, &self.doc)
    }

    /// Re-reads the file from disk.
    pub fn reload(&mut self, now_ms: i64) -> Result<(), StoreError> {
        *self = Self::load_at(self.path.clone(), now_ms)?;
        Ok(())
    }

    // -- Preprompts ---------------------------------------------------------

    /// Returns every preprompt in stored order.
    pub fn preprompts(&self) -> &[Preprompt] {
        &self.doc.preprompts
    }

    /// Creates or updates a preprompt (trimmed fields, UUID for new rows).
    pub fn save_preprompt(&mut self, input: &PrepromptInput) -> Result<Vec<Preprompt>, StoreError> {
        let next = save_preprompt(&self.doc.preprompts, input, Uuid::new_v4().to_string())
            .map_err(|error| StoreError::Validation(error.to_string()))?;
        self.doc.preprompts = next;
        self.save()?;
        Ok(self.doc.preprompts.clone())
    }

    /// Deletes a preprompt; unknown ids are a no-op.
    pub fn delete_preprompt(&mut self, id: &str) -> Result<Vec<Preprompt>, StoreError> {
        self.doc.preprompts = delete_preprompt(&self.doc.preprompts, id);
        self.save()?;
        Ok(self.doc.preprompts.clone())
    }

    /// The stored global instructions string.
    pub fn global_instructions(&self) -> &str {
        &self.doc.global_instructions
    }

    /// Trims, stores and returns the global instructions.
    pub fn set_global_instructions(&mut self, value: &str) -> Result<String, StoreError> {
        let normalized = normalize_global_instructions(value);
        self.doc.global_instructions.clone_from(&normalized);
        self.save()?;
        Ok(normalized)
    }

    // -- Workflows ----------------------------------------------------------

    /// Returns every workflow in stored order.
    pub fn workflows(&self) -> &[Workflow] {
        &self.doc.workflows
    }

    /// Creates or updates a workflow after core validation.
    pub fn save_workflow(&mut self, input: &WorkflowInput) -> Result<Vec<Workflow>, StoreError> {
        let next = save_workflow(&self.doc.workflows, input, Uuid::new_v4().to_string())
            .map_err(|error| StoreError::Validation(error.to_string()))?;
        self.doc.workflows = next;
        self.save()?;
        Ok(self.doc.workflows.clone())
    }

    /// Deletes a workflow; unknown ids are a no-op.
    pub fn delete_workflow(&mut self, id: &str) -> Result<Vec<Workflow>, StoreError> {
        self.doc.workflows = delete_workflow(&self.doc.workflows, id);
        self.save()?;
        Ok(self.doc.workflows.clone())
    }

    // -- Conversations ------------------------------------------------------

    /// Conversations sorted by `updatedAt` descending.
    pub fn conversations(&self) -> Vec<ChatConversation> {
        let mut conversations = self.doc.conversations.clone();
        conversations.sort_by_key(|conversation| std::cmp::Reverse(conversation.updated_at));
        conversations
    }

    /// Normalizes a renderer payload, upserts it, sorts newest first and caps
    /// the list at [`covenant_core::chat::MAX_CONVERSATIONS`].
    pub fn save_conversation(
        &mut self,
        payload: &Value,
        now_ms: i64,
    ) -> Result<Vec<ChatConversation>, StoreError> {
        let normalized = covenant_core::chat::normalize_conversation(payload, now_ms);
        let mut conversations: Vec<ChatConversation> = self
            .doc
            .conversations
            .iter()
            .filter(|conversation| conversation.id != normalized.id)
            .cloned()
            .collect();
        conversations.push(normalized);
        conversations.sort_by_key(|conversation| std::cmp::Reverse(conversation.updated_at));
        conversations.truncate(covenant_core::chat::MAX_CONVERSATIONS);
        self.doc.conversations = conversations;
        self.save()?;
        Ok(self.doc.conversations.clone())
    }

    /// Deletes a conversation; unknown ids are a no-op.
    pub fn delete_conversation(&mut self, id: &str) -> Result<Vec<ChatConversation>, StoreError> {
        let normalized = id.trim();
        self.doc
            .conversations
            .retain(|conversation| normalized.is_empty() || conversation.id != normalized);
        self.save()?;
        Ok(self.doc.conversations.clone())
    }

    // -- Tasks & gamification ----------------------------------------------

    /// Stored tasks in user order.
    pub fn tasks(&self) -> &[Task] {
        &self.doc.tasks
    }

    /// Recomputes level/current XP from lifetime XP (a hand-edited level is
    /// ignored, matching `getGamification`).
    pub fn gamification(&self) -> GamificationState {
        recompute_gamification(&self.doc.gamification)
    }

    /// Adds a task with the deterministic heuristic evaluation.
    ///
    /// `evaluating` mirrors `hasProviderKey(config)`: only a live model pass
    /// sets it, but the heuristic XP is always available.
    pub fn add_task(
        &mut self,
        title: &str,
        evaluating: bool,
        now_ms: i64,
    ) -> Result<Task, StoreError> {
        let title = title.trim();
        if title.is_empty() {
            return Err(StoreError::Validation(
                "Task title is required.".to_string(),
            ));
        }
        let evaluation = evaluate_task_heuristically(title);
        let task = apply_evaluation_to_task(
            Task {
                id: Uuid::new_v4().to_string(),
                title: title.to_string(),
                done: false,
                created_at: now_ms,
                evaluating: Some(evaluating),
                tier: None,
                xp_reward: None,
                estimated_minutes: None,
                category_tag: None,
                action_type: None,
                rationale: None,
            },
            &evaluation,
        );
        self.doc.tasks.push(task.clone());
        self.save()?;
        Ok(task)
    }

    /// Replaces a task's evaluation (async model refinement) and clears the
    /// `evaluating` flag.
    pub fn apply_task_evaluation(
        &mut self,
        id: &str,
        evaluation: &TaskEvaluation,
    ) -> Result<Vec<Task>, StoreError> {
        let normalized = id.trim();
        for task in &mut self.doc.tasks {
            if task.id == normalized {
                *task = apply_evaluation_to_task(task.clone(), evaluation);
                task.evaluating = Some(false);
            }
        }
        self.save()?;
        Ok(self.doc.tasks.clone())
    }

    /// Toggles `done` for a task id; blank/unknown ids are a no-op.
    pub fn toggle_task(&mut self, id: &str) -> Result<Vec<Task>, StoreError> {
        let normalized = id.trim();
        if normalized.is_empty() {
            return Ok(self.doc.tasks.clone());
        }
        for task in &mut self.doc.tasks {
            if task.id == normalized {
                task.done = !task.done;
            }
        }
        self.save()?;
        Ok(self.doc.tasks.clone())
    }

    /// Deletes a task; blank/unknown ids are a no-op.
    pub fn delete_task(&mut self, id: &str) -> Result<Vec<Task>, StoreError> {
        let normalized = id.trim();
        if normalized.is_empty() {
            return Ok(self.doc.tasks.clone());
        }
        self.doc.tasks.retain(|task| task.id != normalized);
        self.save()?;
        Ok(self.doc.tasks.clone())
    }

    /// Moves the listed ids to the front (unknown ids ignored, omitted tasks
    /// keep their relative order afterwards).
    pub fn reorder_tasks(&mut self, ordered_ids: &[String]) -> Result<Vec<Task>, StoreError> {
        let mut ordered: Vec<Task> = Vec::new();
        for raw_id in ordered_ids {
            let id = raw_id.trim();
            if id.is_empty() || ordered.iter().any(|task| task.id == id) {
                continue;
            }
            if let Some(task) = self.doc.tasks.iter().find(|task| task.id == id) {
                ordered.push(task.clone());
            }
        }
        for task in &self.doc.tasks {
            if !ordered.iter().any(|kept| kept.id == task.id) {
                ordered.push(task.clone());
            }
        }
        self.doc.tasks = ordered;
        self.save()?;
        Ok(self.doc.tasks.clone())
    }

    /// Clears completed tasks using the current local date for the streak.
    pub fn clear_completed(&mut self) -> Result<ClearCompletedResult, StoreError> {
        self.clear_completed_on(&today_local_date(), &yesterday_local_date())
    }

    /// Clears completed tasks with injected local date keys (`YYYY-MM-DD`).
    pub fn clear_completed_on(
        &mut self,
        today: &str,
        yesterday: &str,
    ) -> Result<ClearCompletedResult, StoreError> {
        let result = apply_completion(&self.doc.tasks, &self.doc.gamification, today, yesterday);
        self.doc.tasks = result.tasks.clone();
        self.doc.gamification = result.gamification.clone();
        self.save()?;
        Ok(result)
    }

    // -- Note metadata (legacy key) ----------------------------------------

    /// Note metadata sorted pinned-first then newest-first.
    pub fn note_metas(&self) -> Vec<NoteMeta> {
        let mut notes = self.doc.notes.clone();
        sort_note_metas(&mut notes);
        notes
    }

    /// Replaces the legacy note metadata list (sorted) and persists it.
    pub fn set_note_metas(
        &mut self,
        mut metas: Vec<NoteMeta>,
    ) -> Result<Vec<NoteMeta>, StoreError> {
        sort_note_metas(&mut metas);
        self.doc.notes = metas;
        self.save()?;
        Ok(self.doc.notes.clone())
    }

    /// Inserts or replaces one note metadata row and persists the list.
    pub fn upsert_note_meta(&mut self, meta: NoteMeta) -> Result<Vec<NoteMeta>, StoreError> {
        self.doc.notes.retain(|item| item.id != meta.id);
        self.doc.notes.push(meta);
        sort_note_metas(&mut self.doc.notes);
        self.save()?;
        Ok(self.doc.notes.clone())
    }

    /// Removes one note metadata row and persists the list.
    pub fn remove_note_meta(&mut self, id: &str) -> Result<Vec<NoteMeta>, StoreError> {
        self.doc.notes.retain(|item| item.id != id);
        self.save()?;
        Ok(self.doc.notes.clone())
    }

    // -- Code projects / connections ---------------------------------------

    /// Stored Covenant Code projects.
    pub fn code_projects(&self) -> &[CodeProject] {
        &self.doc.code_projects
    }

    /// Stored Covenant Code connections.
    pub fn code_connections(&self) -> &[CodeConnection] {
        &self.doc.code_connections
    }

    /// Active Covenant Code connection id (`local` by default).
    pub fn code_active_connection_id(&self) -> &str {
        &self.doc.code_active_connection_id
    }

    /// Selects the active connection (stored verbatim).
    pub fn set_code_active_connection(&mut self, id: &str) -> Result<(), StoreError> {
        let normalized = id.trim();
        self.doc.code_active_connection_id = if normalized.is_empty() {
            LOCAL_CONNECTION_ID.to_string()
        } else {
            normalized.to_string()
        };
        self.save()
    }

    /// Legacy AI usage entries (imported once by the usage ledger).
    pub fn legacy_usage_entries(&self) -> &[AiUsageEntry] {
        &self.doc.ai_usage_entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::notes::{NoteKind, NoteMeta};
    use serde_json::json;
    use tempfile::TempDir;

    fn open() -> (TempDir, AppStore) {
        let dir = TempDir::new().expect("temp dir");
        let store = AppStore::load_at(dir.path().join("store.json"), 1_000).expect("load");
        (dir, store)
    }

    fn meta(id: &str, updated_at: i64, pinned: bool) -> NoteMeta {
        NoteMeta {
            id: id.into(),
            title: format!("Note {id}"),
            created_at: 1,
            updated_at,
            pinned,
            tags: vec!["work".into()],
            kind: NoteKind::Note,
            preview: "preview".into(),
            meeting_status: None,
            meeting_duration_ms: None,
            meeting_segment_count: None,
        }
    }

    #[test]
    fn default_document_matches_the_electron_defaults() {
        let doc = AppStoreDoc::default();
        let value = serde_json::to_value(&doc).expect("json");
        assert_eq!(value["preprompts"], json!([]));
        assert_eq!(value["globalInstructions"], json!(""));
        assert_eq!(value["workflows"], json!([]));
        assert_eq!(value["conversations"], json!([]));
        assert_eq!(value["tasks"], json!([]));
        assert_eq!(value["gamification"]["currentLevel"], json!(1));
        assert_eq!(value["gamification"]["currentXP"], json!(0));
        assert_eq!(value["notes"], json!([]));
        assert_eq!(value["codeProjects"], json!([]));
        assert_eq!(value["codeConnections"], json!([]));
        assert_eq!(value["codeActiveConnectionId"], json!("local"));
        assert_eq!(value["aiUsageEntries"], json!([]));
    }

    #[test]
    fn partial_documents_are_normalized() {
        let raw = json!({
            "globalInstructions": "  be nice  ",
            "tasks": [
                {"id": "a", "title": "Ship it", "done": true, "createdAt": 5},
                {"id": "", "title": "drop me", "done": false, "createdAt": 5},
                "nonsense"
            ],
            "gamification": {"currentLevel": 99, "currentXP": 3, "totalLifetimeXP": 300, "streakDays": -2, "lastActiveDate": " 2026-01-01 "},
            "notes": [
                {"id": "n1", "title": "One", "createdAt": 1, "updatedAt": 2, "pinned": false, "kind": "note"},
                {"id": "../bad", "title": "Bad", "createdAt": 1, "updatedAt": 2}
            ],
            "codeConnections": [
                {"id": "local", "kind": "local", "name": " This computer ", "createdAt": 0},
                {"id": "x", "kind": "carrier-pigeon", "name": "No", "createdAt": 0}
            ],
            "aiUsageEntries": [
                {"id": "u1", "timestamp": 1000, "provider": "openai", "model": "m", "kind": "chat", "promptTokens": 1, "completionTokens": 2},
                {"nope": true}
            ]
        });
        let doc = AppStoreDoc::from_value(&raw, 50);
        assert_eq!(doc.global_instructions, "  be nice  ");
        assert_eq!(doc.tasks.len(), 1);
        assert!(doc.tasks[0].done);
        // Level is recomputed from lifetime XP, ignoring the stored 99.
        assert_eq!(doc.gamification.total_lifetime_xp, 300);
        assert_eq!(doc.gamification.current_level, 2);
        assert_eq!(doc.gamification.streak_days, 0);
        assert_eq!(
            doc.gamification.last_active_date.as_deref(),
            Some("2026-01-01")
        );
        assert_eq!(doc.notes.len(), 1);
        assert_eq!(doc.notes[0].id, "n1");
        assert_eq!(doc.code_connections.len(), 1);
        assert_eq!(doc.code_connections[0].name, "This computer");
        assert_eq!(doc.ai_usage_entries.len(), 1);
    }

    #[test]
    fn preprompt_crud_persists_across_reloads() {
        let (dir, mut store) = open();
        let created = store
            .save_preprompt(&PrepromptInput {
                id: None,
                title: Some("  Review  ".into()),
                content: Some(" Be strict. ".into()),
            })
            .expect("save");
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].title, "Review");
        assert_eq!(created[0].content, "Be strict.");
        let id = created[0].id.clone();

        let updated = store
            .save_preprompt(&PrepromptInput {
                id: Some(id.clone()),
                title: Some("Reviewer".into()),
                content: Some("Even stricter.".into()),
            })
            .expect("update");
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].id, id);
        assert_eq!(updated[0].title, "Reviewer");

        let reloaded = AppStore::load_at(dir.path().join("store.json"), 2_000).expect("reload");
        assert_eq!(reloaded.preprompts().len(), 1);
        assert_eq!(reloaded.preprompts()[0].title, "Reviewer");

        let remaining = reloaded.clone().delete_preprompt(&id).expect("delete");
        assert!(remaining.is_empty());
    }

    #[test]
    fn preprompt_validation_message_is_exact() {
        let (_dir, mut store) = open();
        let error = store
            .save_preprompt(&PrepromptInput {
                id: None,
                title: Some("  ".into()),
                content: Some("x".into()),
            })
            .expect_err("rejected");
        assert_eq!(
            error.to_string(),
            "Preprompt title and content are required."
        );
        assert!(store.preprompts().is_empty());
    }

    #[test]
    fn workflow_crud_and_validation() {
        let (_dir, mut store) = open();
        let workflows = store
            .save_workflow(&WorkflowInput {
                id: None,
                title: Some("Build".into()),
                language: Some("python".into()),
                custom_command: None,
                content: Some("print('hi')".into()),
            })
            .expect("save");
        assert_eq!(workflows.len(), 1);
        assert_eq!(workflows[0].language.as_str(), "python");

        let error = store
            .save_workflow(&WorkflowInput {
                id: None,
                title: Some("Custom".into()),
                language: Some("custom".into()),
                custom_command: Some("  ".into()),
                content: Some("echo".into()),
            })
            .expect_err("rejected");
        assert_eq!(
            error.to_string(),
            "Custom command is required for custom workflows."
        );

        let error = store
            .save_workflow(&WorkflowInput {
                id: None,
                title: None,
                language: Some("shell".into()),
                custom_command: None,
                content: Some("echo".into()),
            })
            .expect_err("rejected");
        assert_eq!(error.to_string(), "Workflow title is required.");
    }

    #[test]
    fn conversations_are_sorted_and_capped() {
        let items: Vec<Value> = (0..25)
            .map(|index| {
                json!({
                    "id": format!("c{index}"),
                    "title": format!("Chat {index}"),
                    "createdAt": index,
                    "updatedAt": index,
                    "messages": [{"id": format!("m{index}"), "role": "user", "content": "hi", "createdAt": index}]
                })
            })
            .collect();
        let doc = AppStoreDoc::from_value(&json!({"conversations": items}), 1_000);
        assert_eq!(doc.conversations.len(), 20);
        assert_eq!(doc.conversations[0].id, "c24");
        assert_eq!(doc.conversations[19].id, "c5");
    }

    #[test]
    fn save_and_delete_conversation_updates_the_store() {
        let (_dir, mut store) = open();
        let saved = store
            .save_conversation(
                &json!({
                    "id": "c1",
                    "title": "  Hello  ",
                    "createdAt": 10,
                    "updatedAt": 20,
                    "messages": [{"id": "m1", "role": "user", "content": " hi ", "createdAt": 10}]
                }),
                1_000,
            )
            .expect("save");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].title, "Hello");
        assert_eq!(saved[0].messages[0].content, "hi");

        let remaining = store.delete_conversation("c1").expect("delete");
        assert!(remaining.is_empty());
    }

    #[test]
    fn tasks_award_streak_xp_and_persist() {
        let (_dir, mut store) = open();
        let task = store
            .add_task("  fix the parser bug  ", false, 1_000)
            .expect("add");
        assert_eq!(task.evaluating, Some(false));
        assert!(task.xp_reward.unwrap_or(0) > 0);

        let toggled = store.toggle_task(&task.id).expect("toggle");
        assert!(toggled[0].done);

        let result = store
            .clear_completed_on("2026-12-01", "2026-11-30")
            .expect("clear");
        assert_eq!(result.cleared_count, 1);
        assert!(result.streak_bonus_applied);
        assert_eq!(result.gamification.streak_days, 1);
        let expected = covenant_core::tasks::apply_streak_bonus(task.xp_reward.unwrap_or(0), 1);
        assert_eq!(result.xp_gained, expected);
        assert_eq!(result.gamification.total_lifetime_xp, expected);
        assert!(store.tasks().is_empty());

        let reloaded = AppStore::load_at(store.path().to_path_buf(), 2_000).expect("reload");
        assert_eq!(reloaded.gamification().total_lifetime_xp, expected);
        assert_eq!(
            reloaded.gamification().last_active_date.as_deref(),
            Some("2026-12-01")
        );
    }

    #[test]
    fn clearing_twice_on_the_same_day_keeps_the_streak() {
        let (_dir, mut store) = open();
        let task = store.add_task("write docs", false, 1_000).expect("add");
        store.toggle_task(&task.id).expect("toggle");
        store
            .clear_completed_on("2026-12-01", "2026-11-30")
            .expect("first");
        let streak = store.gamification().streak_days;

        let task = store.add_task("another", false, 2_000).expect("add");
        store.toggle_task(&task.id).expect("toggle");
        let result = store
            .clear_completed_on("2026-12-01", "2026-11-30")
            .expect("second");
        assert_eq!(result.gamification.streak_days, streak);
        assert!(!result.streak_bonus_applied);
    }

    #[test]
    fn add_task_rejects_blank_titles() {
        let (_dir, mut store) = open();
        let error = store.add_task("   ", false, 1_000).expect_err("rejected");
        assert_eq!(error.to_string(), "Task title is required.");
    }

    #[test]
    fn reorder_and_delete_tasks() {
        let (_dir, mut store) = open();
        let first = store.add_task("first task", false, 1).expect("add");
        let second = store.add_task("second task", false, 2).expect("add");
        let order = store
            .reorder_tasks(&[second.id.clone(), "unknown".into(), first.id.clone()])
            .expect("reorder");
        assert_eq!(order[0].id, second.id);
        assert_eq!(order[1].id, first.id);

        let remaining = store.delete_task(&first.id).expect("delete");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, second.id);
    }

    #[test]
    fn note_metas_upsert_pinned_first() {
        let (_dir, mut store) = open();
        store.upsert_note_meta(meta("a", 10, false)).expect("a");
        store.upsert_note_meta(meta("b", 20, false)).expect("b");
        store
            .upsert_note_meta(meta("old", 30, true))
            .expect("pinned");

        let metas = store.note_metas();
        assert_eq!(metas[0].id, "old");
        assert_eq!(metas[1].id, "b");
        assert_eq!(metas[2].id, "a");

        let replaced = NoteMeta {
            updated_at: 40,
            ..meta("a", 10, false)
        };
        store.upsert_note_meta(replaced).expect("replace");
        assert_eq!(store.note_metas().len(), 3);

        store.remove_note_meta("b").expect("remove");
        assert_eq!(store.note_metas().len(), 2);
    }

    #[test]
    fn code_connections_and_projects_are_capped_and_normalized() {
        let connections: Vec<Value> = (0..60)
            .map(|index| {
                json!({
                    "id": format!("conn-{index}"),
                    "kind": if index % 2 == 0 { "local" } else { "ssh" },
                    "name": format!("Connection {index}"),
                    "host": "example.com",
                    "port": 22,
                    "authMethod": "key",
                    "createdAt": index
                })
            })
            .collect();
        let projects: Vec<Value> = (0..60)
            .map(|index| {
                json!({
                    "id": format!("p{index}"),
                    "name": format!("Project {index}"),
                    "directory": format!("/src/{index}"),
                    "addedAt": index
                })
            })
            .collect();
        let doc = AppStoreDoc::from_value(
            &json!({"codeConnections": connections, "codeProjects": projects}),
            1_000,
        );
        assert_eq!(doc.code_connections.len(), MAX_CODE_CONNECTIONS);
        assert_eq!(doc.code_projects.len(), MAX_CODE_PROJECTS);
        assert_eq!(doc.code_projects[0].connection_id, "local");
        assert_eq!(
            doc.code_connections[1].auth_method,
            Some(CodeSshAuthMethod::Key)
        );
    }
}
