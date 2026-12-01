//! Covenant Code settings, selectors and pure session logic, ported from
//! `src/shared/code/*`, `src/main/code/version.ts`, `src/main/code/codeActivity.ts`
//! and `src/main/code/ssh/remoteFs.ts`.
//!
//! The engine itself (OpenCode HTTP/SSE, SSH, PTY) lives in other crates. What
//! stays here is everything that must behave identically in every runtime:
//! persisted settings and connections, model selectors, binary version parsing,
//! transcript projection (ordering, filtering, bubble coalescing), remote path
//! helpers and the activity counters behind the tray badge.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CODE_PROVIDER_ID: &str = "opencode-go";
pub const LOCAL_CONNECTION_ID: &str = "local";
/// `MAX_CODE_CONNECTIONS`.
pub const MAX_CODE_CONNECTIONS: usize = 50;
/// `MAX_CODE_PROJECTS`.
pub const MAX_CODE_PROJECTS: usize = 50;
/// `PAGE_LIMIT` in `getTranscript`.
pub const TRANSCRIPT_PAGE_LIMIT: usize = 200;
/// `MAX_PAGES` in `getTranscript`.
pub const MAX_TRANSCRIPT_PAGES: usize = 25;
/// `MAX_TRACKED_SESSIONS` in the activity tracker.
pub const MAX_TRACKED_SESSIONS: usize = 200;
/// Port range accepted by `normalizeCodeSettings` / connections.
pub const MAX_SERVER_PORT: u16 = 65_535;
/// Default SSH port.
pub const DEFAULT_SSH_PORT: u16 = 22;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodePermissionEffect {
    Allow,
    Ask,
    Deny,
}

impl CodePermissionEffect {
    pub fn as_str(self) -> &'static str {
        match self {
            CodePermissionEffect::Allow => "allow",
            CodePermissionEffect::Ask => "ask",
            CodePermissionEffect::Deny => "deny",
        }
    }

    fn normalize(value: Option<&Value>, fallback: Self) -> Self {
        match value.and_then(Value::as_str) {
            Some("allow") => CodePermissionEffect::Allow,
            Some("ask") => CodePermissionEffect::Ask,
            Some("deny") => CodePermissionEffect::Deny,
            _ => fallback,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodePermissionSettings {
    pub edit: CodePermissionEffect,
    pub bash: CodePermissionEffect,
    pub external_directory: CodePermissionEffect,
    pub webfetch: CodePermissionEffect,
}

impl Default for CodePermissionSettings {
    fn default() -> Self {
        Self {
            edit: CodePermissionEffect::Ask,
            bash: CodePermissionEffect::Ask,
            external_directory: CodePermissionEffect::Ask,
            webfetch: CodePermissionEffect::Allow,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeSettings {
    pub auto_start: bool,
    pub default_model: String,
    pub default_variant: String,
    pub permission: CodePermissionSettings,
    pub server_port: u16,
    pub notify_on_awaiting: bool,
    pub notify_on_finish: bool,
}

impl Default for CodeSettings {
    fn default() -> Self {
        Self {
            auto_start: false,
            default_model: String::new(),
            default_variant: String::new(),
            permission: CodePermissionSettings::default(),
            server_port: 0,
            notify_on_awaiting: true,
            notify_on_finish: true,
        }
    }
}

pub fn normalize_code_permissions(raw: Option<&Value>) -> CodePermissionSettings {
    let Some(obj) = raw.and_then(Value::as_object) else {
        return CodePermissionSettings::default();
    };
    let defaults = CodePermissionSettings::default();
    CodePermissionSettings {
        edit: CodePermissionEffect::normalize(obj.get("edit"), defaults.edit),
        bash: CodePermissionEffect::normalize(obj.get("bash"), defaults.bash),
        external_directory: CodePermissionEffect::normalize(
            obj.get("external_directory")
                .or_else(|| obj.get("externalDirectory")),
            defaults.external_directory,
        ),
        webfetch: CodePermissionEffect::normalize(obj.get("webfetch"), defaults.webfetch),
    }
}

pub fn normalize_code_settings(raw: Option<&Value>) -> CodeSettings {
    let Some(obj) = raw.and_then(Value::as_object) else {
        return CodeSettings::default();
    };
    let defaults = CodeSettings::default();
    let server_port = match obj.get("serverPort") {
        Some(Value::Number(number)) => number
            .as_f64()
            .map(|value| value.round())
            .filter(|value| *value >= 0.0 && *value <= 65535.0)
            .map(|value| value as u16)
            .unwrap_or(0),
        _ => 0,
    };
    CodeSettings {
        auto_start: matches!(obj.get("autoStart"), Some(Value::Bool(true))),
        default_model: obj
            .get("defaultModel")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string(),
        default_variant: obj
            .get("defaultVariant")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string(),
        permission: normalize_code_permissions(obj.get("permission")),
        server_port,
        notify_on_awaiting: match obj.get("notifyOnAwaiting") {
            Some(Value::Bool(value)) => *value,
            _ => defaults.notify_on_awaiting,
        },
        notify_on_finish: match obj.get("notifyOnFinish") {
            Some(Value::Bool(value)) => *value,
            _ => defaults.notify_on_finish,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeProject {
    pub id: String,
    pub name: String,
    pub directory: String,
    pub connection_id: String,
    pub added_at: i64,
}

pub fn normalize_code_project(raw: &Value, now: i64) -> Option<CodeProject> {
    let obj = raw.as_object()?;
    let directory = obj
        .get("directory")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let trimmed_dir = directory.trim_end_matches(['/', '\\']);
    let fallback_name = trimmed_dir
        .rsplit(['/', '\\'])
        .next()
        .filter(|value| !value.is_empty())
        .unwrap_or(directory);
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_name);
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let connection_id = obj
        .get("connectionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(LOCAL_CONNECTION_ID);
    let added_at = obj
        .get("addedAt")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .map(|value| value as i64)
        .unwrap_or(now);
    Some(CodeProject {
        id: id.to_string(),
        name: name.to_string(),
        directory: directory.to_string(),
        connection_id: connection_id.to_string(),
        added_at,
    })
}

/// `normalizeCodeProjects` — junk dropped, order preserved.
pub fn normalize_code_projects(raw: Option<&Value>, now: i64) -> Vec<CodeProject> {
    let Some(items) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| normalize_code_project(item, now))
        .take(MAX_CODE_PROJECTS)
        .collect()
}

/// `providerID` (e.g. `opencode-go`), `CodeModelRef` after the port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRef {
    pub provider_id: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
}

/// The TypeScript name for [`ModelRef`].
pub type CodeModelRef = ModelRef;

impl ModelRef {
    pub fn new(provider_id: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            id: id.into(),
            variant: None,
        }
    }

    pub fn to_selector(&self) -> String {
        format_model_selector(self)
    }
}

/// `formatModelSelector`: `provider/id#variant`, dropping an empty provider.
pub fn format_model_selector(model: &ModelRef) -> String {
    let base = if model.provider_id.is_empty() {
        model.id.clone()
    } else {
        format!("{}/{}", model.provider_id, model.id)
    };
    match &model.variant {
        Some(variant) if !variant.is_empty() => format!("{base}#{variant}"),
        _ => base,
    }
}

/// Parses `provider/model#variant`.
///
/// Empty input yields the default provider and an empty model id; a selector
/// without `/` keeps the default provider; a blank provider falls back to it
/// too. The first `#` splits the variant, and the first `/` splits the model.
pub fn parse_model_selector(selector: Option<&str>) -> ModelRef {
    let Some(raw) = selector.map(str::trim).filter(|value| !value.is_empty()) else {
        return ModelRef::new(CODE_PROVIDER_ID, "");
    };
    let (rest, variant) = match raw.split_once('#') {
        Some((rest, variant)) => {
            let variant = variant.trim();
            (
                rest,
                if variant.is_empty() {
                    None
                } else {
                    Some(variant.to_string())
                },
            )
        }
        None => (raw, None),
    };
    match rest.split_once('/') {
        Some((provider, id)) => ModelRef {
            provider_id: if provider.is_empty() {
                CODE_PROVIDER_ID.to_string()
            } else {
                provider.to_string()
            },
            id: id.to_string(),
            variant,
        },
        None => ModelRef {
            provider_id: CODE_PROVIDER_ID.to_string(),
            id: rest.to_string(),
            variant,
        },
    }
}

/// `CodeConnectionKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeConnectionKind {
    Local,
    Ssh,
}

impl CodeConnectionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            CodeConnectionKind::Local => "local",
            CodeConnectionKind::Ssh => "ssh",
        }
    }
}

/// `CodeSshAuthMethod`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeSshAuthMethod {
    Password,
    Key,
    Agent,
}

