//! In-process replacement for the Electron IPC surface.
//!
//! The Electron app talks to its main process through ~120 `ipcMain` channels
//! grouped in fourteen domains (see `docs/rust-port/01-main-ipc-audit.md` §1).
//! A native app has no process boundary, but keeping an explicit command /
//! event protocol preserves the same separation of concerns: the UI never
//! touches the store, the network or the operating system directly.
//!
//! Mapping rules:
//! * `ipcRenderer.invoke(channel, payload)` → [`AppCommand`] + [`CommandReply`].
//! * `webContents.send("covenant:*", payload)` → [`AppEvent`].
//! * Main-process-only effects (tray, shortcuts) never cross the bus; they are
//!   owned by `covenant-platform` and surface as [`AppEvent::Window`] events.

use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::mcp::McpServer;

/// A command from the UI (or the tray) to the application core.
#[derive(Debug, Clone)]
pub enum AppCommand {
    // ── Window (`ipc/window.ts`) ────────────────────────────────────────────
    Window(WindowCommand),
    // ── Config (`ipc/config.ts`) ────────────────────────────────────────────
    Config(ConfigCommand),
    // ── Chat (`ipc/chat.ts`) ────────────────────────────────────────────────
    Chat(ChatCommand),
    // ── Tasks (`ipc/store.ts`, `ipc/tasks.ts`) ──────────────────────────────
    Tasks(TasksCommand),
    // ── Notes (`ipc/notes.ts`) ──────────────────────────────────────────────
    Notes(NotesCommand),
    // ── Paste (`ipc/paste.ts`) ──────────────────────────────────────────────
    Paste(PasteCommand),
    // ── Terminal (`ipc/terminal.ts`) ────────────────────────────────────────
    Terminal(TerminalCommand),
    // ── MCP (`ipc/mcp.ts`) ──────────────────────────────────────────────────
    Mcp(McpCommand),
    // ── Usage (`ipc/usage.ts`) ──────────────────────────────────────────────
    Usage(UsageCommand),
    // ── Generative UI (`ipc/ui.ts`) ─────────────────────────────────────────
    Ui(UiCommand),
    // ── Application lifecycle ───────────────────────────────────────────────
    Quit,
}

/// An event pushed from the core to the UI.
#[derive(Debug, Clone)]
pub enum AppEvent {
    Window(WindowEvent),
    Config(ConfigEvent),
    Chat(ChatEvent),
    Tasks(TasksEvent),
    Notes(NotesEvent),
    Paste(PasteEvent),
    Terminal(TerminalEvent),
    Mcp(McpEvent),
    Usage(UsageEvent),
    Ui(UiEvent),
    /// A transient user-facing message (`toast`), replacing renderer toasts
    /// emitted by the Electron app.
    Toast(Toast),
    /// Fatal or recoverable error surfaced in the UI banner.
    Error(UiError),
}

/// Window operations. Mirrors `window:*` channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowCommand {
    Show,
    Hide,
    Toggle,
    SetPin(bool),
    /// Grow or shrink the window so the floating surface always fits.
    SetContentHeight(u32),
    /// Enable click-through outside the reported interactive rectangles.
    SetInteractiveRegions(Vec<Rect>),
    OpenSettings,
    CloseSettings,
    StartDrag,
    Minimize,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowEvent {
    Shown,
    Hidden,
    FocusChanged(bool),
    PinChanged(bool),
    SettingsOpened,
    SettingsClosed,
    /// Emitted when the persisted visibility state was restored at startup.
    Restored,
}

/// An axis-aligned rectangle in logical pixels, origin at the window's
/// top-left. Matches `shared/windows/interactive.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone)]
pub enum ConfigCommand {
    Get,
    /// Persist a patch. The core normalizes and merges it; the reply carries
    /// the normalized result (`save-*` handlers behave the same way).
    Update(Box<ConfigPatch>),
    SetThemeGradient(String),
    SetApiKey(Option<String>),
    SetOpenCodeKey(Option<String>),
    KeyStatus,
    SetShortcuts(Box<crate::settings::ShortcutConfig>),
}