impl CodeSshAuthMethod {
    pub const ALL: [CodeSshAuthMethod; 3] = [
        CodeSshAuthMethod::Password,
        CodeSshAuthMethod::Key,
        CodeSshAuthMethod::Agent,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            CodeSshAuthMethod::Password => "password",
            CodeSshAuthMethod::Key => "key",
            CodeSshAuthMethod::Agent => "agent",
        }
    }

    fn normalize(value: Option<&Value>) -> Self {
        match value.and_then(Value::as_str) {
            Some("key") => CodeSshAuthMethod::Key,
            Some("agent") => CodeSshAuthMethod::Agent,
            _ => CodeSshAuthMethod::Password,
        }
    }
}

/// A local or SSH machine Covenant Code can run on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeConnection {
    pub id: String,
    pub kind: CodeConnectionKind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<CodeSshAuthMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key_fingerprint: Option<String>,
    pub created_at: i64,
}

impl CodeConnection {
    /// `{ id: 'local', kind: 'local', name: 'This computer', createdAt: 0 }`.
    pub fn local() -> Self {
        Self {
            id: LOCAL_CONNECTION_ID.to_string(),
            kind: CodeConnectionKind::Local,
            name: "This computer".to_string(),
            host: None,
            port: None,
            username: None,
            auth_method: None,
            private_key_path: None,
            host_key_fingerprint: None,
            created_at: 0,
        }
    }

    pub fn is_ssh(&self) -> bool {
        self.kind == CodeConnectionKind::Ssh
    }
}

/// `normalizeCodeConnection`: id required; SSH needs host + username; the port
/// is rounded into `1..=65535`; `createdAt` falls back to `now` for SSH and to
/// `0` for local (matching the source).
pub fn normalize_code_connection(raw: &Value, now: i64) -> Option<CodeConnection> {
    let obj = raw.as_object()?;
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let kind = if obj.get("kind").and_then(Value::as_str) == Some("ssh") {
        CodeConnectionKind::Ssh
    } else {
        CodeConnectionKind::Local
    };
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());

    if kind == CodeConnectionKind::Local {
        return Some(CodeConnection {
            id: id.to_string(),
            kind,
            name: name.unwrap_or("This computer").to_string(),
            host: None,
            port: None,
            username: None,
            auth_method: None,
            private_key_path: None,
            host_key_fingerprint: None,
            created_at: obj
                .get("createdAt")
                .and_then(Value::as_f64)
                .filter(|value| value.is_finite())
                .map(|value| value as i64)
                .unwrap_or(0),
        });
    }

    let host = obj
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let username = obj
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if host.is_empty() || username.is_empty() {
        return None;
    }
    let port = match obj.get("port") {
        Some(Value::Number(number)) => number
            .as_f64()
            .map(|value| value.round())
            .filter(|value| *value > 0.0 && *value <= 65535.0)
            .map(|value| value as u16)
            .unwrap_or(DEFAULT_SSH_PORT),
        _ => DEFAULT_SSH_PORT,
    };
    let created_at = obj
        .get("createdAt")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .map(|value| value as i64)
        .unwrap_or(now);
    Some(CodeConnection {
        id: id.to_string(),
        kind,
        name: name.unwrap_or(&format!("{username}@{host}")).to_string(),
        host: Some(host.to_string()),
        port: Some(port),
        username: Some(username.to_string()),
        auth_method: Some(CodeSshAuthMethod::normalize(obj.get("authMethod"))),
        private_key_path: obj
            .get("privateKeyPath")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        host_key_fingerprint: obj
            .get("hostKeyFingerprint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        created_at,
    })
}

/// `normalizeCodeConnections` — junk and local entries dropped, SSH capped.
pub fn normalize_code_connections(raw: Option<&Value>, now: i64) -> Vec<CodeConnection> {
    let Some(items) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| normalize_code_connection(item, now))
        .filter(CodeConnection::is_ssh)
        .take(MAX_CODE_CONNECTIONS)
        .collect()
}

/// `CodeSessionStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeSessionStatus {
    Idle,
    Busy,
    Retry,
    Error,
}

impl CodeSessionStatus {
    pub const ALL: [CodeSessionStatus; 4] = [
        CodeSessionStatus::Idle,
        CodeSessionStatus::Busy,
        CodeSessionStatus::Retry,
        CodeSessionStatus::Error,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            CodeSessionStatus::Idle => "idle",
            CodeSessionStatus::Busy => "busy",
            CodeSessionStatus::Retry => "retry",
            CodeSessionStatus::Error => "error",
        }
    }

    pub fn normalize(value: Option<&str>) -> Self {
        match value {
            Some("busy") => CodeSessionStatus::Busy,
            Some("retry") => CodeSessionStatus::Retry,
            Some("error") => CodeSessionStatus::Error,
            _ => CodeSessionStatus::Idle,
        }
    }

    /// Busy or retry: the turn is still in flight.
    pub const fn is_running(self) -> bool {
        matches!(self, CodeSessionStatus::Busy | CodeSessionStatus::Retry)
    }
}

/// A staged OpenCode rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeRevert {
    pub message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_id: Option<String>,
}

/// One OpenCode session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeSession {
    pub id: String,
    pub title: String,
    pub directory: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<CodeModelRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    pub status: CodeSessionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert: Option<CodeRevert>,
}

/// Token usage of one agent turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeUsage {
    pub input: f64,
    pub output: f64,
    pub reasoning: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
}

/// Overall activity state painted on the tray badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeActivityState {
    Idle,
    Running,
    Awaiting,
    Finished,
    Error,
}

impl CodeActivityState {
    /// Precedence used by `computeSummary`: awaiting > error > running > finished.
    pub const fn as_str(self) -> &'static str {
        match self {
            CodeActivityState::Idle => "idle",
            CodeActivityState::Running => "running",
            CodeActivityState::Awaiting => "awaiting",
            CodeActivityState::Finished => "finished",
            CodeActivityState::Error => "error",
        }
    }
}

/// Per-session row of the activity summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeActivitySession {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub status: CodeSessionStatus,
    pub awaiting: bool,
    pub unseen: bool,
}

/// What the tray, the badge and the notifications consume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeActivitySummary {
    pub state: CodeActivityState,
    pub running_count: u32,
    pub awaiting_count: u32,
    pub finished_count: u32,
    pub error_count: u32,
    pub sessions: Vec<CodeActivitySession>,
}

impl CodeActivitySummary {
    /// Nothing running, nothing waiting, nothing unseen.
    pub fn idle() -> Self {
        Self {
            state: CodeActivityState::Idle,
            running_count: 0,
            awaiting_count: 0,
            finished_count: 0,
            error_count: 0,
            sessions: Vec::new(),
        }
    }
}

/// Activity types that never imply work (`NON_WORK_ACTIVITY`).
pub const NON_WORK_ACTIVITY: [&str; 6] = [
    "status",
    "done",
    "error",
    "usage",
    "model-selected",
    "agent-selected",
];

/// Whether an activity type means "a turn is in flight".
pub fn is_work_activity(activity_type: &str) -> bool {
    !NON_WORK_ACTIVITY.contains(&activity_type)
}

/// The mutable state `CodeActivityTracker` keeps per session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedCodeSession {
    pub session_id: String,
    pub title: Option<String>,
    pub status: CodeSessionStatus,
    pub pending_forms: BTreeSet<String>,
    pub pending_permissions: BTreeSet<String>,
    /// A turn is in flight, even for runtimes that skip a busy status.
    pub active: bool,
    /// Finished/errored since the Code surface was last viewed.
    pub unseen: bool,
}

impl TrackedCodeSession {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            title: None,
            status: CodeSessionStatus::Idle,
            pending_forms: BTreeSet::new(),
            pending_permissions: BTreeSet::new(),
            active: false,
            unseen: false,
        }
    }

    /// `setStatus`: `busy`/`retry` clear the unseen flag, `error` sets it, and
    /// `idle` after any activity marks the session finished.
    pub fn apply_status(&mut self, next: CodeSessionStatus) {
        let previous = self.status;
        self.status = next;
        match next {
            CodeSessionStatus::Busy | CodeSessionStatus::Retry => {
                self.active = true;
                self.unseen = false;
            }
            CodeSessionStatus::Error => {
                self.active = false;
                self.unseen = true;
            }
            CodeSessionStatus::Idle => {
                if previous.is_running() || self.active {
                    self.unseen = true;
                }
                self.active = false;
            }
        }
    }

    /// Any other work event also marks a turn in flight.
    pub fn note_activity(&mut self, activity_type: &str) {
        if !is_work_activity(activity_type) || self.active {
            return;
        }
        self.active = true;
    }

    pub fn awaiting(&self) -> bool {
        !self.pending_forms.is_empty() || !self.pending_permissions.is_empty()
    }

    pub fn add_permission(&mut self, request_id: impl Into<String>) {
        self.pending_permissions.insert(request_id.into());
    }

    pub fn resolve_permission(&mut self, request_id: &str) {
        self.pending_permissions.remove(request_id);
    }

    pub fn add_form(&mut self, form_id: impl Into<String>) {
        self.pending_forms.insert(form_id.into());
    }

    pub fn resolve_form(&mut self, form_id: &str) {
        self.pending_forms.remove(form_id);
    }

    pub fn mark_seen(&mut self) {
        self.unseen = false;
    }
}