/// A partial config update. Every field is optional so the renderer can send
/// only what changed, like the individual `save-*` IPC handlers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigPatch {
    pub api_key: Option<String>,
    pub admin_api_key: Option<String>,
    pub usage_project_id: Option<String>,
    pub theme_gradient: Option<String>,
    pub proxy_url: Option<String>,
    pub launch_on_startup: Option<bool>,
    pub terminal_font: Option<String>,
    pub preferred_shell: Option<String>,
    pub chat_model: Option<String>,
    pub chat_provider: Option<String>,
    pub opencode_chat_model: Option<String>,
    pub opencode_plan: Option<String>,
    pub web_search_provider: Option<String>,
    pub web_search_searxng_url: Option<String>,
    pub web_search_searxng_auth_type: Option<String>,
    pub web_search_searxng_username: Option<String>,
    pub web_search_searxng_allow_insecure: Option<bool>,
    pub web_search_bypass_proxy_for_local: Option<bool>,
    pub web_search_fallback_provider: Option<String>,
    pub web_search_timeout_ms: Option<f64>,
    pub reasoning_effort: Option<String>,
    pub enable_web_search: Option<bool>,
    pub auto_collapse_reasoning: Option<bool>,
    pub enable_generative_ui: Option<bool>,
    pub enable_generated_ui: Option<bool>,
    pub launcher_show_system_apps: Option<bool>,
    pub texture_intensity: Option<f64>,
    pub mcp_servers: Option<Vec<McpServer>>,
    pub button_visibility: Option<crate::settings::ButtonVisibility>,
    pub paste_manager: Option<crate::settings::PasteManagerSettings>,
    pub notes: Option<crate::settings::NotesSettings>,
    pub code: Option<crate::settings::CodeSettings>,
    pub has_onboarded: Option<bool>,
    pub auto_update: Option<bool>,
}

#[derive(Debug, Clone)]
pub enum ConfigEvent {
    /// Full config, already redacted for the UI (no secrets).
    Loaded(Box<AppConfig>),
    Updated(Box<AppConfig>),
    KeyStatus { openai: bool, opencode: bool },
    Error(UiError),
}