/// `computeSummary`: counts plus the aggregate state, in session insertion order.
pub fn summarize_activity(sessions: &[TrackedCodeSession]) -> CodeActivitySummary {
    let mut summary = CodeActivitySummary::idle();
    let mut awaiting = false;
    let mut running = false;
    let mut finished = false;
    let mut errored = false;

    for session in sessions {
        let is_awaiting = session.awaiting();
        let is_running = session.active || session.status.is_running();
        let is_error = session.status == CodeSessionStatus::Error;
        let is_unseen_idle = session.unseen && session.status == CodeSessionStatus::Idle;
        let is_unseen_error = session.unseen && is_error;

        if is_running {
            summary.running_count += 1;
            running = true;
        }
        if is_awaiting {
            summary.awaiting_count += 1;
            awaiting = true;
        }
        if is_unseen_idle {
            summary.finished_count += 1;
            finished = true;
        }
        if is_unseen_error {
            summary.error_count += 1;
            errored = true;
        }

        summary.sessions.push(CodeActivitySession {
            session_id: session.session_id.clone(),
            title: session.title.clone(),
            status: session.status,
            awaiting: is_awaiting,
            unseen: session.unseen,
        });
    }

    summary.state = if awaiting {
        CodeActivityState::Awaiting
    } else if errored {
        CodeActivityState::Error
    } else if running {
        CodeActivityState::Running
    } else if finished {
        CodeActivityState::Finished
    } else {
        CodeActivityState::Idle
    };
    summary
}

/// Transcript author role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeTranscriptRole {
    User,
    Assistant,
    System,
    Shell,
    Compaction,
    Other,
}

impl CodeTranscriptRole {
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("user") => CodeTranscriptRole::User,
            Some("assistant") => CodeTranscriptRole::Assistant,
            Some("system") => CodeTranscriptRole::System,
            Some("shell") => CodeTranscriptRole::Shell,
            Some("compaction") => CodeTranscriptRole::Compaction,
            _ => CodeTranscriptRole::Other,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            CodeTranscriptRole::User => "user",
            CodeTranscriptRole::Assistant => "assistant",
            CodeTranscriptRole::System => "system",
            CodeTranscriptRole::Shell => "shell",
            CodeTranscriptRole::Compaction => "compaction",
            CodeTranscriptRole::Other => "other",
        }
    }

    /// Only user messages start a new bubble.
    pub const fn is_user(self) -> bool {
        matches!(self, CodeTranscriptRole::User)
    }
}

/// Tool-call status inside a transcript item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CodeTranscriptToolStatus {
    Pending,
    Running,
    Completed,
    Error,
}

impl CodeTranscriptToolStatus {
    pub fn from_wire(raw: Option<&str>) -> Self {
        match raw {
            Some("running") => CodeTranscriptToolStatus::Running,
            Some("completed") => CodeTranscriptToolStatus::Completed,
            Some("error") => CodeTranscriptToolStatus::Error,
            _ => CodeTranscriptToolStatus::Pending,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeTranscriptTool {
    pub call_id: String,
    pub name: String,
    pub status: CodeTranscriptToolStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One renderable bubble of a reopened session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeTranscriptItem {
    pub id: String,
    pub role: CodeTranscriptRole,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<CodeTranscriptTool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<CodeModelRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<CodeUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CodeTranscriptItem {
    pub fn new(id: impl Into<String>, role: CodeTranscriptRole, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            role,
            text: text.into(),
            reasoning: None,
            tools: None,
            agent: None,
            model: None,
            created_at: None,
            cost: None,
            usage: None,
            error: None,
        }
    }

    /// `isEmptyTranscriptItem`: nothing renderable.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self
                .reasoning
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            && self.tools.as_ref().is_none_or(|tools| tools.is_empty())
            && self.error.is_none()
    }
}

/// `mergeTranscriptText`: trimmed halves joined by a blank line.
pub fn merge_transcript_text(left: Option<&str>, right: Option<&str>) -> String {
    let a = left.map(str::trim).unwrap_or("");
    let b = right.map(str::trim).unwrap_or("");
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_string(),
        (_, true) => a.to_string(),
        _ => format!("{a}\n\n{b}"),
    }
}

fn sum_cost(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
    }
}

/// `mergeAssistant`: one bubble per turn, latest usage wins, costs sum.
fn merge_assistant(mut base: CodeTranscriptItem, next: CodeTranscriptItem) -> CodeTranscriptItem {
    base.text = merge_transcript_text(Some(&base.text), Some(&next.text));
    let reasoning = merge_transcript_text(base.reasoning.as_deref(), next.reasoning.as_deref());
    base.reasoning = if reasoning.is_empty() {
        None
    } else {
        Some(reasoning)
    };
    let mut tools = base.tools.take().unwrap_or_default();
    tools.extend(next.tools.unwrap_or_default());
    base.tools = Some(tools);
    base.agent = base.agent.or(next.agent);
    base.model = base.model.or(next.model);
    base.cost = sum_cost(base.cost, next.cost);
    base.usage = next.usage.or(base.usage);
    base.error = base.error.or(next.error);
    base
}

/// `coalesceTranscript`: every non-user item inside a turn collapses into one
/// assistant bubble, split only when the agent changes.
pub fn merge_transcript_deltas(items: Vec<CodeTranscriptItem>) -> Vec<CodeTranscriptItem> {
    fn flush(result: &mut Vec<CodeTranscriptItem>, pending: &mut Option<CodeTranscriptItem>) {
        if let Some(item) = pending.take() {
            if !item.is_empty() {
                result.push(item);
            }
        }
    }

    let mut result: Vec<CodeTranscriptItem> = Vec::with_capacity(items.len());
    let mut assistant: Option<CodeTranscriptItem> = None;

    for item in items {
        if item.role.is_user() {
            flush(&mut result, &mut assistant);
            result.push(item);
            continue;
        }
        // Start a fresh bubble when the agent changes (Build ↔ Plan) so each
        // turn keeps its own styling instead of being folded into the previous.
        let agent_changed = match (
            assistant
                .as_ref()
                .and_then(|pending| pending.agent.as_ref()),
            item.agent.as_ref(),
        ) {
            (Some(current), Some(next)) => current != next,
            _ => false,
        };
        if agent_changed {
            flush(&mut result, &mut assistant);
        }
        assistant = match assistant.take() {
            Some(current) => Some(merge_assistant(current, item)),
            None => Some(CodeTranscriptItem {
                role: CodeTranscriptRole::Assistant,
                ..item
            }),
        };
    }
    flush(&mut result, &mut assistant);
    result
}

/// `getTranscript` projection: drop empties, order chronologically, coalesce.
///
/// The wire returns newest-first. A list whose items all carry `createdAt` is
/// sorted ascending; otherwise it is reversed, matching the source's
/// `hasTimestamps` branch.
pub fn prepare_transcript(items: Vec<CodeTranscriptItem>) -> Vec<CodeTranscriptItem> {
    let has_timestamps = items.iter().all(|item| item.created_at.is_some());
    let mut ordered = items;
    if has_timestamps {
        ordered.sort_by_key(|item| item.created_at.unwrap_or_default());
    } else {
        ordered.reverse();
    }
    let renderable: Vec<CodeTranscriptItem> = ordered
        .into_iter()
        .filter(|item| !item.is_empty())
        .collect();
    merge_transcript_deltas(renderable)
}

fn digits_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    (index > start).then_some(index)
}

fn version_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = digits_end(bytes, start)?;
    if bytes.get(index) != Some(&b'.') {
        return None;
    }
    index = digits_end(bytes, index + 1)?;
    if bytes.get(index) != Some(&b'.') {
        return None;
    }
    index = digits_end(bytes, index + 1)?;
    // Optional prerelease/build suffix: `-beta.1`, `.1`, `-rc-2`.
    if let Some(separator) = bytes.get(index) {
        if *separator == b'-' || *separator == b'.' {
            let mut cursor = index;
            while cursor < bytes.len()
                && (bytes[cursor].is_ascii_alphanumeric()
                    || bytes[cursor] == b'.'
                    || bytes[cursor] == b'-')
            {
                cursor += 1;
            }
            if cursor > index + 1 {
                index = cursor;
            }
        }
    }
    Some(index)
}

/// Parses `opencode --version` / `/api/info` output into a semver string.
///
/// Accepts `opencode v2.0.24`, `2.0.24`, `v2.0.24-beta.1` and the like: the
/// leftmost `\d+\.\d+\.\d+` wins, with an optional `v` prefix and an
/// optional `-`/`.` suffix of semver characters.
pub fn parse_binary_version(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let bytes = raw.as_bytes();
    for start in 0..bytes.len() {
        if !bytes[start].is_ascii_digit() {
            continue;
        }
        if let Some(end) = version_end(bytes, start) {
            return Some(raw[start..end].to_string());
        }
    }
    None
}

/// `remoteTargetFromUname`: only Linux and macOS machines are supported.
pub fn remote_target_from_uname(os: &str, machine: &str) -> Option<String> {
    let normalized_os = os.trim().to_ascii_lowercase();
    let normalized_arch = machine.trim().to_ascii_lowercase();
    let arch = match normalized_arch.as_str() {
        "aarch64" | "arm64" => "arm64",
        "x86_64" | "amd64" => "x64",
        _ => return None,
    };
    if normalized_os.contains("linux") {
        return Some(format!("linux-{arch}"));
    }
    if normalized_os.contains("darwin") {
        return Some(format!("darwin-{arch}"));
    }
    None
}

/// `joinRemote`: joins the non-empty parts and collapses repeated slashes.
pub fn join_remote<S: AsRef<str>>(parts: &[S]) -> String {
    let joined = parts
        .iter()
        .map(AsRef::as_ref)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    let mut out = String::with_capacity(joined.len());
    let mut previous_slash = false;
    for ch in joined.chars() {
        if ch == '/' {
            if previous_slash {
                continue;
            }
            previous_slash = true;
        } else {
            previous_slash = false;
        }
        out.push(ch);
    }
    out
}

/// `parentRemote`: one level up, clamped at `/`.
pub fn parent_remote(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(index) if index > 0 => trimmed[..index].to_string(),
        _ => "/".to_string(),
    }
}

/// Kind of a remote directory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteEntryType {
    Dir,
    File,
    Symlink,
    Other,
}