#[derive(Debug, Clone)]
pub enum ChatCommand {
    /// `chat-stream`: returns the stream id immediately, events follow.
    Stream(Box<ChatRequest>),
    /// `chat`: one-shot completion, answer in [`ChatEvent::Completed`].
    Complete(Box<ChatRequest>),
    Cancel(String),
    /// `chat-title`: generate a conversation title.
    SuggestTitle { conversation_id: String },
    /// Persist a conversation (the renderer owns the message array).
    SaveConversation(Box<crate::chat::ChatConversation>),
    DeleteConversation(String),
    ListConversations,
    LoadConversation(String),
    /// `chat-voice-transcribe`: dictation.
    TranscribeAudio { bytes: Vec<u8>, mime: String },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatRequest {
    pub stream_id: String,
    pub conversation_id: Option<String>,
    pub messages: Vec<crate::chat::ChatMessage>,
    pub model: String,
    pub provider: String,
    pub system_prompt: Option<String>,
    pub reasoning_effort: Option<String>,
    pub web_search: bool,
    pub generative_ui: bool,
    pub terminal_session_id: Option<String>,
    pub mcp_servers: Vec<McpServer>,
}

#[derive(Debug, Clone)]
pub enum ChatEvent {
    /// `content` / `reasoning` deltas, already coalesced (16 ms).
    Delta { stream_id: String, delta: String },
    ReasoningDelta { stream_id: String, delta: String },
    ReasoningStart { stream_id: String, item_id: String },
    ReasoningTitle { stream_id: String, title: String },
    ReasoningEnd { stream_id: String, item_id: String },
    ToolStart {
        stream_id: String,
        item_id: String,
        tool_type: String,
        tool_name: String,
        server_name: Option<String>,
    },
    ToolQuery { stream_id: String, item_id: String, query: String },
    ToolResult {
        stream_id: String,
        item_id: String,
        status: String,
        content: String,
    },
    Sources {
        stream_id: String,
        sources: Vec<crate::chat::Source>,
    },
    UiSurface {
        stream_id: String,
        part: Box<crate::ui::UiPart>,
    },
    Done {
        stream_id: String,
        usage: Option<crate::chat::ChatUsage>,
        model: Option<String>,
        stopped: bool,
    },
    Completed { stream_id: String, content: String },
    Error { stream_id: String, error: String },
}

#[derive(Debug, Clone)]
pub enum TasksCommand {
    List,
    Add { title: String },
    Toggle { id: String, done: bool },
    Delete(String),
    ClearCompleted,
    /// Ask the model to evaluate a task (`task-evaluate`).
    Evaluate(String),
    /// Apply a local evaluation (used by tests and the offline heuristic).
    ApplyEvaluation(Box<crate::tasks::TaskEvaluation>),
    GetGamification,
}

#[derive(Debug, Clone)]
pub enum TasksEvent {
    Updated {
        tasks: Vec<crate::tasks::Task>,
        gamification: crate::tasks::GamificationState,
    },
    Completed(Box<crate::tasks::ClearCompletedResult>),
    Evaluating(String),
    Error(UiError),
}

#[derive(Debug, Clone)]
pub enum NotesCommand {
    List,
    Load(String),
    Create(Box<crate::notes::NoteCreateInput>),
    Save(Box<crate::notes::NoteSaveInput>),
    Delete(String),
    TogglePin { id: String, pinned: bool },
    StartMeeting { title: Option<String>, capture_system_audio: bool },
    StopMeeting(String),
    AppendMeetingSegment {
        note_id: String,
        index: u32,
        bytes: Vec<u8>,
        duration_ms: f64,
    },
    Retranscribe(String),
}

#[derive(Debug, Clone)]
pub enum NotesEvent {
    Listed(Vec<crate::notes::NoteMeta>),
    Loaded(Box<crate::notes::Note>),
    Saved(Box<crate::notes::NoteMeta>),
    Deleted(String),
    Meeting(Box<crate::notes::NoteMeetingEvent>),
    RecapDelta { note_id: String, delta: String },
    Error(UiError),
}

#[derive(Debug, Clone)]
pub enum PasteCommand {
    List { query: Option<String>, limit: usize },
    Detail(String),
    Copy(String),
    TogglePin { id: String, pinned: bool },
    Delete(String),
    Clear,
    OpenManager,
    UpdateSettings(Box<crate::settings::PasteManagerSettings>),
}

#[derive(Debug, Clone)]
pub enum PasteEvent {
    Listed(Vec<crate::paste::PasteItemMeta>),
    Detail(Box<crate::paste::PasteItemDetail>),
    Captured(Box<crate::paste::PasteItemMeta>),
    Changed,
    Error(UiError),
}

#[derive(Debug, Clone)]
pub enum TerminalCommand {
    Start { session_id: Option<String> },
    Write { session_id: String, data: String },
    Resize { session_id: String, cols: u16, rows: u16 },
    Kill(String),
    /// `terminal-run`: run a command and stream the output.
    Run { session_id: String, command: String },
    ReplyApproval { request_id: String, reply: String },
    GetState(String),
}

#[derive(Debug, Clone)]
pub enum TerminalEvent {
    Started {
        session_id: String,
        pid: u32,
        shell: String,
    },
    Output { session_id: String, data: String },
    Exited { session_id: String, exit_code: i32 },
    State(Box<crate::terminal::TerminalSessionState>),
    Approval(Box<crate::terminal::TerminalApprovalRequest>),
    Error(UiError),
}

#[derive(Debug, Clone)]
pub enum McpCommand {
    List,
    Connect(String),
    Disconnect(String),
    Sync(String),
    Save(Box<McpServer>),
    Delete(String),
    CallTool {
        server_id: String,
        tool: String,
        arguments: serde_json::Value,
    },
}

#[derive(Debug, Clone)]
pub enum McpEvent {
    Servers(Vec<McpServer>),
    Synced(Box<McpServer>),
    ToolResult { tool: String, result: serde_json::Value },
    Error(UiError),
}

#[derive(Debug, Clone)]
pub enum UsageCommand {
    Load { range_days: u32 },
    Refresh { range_days: u32 },
}

#[derive(Debug, Clone)]
pub enum UsageEvent {
    Loaded(Box<crate::usage::UsageSnapshot>),
    Error(UiError),
}

#[derive(Debug, Clone)]
pub enum UiCommand {
    /// Validate and display a generative-UI part (already validated upstream).
    Publish(Box<crate::ui::UiPart>),
    /// Row action clicked inside a generative surface.
    RowAction { surface_id: String, row_id: String },
    Lab,
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    Surface(Box<crate::ui::UiPart>),
    Closed(String),
}

/// A toast, matching the renderer's toast surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub message: String,
    pub kind: ToastKind,
    /// Optional XP payload for the gamification toast.
    pub xp: Option<XpToast>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XpToast {
    pub gained: u32,
    pub level: u32,
    pub level_up: bool,
    pub streak_bonus: bool,
}

/// An error surfaced to the user. `code` matches the status tables in
/// `docs/rust-port/02-business-core-audit.md` §5.5 where applicable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiError {
    pub code: String,
    pub message: String,
}

impl UiError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for UiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.message, self.code)
    }
}

impl std::error::Error for UiError {}