impl RemoteEntryType {
    pub const fn as_str(self) -> &'static str {
        match self {
            RemoteEntryType::Dir => "dir",
            RemoteEntryType::File => "file",
            RemoteEntryType::Symlink => "symlink",
            RemoteEntryType::Other => "other",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDirEntry {
    pub name: String,
    pub path: String,
    #[serde(rename = "type")]
    pub entry_type: RemoteEntryType,
    pub size: u64,
}

impl RemoteDirEntry {
    pub fn new(dir: &str, name: impl Into<String>, entry_type: RemoteEntryType, size: u64) -> Self {
        let name = name.into();
        Self {
            path: join_remote(&[dir, &name]),
            name,
            entry_type,
            size,
        }
    }
}

/// `listRemoteDir` ordering: directories first, then case-insensitive name.
pub fn sort_remote_entries(entries: &mut [RemoteDirEntry]) {
    entries.sort_by(|a, b| {
        let a_dir = a.entry_type == RemoteEntryType::Dir;
        let b_dir = b.entry_type == RemoteEntryType::Dir;
        if a_dir != b_dir {
            return if a_dir {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            };
        }
        let left = a.name.to_lowercase();
        let right = b.name.to_lowercase();
        left.cmp(&right).then_with(|| a.name.cmp(&b.name))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn settings_defaults_and_normalization() {
        let defaults = CodeSettings::default();
        assert!(!defaults.auto_start);
        assert_eq!(defaults.permission.webfetch, CodePermissionEffect::Allow);

        let settings = normalize_code_settings(Some(&json!({
            "autoStart": true,
            "defaultModel": " opencode-go/kimi-k3 ",
            "defaultVariant": " high ",
            "serverPort": 70000.4,
            "permission": {"edit": "deny", "bash": "nope", "webfetch": "ask"},
            "notifyOnFinish": false
        })));
        assert!(settings.auto_start);
        assert_eq!(settings.default_model, "opencode-go/kimi-k3");
        assert_eq!(settings.default_variant, "high");
        assert_eq!(settings.server_port, 0);
        assert_eq!(settings.permission.edit, CodePermissionEffect::Deny);
        assert_eq!(settings.permission.bash, CodePermissionEffect::Ask);
        assert_eq!(settings.permission.webfetch, CodePermissionEffect::Ask);
        assert!(!settings.notify_on_finish);
        assert!(settings.notify_on_awaiting);

        // Junk input falls back to the documented defaults.
        let junk = normalize_code_settings(Some(&json!("nope")));
        assert_eq!(junk, CodeSettings::default());
        assert_eq!(
            normalize_code_permissions(Some(&json!({"edit": "nope"}))).edit,
            CodePermissionEffect::Ask
        );
        assert_eq!(
            normalize_code_permissions(Some(&json!({"bash": "deny", "webfetch": "ask"}))),
            CodePermissionSettings {
                bash: CodePermissionEffect::Deny,
                webfetch: CodePermissionEffect::Ask,
                ..CodePermissionSettings::default()
            }
        );
    }

    #[test]
    fn port_is_clamped() {
        let port = normalize_code_settings(Some(&json!({"serverPort": 4096.6})));
        assert_eq!(port.server_port, 4097);
        let negative = normalize_code_settings(Some(&json!({"serverPort": -1})));
        assert_eq!(negative.server_port, 0);
        assert_eq!(MAX_SERVER_PORT, 65_535);
    }

    #[test]
    fn projects_derive_names() {
        let project = normalize_code_project(
            &json!({"id": "p1", "directory": "/home/me/projects/covenant/", "addedAt": 10}),
            99,
        )
        .unwrap();
        assert_eq!(project.name, "covenant");
        assert_eq!(project.connection_id, LOCAL_CONNECTION_ID);
        assert_eq!(project.added_at, 10);
        assert!(normalize_code_project(&json!({"directory": "  "}), 0).is_none());

        // Windows paths, and a missing timestamp falling back to `now`.
        let windows =
            normalize_code_project(&json!({"directory": "C:\\code\\my-app\\"}), 5).unwrap();
        assert_eq!(windows.name, "my-app");
        assert_eq!(windows.added_at, 5);
        assert_eq!(
            normalize_code_project(&json!({"directory": "/a", "connectionId": "vm-1"}), 0)
                .unwrap()
                .connection_id,
            "vm-1"
        );
        assert_eq!(
            normalize_code_projects(Some(&json!([{"directory": "/a"}, {"directory": ""}, 5])), 0)
                .len(),
            1
        );
        assert!(normalize_code_projects(None, 0).is_empty());
        assert_eq!(MAX_CODE_PROJECTS, 50);
    }

    #[test]
    fn selector_parsing() {
        let parsed = parse_model_selector(Some("opencode-go/kimi-k3#high"));
        assert_eq!(parsed.provider_id, "opencode-go");
        assert_eq!(parsed.id, "kimi-k3");
        assert_eq!(parsed.variant.as_deref(), Some("high"));
        assert_eq!(parsed.to_selector(), "opencode-go/kimi-k3#high");

        let bare = parse_model_selector(Some("glm-5.3"));
        assert_eq!(bare.provider_id, "opencode-go");
        assert_eq!(bare.id, "glm-5.3");
        assert!(bare.variant.is_none());

        let empty = parse_model_selector(None);
        assert_eq!(empty.provider_id, "opencode-go");
        assert!(empty.id.is_empty());
        assert_eq!(parse_model_selector(Some("   ")), empty);

        // A blank provider falls back to the default provider.
        let blank_provider = parse_model_selector(Some("/model"));
        assert_eq!(blank_provider.provider_id, "opencode-go");
        assert_eq!(blank_provider.id, "model");

        // An empty variant is dropped; extra `#` stays inside the variant.
        let empty_variant = parse_model_selector(Some("p/m#"));
        assert_eq!(empty_variant.variant, None);
        assert_eq!(empty_variant.to_selector(), "p/m");
        let double_hash = parse_model_selector(Some("p/m#x#y"));
        assert_eq!(double_hash.variant.as_deref(), Some("x#y"));

        // Nested ids keep their slash in the model part.
        let nested = parse_model_selector(Some("a/b/c"));
        assert_eq!(nested.provider_id, "a");
        assert_eq!(nested.id, "b/c");

        let mut no_provider = ModelRef::new("", "solo");
        assert_eq!(format_model_selector(&no_provider), "solo");
        no_provider.variant = Some("x".to_string());
        assert_eq!(format_model_selector(&no_provider), "solo#x");
    }

    #[test]
    fn connections_normalize_like_the_source() {
        assert!(normalize_code_connection(&json!({"kind": "ssh", "host": "vm"}), 0).is_none());
        assert!(
            normalize_code_connection(&json!({"kind": "ssh", "username": "root"}), 0).is_none()
        );
        assert!(normalize_code_connection(
            &json!({"id": "", "kind": "ssh", "host": "vm", "username": "root"}),
            0
        )
        .is_none());

        let connection = normalize_code_connection(
            &json!({"id": "a", "kind": "ssh", "host": "vm", "username": "root"}),
            7,
        )
        .unwrap();
        assert_eq!(connection.id, "a");
        assert_eq!(connection.name, "root@vm");
        assert_eq!(connection.port, Some(22));
        assert_eq!(connection.auth_method, Some(CodeSshAuthMethod::Password));
        assert_eq!(connection.created_at, 7);
        assert!(connection.is_ssh());

        let detailed = normalize_code_connection(
            &json!({
                "id": "b",
                "kind": "ssh",
                "host": " vm ",
                "username": " root ",
                "port": 70000,
                "authMethod": "key",
                "privateKeyPath": " ~/.ssh/id_ed25519 ",
                "hostKeyFingerprint": "SHA256:abc"
            }),
            0,
        )
        .unwrap();
        assert_eq!(detailed.port, Some(22));
        assert_eq!(detailed.auth_method, Some(CodeSshAuthMethod::Key));
        assert_eq!(
            detailed.private_key_path.as_deref(),
            Some("~/.ssh/id_ed25519")
        );
        assert_eq!(detailed.host_key_fingerprint.as_deref(), Some("SHA256:abc"));

        let local = normalize_code_connection(&json!({"id": "local", "kind": "local"}), 9).unwrap();
        assert_eq!(local.kind, CodeConnectionKind::Local);
        assert_eq!(local.name, "This computer");
        assert_eq!(local.created_at, 0);
        assert_eq!(CodeConnection::local(), local);

        let list = normalize_code_connections(
            Some(&json!([
                {"id": "local", "kind": "local"},
                {"id": "a", "kind": "ssh", "host": "vm", "username": "r"}
            ])),
            0,
        );
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "a");
        assert!(normalize_code_connections(Some(&json!("nope")), 0).is_empty());
    }

    #[test]
    fn binary_versions_parse() {
        assert_eq!(
            parse_binary_version(Some("opencode v2.0.24")).as_deref(),
            Some("2.0.24")
        );
        assert_eq!(
            parse_binary_version(Some("2.0.24")).as_deref(),
            Some("2.0.24")
        );
        assert_eq!(
            parse_binary_version(Some("  v1.2.3\n")).as_deref(),
            Some("1.2.3")
        );
        assert_eq!(
            parse_binary_version(Some("opencode v2.0.24-beta.1")).as_deref(),
            Some("2.0.24-beta.1")
        );
        assert_eq!(parse_binary_version(None), None);
        assert_eq!(parse_binary_version(Some("")), None);
        assert_eq!(parse_binary_version(Some("not a version")), None);
        assert_eq!(parse_binary_version(Some("v1.2")), None);
    }

    #[test]
    fn activity_summary_tracks_state_and_counts() {
        let mut sessions: Vec<TrackedCodeSession> = Vec::new();
        assert_eq!(summarize_activity(&sessions).state, CodeActivityState::Idle);

        // A working session.
        let mut working = TrackedCodeSession::new("s1");
        working.note_activity("text-delta");
        sessions.push(working);
        let summary = summarize_activity(&sessions);
        assert_eq!(summary.state, CodeActivityState::Running);
        assert_eq!(summary.running_count, 1);

        // A permission request flips the aggregate to awaiting.
        sessions[0].add_permission("req-1");
        sessions[0].add_form("form-1");
        let summary = summarize_activity(&sessions);
        assert_eq!(summary.state, CodeActivityState::Awaiting);
        assert_eq!(summary.awaiting_count, 1);
        assert!(summary.sessions[0].awaiting);
        sessions[0].resolve_permission("req-1");
        sessions[0].resolve_form("form-1");
        assert_eq!(
            summarize_activity(&sessions).state,
            CodeActivityState::Running
        );

        // idle after work marks the session finished and unseen.
        sessions[0].apply_status(CodeSessionStatus::Idle);
        let summary = summarize_activity(&sessions);
        assert_eq!(summary.state, CodeActivityState::Finished);
        assert_eq!(summary.finished_count, 1);
        assert!(summary.sessions[0].unseen);
        assert_eq!(summary.running_count, 0);

        // busy clears unseen; error sets it and wins over finished.
        sessions[0].apply_status(CodeSessionStatus::Busy);
        assert!(!sessions[0].unseen);
        sessions[0].apply_status(CodeSessionStatus::Error);
        assert_eq!(
            summarize_activity(&sessions).state,
            CodeActivityState::Error
        );
        assert_eq!(summarize_activity(&sessions).error_count, 1);

        // Retry counts as running; a fresh busy session that then errors wins
        // over the earlier finish.
        sessions[0].mark_seen();
        let mut retrying = TrackedCodeSession::new("s2");
        retrying.apply_status(CodeSessionStatus::Retry);
        sessions.push(retrying);
        let summary = summarize_activity(&sessions);
        assert_eq!(summary.state, CodeActivityState::Running);
        assert_eq!(summary.running_count, 1);
        assert_eq!(summary.sessions.len(), 2);
        assert_eq!(summary.sessions[1].status, CodeSessionStatus::Retry);
    }

    #[test]
    fn non_work_activities_do_not_start_a_turn() {
        for kind in NON_WORK_ACTIVITY {
            assert!(!is_work_activity(kind), "{kind}");
        }
        assert!(is_work_activity("text-delta"));
        assert!(is_work_activity("tool-called"));
        let mut session = TrackedCodeSession::new("s");
        session.note_activity("usage");
        assert!(!session.active);
        session.note_activity("tool-success");
        assert!(session.active);
        // Already active: no state change.
        session.note_activity("tool-success");
        assert!(session.active);
        assert_eq!(
            CodeSessionStatus::normalize(Some("retry")),
            CodeSessionStatus::Retry
        );
        assert_eq!(
            CodeSessionStatus::normalize(Some("nope")),
            CodeSessionStatus::Idle
        );
        assert!(CodeSessionStatus::Busy.is_running());
        assert!(!CodeSessionStatus::Error.is_running());
    }

    fn assistant(id: &str, text: &str) -> CodeTranscriptItem {
        CodeTranscriptItem::new(id, CodeTranscriptRole::Assistant, text)
    }

    #[test]
    fn transcript_items_coalesce_per_turn() {
        let items = vec![
            CodeTranscriptItem::new("u1", CodeTranscriptRole::User, "do it"),
            assistant("a1", "first step"),
            {
                let mut item = assistant("a2", "second step");
                item.reasoning = Some("thinking ".to_string());
                item.tools = Some(vec![CodeTranscriptTool {
                    call_id: "c1".to_string(),
                    name: "bash".to_string(),
                    status: CodeTranscriptToolStatus::Completed,
                    input: None,
                    output: Some("ok".to_string()),
                    title: None,
                    error: None,
                }]);
                item.cost = Some(0.5);
                item
            },
            {
                let mut item = assistant("a3", "");
                item.reasoning = Some("more".to_string());
                item.cost = Some(0.25);
                item.usage = Some(CodeUsage {
                    input: 10.0,
                    output: 5.0,
                    reasoning: 0.0,
                    cache_read: 0.0,
                    cache_write: 0.0,
                    cost: None,
                });
                item
            },
            CodeTranscriptItem::new("u2", CodeTranscriptRole::User, "thanks"),
        ];
        let merged = merge_transcript_deltas(items);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].role, CodeTranscriptRole::User);
        assert_eq!(merged[1].role, CodeTranscriptRole::Assistant);
        assert_eq!(merged[1].id, "a1");
        assert_eq!(merged[1].text, "first step\n\nsecond step");
        assert_eq!(merged[1].reasoning.as_deref(), Some("thinking\n\nmore"));
        assert_eq!(merged[1].tools.as_ref().map(Vec::len), Some(1));
        assert_eq!(merged[1].cost, Some(0.75));
        // Latest usage wins so the context meter reflects the final step.
        assert_eq!(
            merged[1].usage.as_ref().map(|usage| usage.input),
            Some(10.0)
        );
        assert_eq!(merged[2].text, "thanks");
    }

    #[test]
    fn transcript_splits_on_agent_change_and_drops_empties() {
        let mut first = assistant("a1", "build plan");
        first.agent = Some("build".to_string());
        let mut second = assistant("a2", "plan review");
        second.agent = Some("plan".to_string());
        let merged = merge_transcript_deltas(vec![first, second]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].agent.as_deref(), Some("build"));
        assert_eq!(merged[1].agent.as_deref(), Some("plan"));

        // Nothing renderable → nothing retained.
        let empty = merge_transcript_deltas(vec![
            CodeTranscriptItem::new("m1", CodeTranscriptRole::Other, "  "),
            CodeTranscriptItem::new("m2", CodeTranscriptRole::System, ""),
        ]);
        assert!(empty.is_empty());
        assert!(CodeTranscriptItem::new("m", CodeTranscriptRole::Other, " ").is_empty());
        let error_only = {
            let mut item = CodeTranscriptItem::new("m", CodeTranscriptRole::Other, "");
            item.error = Some("boom".to_string());
            item
        };
        assert!(!error_only.is_empty());
        assert_eq!(merge_transcript_text(Some("a"), None), "a".to_string());
        assert_eq!(merge_transcript_text(None, Some(" b ")), "b".to_string());
        assert_eq!(merge_transcript_text(Some(" "), Some(" ")), "");
    }

    #[test]
    fn transcript_ordering_prefers_timestamps_then_reverses() {
        let mut older = assistant("a1", "older");
        older.created_at = Some(1);
        let mut newer = assistant("a2", "newer");
        newer.created_at = Some(2);
        let ordered = prepare_transcript(vec![newer.clone(), older.clone()]);
        assert_eq!(ordered.len(), 1);
        assert_eq!(ordered[0].text, "older\n\nnewer");

        // Without timestamps the wire order is newest-first and gets reversed.
        let unordered = prepare_transcript(vec![
            CodeTranscriptItem::new("u2", CodeTranscriptRole::User, "second"),
            CodeTranscriptItem::new("u1", CodeTranscriptRole::User, "first"),
        ]);
        assert_eq!(
            unordered
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "second"]
        );

        assert_eq!(
            CodeTranscriptRole::parse(Some("compaction")),
            CodeTranscriptRole::Compaction
        );
        assert_eq!(CodeTranscriptRole::parse(None), CodeTranscriptRole::Other);
        assert_eq!(
            CodeTranscriptToolStatus::from_wire(Some("running")),
            CodeTranscriptToolStatus::Running
        );
        assert_eq!(
            CodeTranscriptToolStatus::from_wire(Some("weird")),
            CodeTranscriptToolStatus::Pending
        );
        assert_eq!(TRANSCRIPT_PAGE_LIMIT, 200);
        assert_eq!(MAX_TRANSCRIPT_PAGES, 25);
        assert_eq!(MAX_TRACKED_SESSIONS, 200);
    }

    #[test]
    fn remote_targets_and_paths() {
        assert_eq!(
            remote_target_from_uname("Linux", "x86_64").as_deref(),
            Some("linux-x64")
        );
        assert_eq!(
            remote_target_from_uname(" linux ", "AARCH64").as_deref(),
            Some("linux-arm64")
        );
        assert_eq!(
            remote_target_from_uname("Darwin", "arm64").as_deref(),
            Some("darwin-arm64")
        );
        assert_eq!(
            remote_target_from_uname("Darwin", "amd64").as_deref(),
            Some("darwin-x64")
        );
        assert_eq!(remote_target_from_uname("Windows", "x86_64"), None);
        assert_eq!(remote_target_from_uname("Linux", "riscv64"), None);

        assert_eq!(
            join_remote(&["/home/me", "projects", "app"]),
            "/home/me/projects/app"
        );
        assert_eq!(join_remote(&["/home//me/", "", "app"]), "/home/me/app");
        assert_eq!(join_remote::<&str>(&[]), "");

        assert_eq!(parent_remote("/home/me/app"), "/home/me");
        assert_eq!(parent_remote("/home/me/app/"), "/home/me");
        assert_eq!(parent_remote("/app"), "/");
        assert_eq!(parent_remote("/"), "/");
        assert_eq!(parent_remote(""), "/");
    }

    #[test]
    fn remote_directories_sort_dirs_first_then_names() {
        let mut entries = vec![
            RemoteDirEntry::new("/home", "zebra.txt", RemoteEntryType::File, 12),
            RemoteDirEntry::new("/home", "Alpha", RemoteEntryType::Dir, 0),
            RemoteDirEntry::new("/home", "beta", RemoteEntryType::Dir, 0),
            RemoteDirEntry::new("/home", "alias", RemoteEntryType::Symlink, 0),
            RemoteDirEntry::new("/home", "Gamma", RemoteEntryType::Other, 0),
        ];
        sort_remote_entries(&mut entries);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Alpha", "beta", "alias", "Gamma", "zebra.txt"]
        );
        assert_eq!(entries[0].path, "/home/Alpha");
        assert_eq!(entries[0].entry_type, RemoteEntryType::Dir);
        assert_eq!(serde_json::to_value(&entries[1]).unwrap()["type"], "dir");
    }
}
