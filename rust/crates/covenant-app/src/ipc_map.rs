//! Electron channel → [`AppCommand`] correspondence table.
//!
//! `docs/rust-port/01-main-ipc-audit.md` §1 lists every `ipcMain` channel of
//! the Electron main process (171 entries across fifteen sections). A native
//! app has no IPC boundary, but keeping the mapping explicit has two uses:
//!
//! * the dispatcher can be checked against the audit, so a channel is never
//!   silently dropped during the port;
//! * it documents *why* a channel has no bus command (main-process-only
//!   effect, or a [`crate::commands`] gap).
//!
//! [`Family::Local`] means "no `AppCommand` variant": the effect stays in the
//! process (tray, dialogs, updater, Covenant Code) or the command is not in
//! `covenant_core::protocol` yet (see the gaps listed at the bottom of this
//! module).
//!
//! Protocol gaps (TODO(core) — `protocol.rs` is owned by `covenant-core`):
//!
//! | Channel(s) | Missing |
//! |---|---|
//! | `get-preprompts`, `save-preprompt`, `delete-preprompt` | `AppCommand::Preprompt...` |
//! | `get-workflows`, `save-workflow`, `delete-workflow`, `execute-workflow` | `AppCommand::Workflow...` |
//! | `reorder-tasks` | `TasksCommand::Reorder` |
//! | `get-conversations` reply | `ChatEvent::Conversations` (the app uses a local event) |
//! | `ai:list-models`, `ai:refresh-models` | `AppCommand::Models...` |
//! | `check-for-updates`, `get-update-status`, `install-update` | `AppCommand::Update...` |
//! | `launch-app`, `open-external`, `get-favicon` | `AppCommand::Shell...` |
//! | all `code:*` | `AppCommand::Code...` |

use covenant_core::protocol::AppCommand;

/// Which [`AppCommand`] family a channel maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    Window,
    Config,
    Chat,
    Tasks,
    Notes,
    Paste,
    Terminal,
    Mcp,
    Usage,
    Ui,
    Quit,
    /// No bus command (main-process-only or protocol gap).
    Local,
}

impl Family {
    /// The `AppCommand` variant this family mirrors.
    pub const fn app_command(self) -> Option<&'static str> {
        Some(match self {
            Family::Window => "AppCommand::Window",
            Family::Config => "AppCommand::Config",
            Family::Chat => "AppCommand::Chat",
            Family::Tasks => "AppCommand::Tasks",
            Family::Notes => "AppCommand::Notes",
            Family::Paste => "AppCommand::Paste",
            Family::Terminal => "AppCommand::Terminal",
            Family::Mcp => "AppCommand::Mcp",
            Family::Usage => "AppCommand::Usage",
            Family::Ui => "AppCommand::Ui",
            Family::Quit => "AppCommand::Quit",
            Family::Local => return None,
        })
    }

    /// Name used by the coverage test.
    pub const fn label(self) -> &'static str {
        match self {
            Family::Window => "window",
            Family::Config => "config",
            Family::Chat => "chat",
            Family::Tasks => "tasks",
            Family::Notes => "notes",
            Family::Paste => "paste",
            Family::Terminal => "terminal",
            Family::Mcp => "mcp",
            Family::Usage => "usage",
            Family::Ui => "ui",
            Family::Quit => "quit",
            Family::Local => "local",
        }
    }
}

/// Section of the audit the channel belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    Window,
    Config,
    Ai,
    Usage,
    Mcp,
    Store,
    Terminal,
    Dialog,
    Excalidraw,
    Paste,
    Notes,
    Chat,
    UiSandbox,
    Code,
    Lifecycle,
}

/// One row of the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapping {
    /// Electron channel name.
    pub channel: &'static str,
    /// Audit section.
    pub section: Section,
    /// Bus family (or [`Family::Local`]).
    pub family: Family,
    /// Inner command variant, for documentation and the verbatim test.
    pub variant: &'static str,
    /// Why the channel maps (or does not map) to a command.
    pub note: &'static str,
}

macro_rules! map {
    ($section:ident, $family:ident, $channel:literal, $variant:literal, $note:literal) => {
        Mapping {
            channel: $channel,
            section: Section::$section,
            family: Family::$family,
            variant: $variant,
            note: $note,
        }
    };
}

macro_rules! local {
    ($section:ident, $channel:literal, $note:literal) => {
        map!($section, Local, $channel, "—", $note)
    };
}

/// Every channel of the audit, in audit order.
pub const MAPPINGS: &[Mapping] = &[
    // ── §1.1 Window ─────────────────────────────────────────────────────────
    local!(
        Window,
        "renderer-ready-to-show",
        "native window: no renderer handshake"
    ),
    local!(
        Window,
        "renderer-exit-complete",
        "native window: hide is immediate"
    ),
    map!(
        Window,
        Window,
        "hide-window",
        "Hide",
        "two-phase hide collapses to one call"
    ),
    local!(Window, "report-view", "views are surfaces, not routes"),
    map!(Window, Window, "set-pinned", "SetPin", "blur-hide gate"),
    local!(
        Window,
        "set-ignore-mouse-events",
        "macOS click-through: covenant-platform::window"
    ),
    map!(
        Window,
        Window,
        "set-interactive-regions",
        "SetInteractiveRegions",
        "Windows hit-test"
    ),
    local!(
        Window,
        "set-pointer-down",
        "click-through pause: covenant-platform::window"
    ),
    map!(
        Window,
        Window,
        "open-settings",
        "OpenSettings",
        "settings window not ported"
    ),
    map!(
        Window,
        Window,
        "close-settings",
        "CloseSettings",
        "no-op when none is open"
    ),
    map!(
        Window,
        Window,
        "minimize-settings",
        "Minimize",
        "minimizes the main window for now"
    ),
    // ── §1.2 Config ─────────────────────────────────────────────────────────
    map!(
        Config,
        Config,
        "get-config",
        "Get",
        "redacted, keys cleared"
    ),
    map!(
        Config,
        Config,
        "save-api-key",
        "SetApiKey",
        "plaintext config.json, main-only"
    ),
    map!(
        Config,
        Config,
        "save-openai-settings",
        "Update",
        "partial patch"
    ),
    map!(
        Config,
        Config,
        "mark-onboarded",
        "Update",
        "hasOnboarded = true"
    ),
    map!(
        Config,
        Config,
        "update-auto-update",
        "Update",
        "autoUpdate flag"
    ),
    local!(
        Config,
        "check-for-updates",
        "updater: covenant-platform::updater"
    ),
    local!(
        Config,
        "get-update-status",
        "updater: covenant-platform::updater"
    ),
    local!(
        Config,
        "install-update",
        "updater: covenant-platform::updater"
    ),
    map!(
        Config,
        Config,
        "update-theme",
        "SetThemeGradient",
        "normalized gradient"
    ),
    map!(
        Config,
        Config,
        "update-terminal-font",
        "Update",
        "first font family only"
    ),
    local!(
        Config,
        "get-terminal-fonts",
        "font enumeration: covenant-platform::fonts"
    ),
    map!(
        Config,
        Config,
        "update-preferred-shell",
        "Update",
        "trimmed or empty"
    ),
    map!(
        Config,
        Config,
        "update-startup-setting",
        "Update",
        "login item needs covenant-platform"
    ),
    map!(
        Config,
        Config,
        "update-button-visibility",
        "Update",
        "partial booleans"
    ),
    map!(
        Config,
        Config,
        "update-launcher-show-system-apps",
        "Update",
        "clears the app cache when it lands"
    ),
    map!(
        Config,
        Config,
        "update-chat-model",
        "Update",
        "provider-aware model id"
    ),
    map!(
        Config,
        Config,
        "update-chat-provider",
        "Update",
        "normalized provider"
    ),
    map!(
        Config,
        Config,
        "update-opencode-chat-model",
        "Update",
        "OpenCode model"
    ),
    map!(
        Config,
        Config,
        "update-opencode-plan",
        "Update",
        "go / payg"
    ),
    map!(
        Config,
        Config,
        "update-web-search-settings",
        "Update",
        "per-field normalization"
    ),
    map!(
        Config,
        Config,
        "update-reasoning-effort",
        "Update",
        "token or low"
    ),
    map!(
        Config,
        Config,
        "update-web-search",
        "Update",
        "enableWebSearch"
    ),
    map!(
        Config,
        Config,
        "update-auto-collapse-reasoning",
        "Update",
        "boolean"
    ),
    map!(
        Config,
        Config,
        "update-generative-ui",
        "Update",
        "enableGenerativeUi"
    ),
    map!(
        Config,
        Config,
        "update-generated-ui",
        "Update",
        "enableGeneratedUi"
    ),
    map!(
        Config,
        Config,
        "update-texture-intensity",
        "Update",
        "clamped 0..=100"
    ),
    map!(
        Config,
        Config,
        "update-notes-settings",
        "Update",
        "normalized notes block"
    ),
    map!(
        Config,
        Config,
        "update-shortcuts",
        "SetShortcuts",
        "re-registered by covenant-platform"
    ),
    // ── §1.3 AI ─────────────────────────────────────────────────────────────
    local!(
        Ai,
        "ai:list-models",
        "reads covenant_core::models; no live catalog yet"
    ),
    local!(
        Ai,
        "ai:refresh-models",
        "live catalog fetch lives in covenant-ai::modelCatalog"
    ),
    map!(
        Ai,
        Config,
        "ai:key-status",
        "KeyStatus",
        "presence only, never the value"
    ),
    map!(
        Ai,
        Config,
        "ai:opencode-key:set",
        "SetOpenCodeKey",
        "secret store, never config.json"
    ),
    map!(
        Ai,
        Config,
        "ai:opencode-key:clear",
        "SetOpenCodeKey",
        "clears the secret"
    ),
    local!(Ai, "ai:opencode-key:test", "live probe: covenant-ai"),
    local!(
        Ai,
        "ai:web-search:set-secret",
        "search secrets: covenant-ai (encrypted files exist)"
    ),
    local!(
        Ai,
        "ai:web-search:clear-secret",
        "search secrets: covenant-ai"
    ),
    local!(Ai, "ai:web-search:test", "live query: covenant-ai::search"),
    // ── §1.4 Usage ──────────────────────────────────────────────────────────
    map!(
        Usage,
        Usage,
        "usage:get-metrics",
        "Load",
        "OpenAI admin fan-out TODO; local ledger today"
    ),
    map!(
        Usage,
        Usage,
        "usage:get-opencode",
        "Load",
        "Console API TODO; local ledger today"
    ),
    local!(
        Usage,
        "usage:get-projects",
        "OpenAI admin: covenant-ai::usage"
    ),
    map!(
        Usage,
        Config,
        "update-usage-project",
        "Update",
        "trimmed project id"
    ),
    // ── §1.5 MCP ────────────────────────────────────────────────────────────
    map!(Mcp, Mcp, "get-mcp-servers", "List", "config.mcpServers"),
    map!(
        Mcp,
        Mcp,
        "save-mcp-server",
        "Save",
        "normalizes, generates a UUID"
    ),
    map!(
        Mcp,
        Mcp,
        "delete-mcp-server",
        "Delete",
        "forgets the session when MCP lands"
    ),
    map!(
        Mcp,
        Mcp,
        "refresh-mcp-server-tools",
        "Sync",
        "JSON-RPC client TODO"
    ),
    local!(Mcp, "test-mcp-server", "15 s init probe: covenant-mcp"),
    // ── §1.6 Store ──────────────────────────────────────────────────────────
    map!(
        Store,
        Chat,
        "get-conversations",
        "ListConversations",
        "reply via LocalEvent (protocol gap)"
    ),
    map!(
        Store,
        Chat,
        "save-conversation",
        "SaveConversation",
        "keeps the newest 20"
    ),
    map!(
        Store,
        Chat,
        "delete-conversation",
        "DeleteConversation",
        "removes by id"
    ),
    map!(
        Store,
        Chat,
        "generate-conversation-title",
        "SuggestTitle",
        "local derivation today"
    ),
    local!(Store, "get-preprompts", "loaded at startup; protocol gap"),
    local!(
        Store,
        "save-preprompt",
        "protocol gap (AppCommand::Preprompt)"
    ),
    local!(
        Store,
        "delete-preprompt",
        "protocol gap (AppCommand::Preprompt)"
    ),
    local!(
        Store,
        "get-global-instructions",
        "read at startup; protocol gap"
    ),
    local!(Store, "save-global-instructions", "protocol gap"),
    local!(
        Store,
        "get-installed-apps",
        "app discovery: covenant-platform::apps"
    ),
    local!(
        Store,
        "get-app-icon",
        "icon extraction: covenant-platform::apps"
    ),
    local!(Store, "get-workflows", "workflows not ported; protocol gap"),
    local!(Store, "save-workflow", "workflows not ported; protocol gap"),
    local!(
        Store,
        "delete-workflow",
        "workflows not ported; protocol gap"
    ),
    map!(
        Store,
        Tasks,
        "get-tasks",
        "List",
        "preprompts.json document"
    ),
    map!(
        Store,
        Tasks,
        "get-gamification",
        "GetGamification",
        "recomputed from lifetime XP"
    ),
    map!(
        Store,
        Tasks,
        "add-task",
        "Add",
        "heuristic evaluation, model refinement TODO"
    ),
    map!(
        Store,
        Tasks,
        "toggle-task",
        "Toggle",
        "explicit target value"
    ),
    map!(Store, Tasks, "delete-task", "Delete", "removes by id"),
    local!(
        Store,
        "reorder-tasks",
        "protocol gap: TasksCommand::Reorder"
    ),
    map!(
        Store,
        Tasks,
        "clear-completed-tasks",
        "ClearCompleted",
        "XP + streak + level"
    ),
    local!(
        Store,
        "execute-workflow",
        "workflow runner: covenant-platform + scripts"
    ),
    // ── §1.7 Terminal ───────────────────────────────────────────────────────
    map!(Terminal, Terminal, "terminal:start", "Start", "PTY TODO"),
    map!(
        Terminal,
        Terminal,
        "terminal:input",
        "Write",
        "invoke + fire-and-forget path"
    ),
    map!(
        Terminal,
        Terminal,
        "terminal:resize",
        "Resize",
        "clamped dimensions"
    ),
    map!(Terminal, Terminal, "terminal:kill", "Kill", "PTY TODO"),
    local!(
        Terminal,
        "terminal:report-active-session",
        "active session id is app state"
    ),
    local!(Terminal, "terminal:list-sessions", "PTY registry TODO"),
    map!(
        Terminal,
        Terminal,
        "terminal:state",
        "GetState",
        "tracker snapshot TODO"
    ),
    local!(Terminal, "terminal:read", "scrollback buffer TODO"),
    map!(
        Terminal,
        Terminal,
        "terminal:run-command",
        "Run",
        "sentinel + 60 s timeout TODO"
    ),
    map!(
        Terminal,
        Terminal,
        "terminal:approval-reply",
        "ReplyApproval",
        "approval queue TODO"
    ),
    map!(
        Terminal,
        Terminal,
        "terminal:send-to-active-session",
        "Write",
        "wraps code in bracketed paste"
    ),
    // ── §1.8 Dialog / shell ─────────────────────────────────────────────────
    local!(
        Dialog,
        "get-favicon",
        "favicon HTTP fetch: covenant-platform/apps"
    ),
    local!(Dialog, "launch-app", "spawn: covenant-platform::apps"),
    local!(
        Dialog,
        "open-external",
        "shell open: covenant-platform::apps"
    ),
    // ── §1.9 Excalidraw ─────────────────────────────────────────────────────
    local!(
        Excalidraw,
        "excalidraw:read-checkpoint",
        "Excalidraw MCP bridge TODO"
    ),
    local!(
        Excalidraw,
        "excalidraw:export",
        "Excalidraw MCP bridge TODO"
    ),
    local!(
        Excalidraw,
        "excalidraw:clear-storage",
        "no web storage in the native app"
    ),
    // ── §1.10 Paste ─────────────────────────────────────────────────────────
    map!(
        Paste,
        Paste,
        "paste:list",
        "List",
        "pinned first, newest first"
    ),
    map!(
        Paste,
        Paste,
        "paste:get-detail",
        "Detail",
        "lazy payload read"
    ),
    local!(Paste, "paste:get-settings", "read from config.pasteManager"),
    map!(
        Paste,
        Paste,
        "paste:update-settings",
        "UpdateSettings",
        "normalized + persisted"
    ),
    map!(
        Paste,
        Paste,
        "paste:set-pinned",
        "TogglePin",
        "reorders the index"
    ),
    map!(
        Paste,
        Paste,
        "paste:delete",
        "Delete",
        "blobs + index entry"
    ),
    map!(Paste, Paste, "paste:clear", "Clear", "keeps pinned items"),
    map!(Paste, Paste, "paste:copy", "Copy", "clipboard TODO"),
    local!(
        Paste,
        "paste:save-image",
        "save dialog + blob copy: covenant-platform"
    ),
    local!(
        Paste,
        "paste:ask-in-chat",
        "paste window → chat prompt: UI concern"
    ),
    // ── §1.11 Notes ─────────────────────────────────────────────────────────
    map!(Notes, Notes, "notes:list", "List", "pinned/updated order"),
    map!(Notes, Notes, "notes:get", "Load", "validates the id"),
    map!(Notes, Notes, "notes:create", "Create", "UUID + index"),
    map!(Notes, Notes, "notes:save", "Save", "partial merge"),
    map!(
        Notes,
        Notes,
        "notes:delete",
        "Delete",
        "removes note + audio"
    ),
    local!(Notes, "notes:get-settings", "read from config.notes"),
    map!(
        Notes,
        Notes,
        "notes:meeting:start",
        "StartMeeting",
        "audio capture TODO"
    ),
    map!(
        Notes,
        Notes,
        "notes:meeting:segment",
        "AppendMeetingSegment",
        "24 MiB cap TODO"
    ),
    map!(
        Notes,
        Notes,
        "notes:meeting:finish",
        "StopMeeting",
        "transcription TODO"
    ),
    local!(
        Notes,
        "notes:meeting:cancel",
        "cancel = delete; use notes:delete"
    ),
    local!(
        Notes,
        "notes:meeting:summarize",
        "AI recap stream: covenant-ai"
    ),
    map!(
        Notes,
        Notes,
        "notes:meeting:retranscribe",
        "Retranscribe",
        "OpenAI audio TODO"
    ),
    local!(
        Notes,
        "notes:meeting:active",
        "tray mic badge + power save blocker"
    ),
    local!(
        Notes,
        "notes:ai",
        "notes AI stream has no protocol event yet"
    ),
    local!(
        Notes,
        "notes:ai-cancel",
        "notes AI stream has no protocol event yet"
    ),
    // ── §1.12 Chat / voice ──────────────────────────────────────────────────
    map!(
        Chat,
        Chat,
        "covenant:chat-stream",
        "Stream",
        "16 ms coalesced deltas"
    ),
    map!(
        Chat,
        Chat,
        "covenant:chat-cancel",
        "Cancel",
        "per-stream CancellationToken"
    ),
    map!(
        Chat,
        Chat,
        "covenant:chat",
        "Complete",
        "one-shot completion"
    ),
    local!(Chat, "voice:recording-active", "tray mic badge"),
    map!(
        Chat,
        Chat,
        "voice:transcribe",
        "TranscribeAudio",
        "OpenAI audio TODO"
    ),
    // ── §1.13 UI sandbox ────────────────────────────────────────────────────
    local!(
        UiSandbox,
        "covenant:ui-sandbox-source",
        "Slint renders surfaces natively"
    ),
    // ── §1.14 Covenant Code ─────────────────────────────────────────────────
    local!(Code, "code:subscribe", "Covenant Code not ported"),
    local!(Code, "code:status", "Covenant Code not ported"),
    local!(
        Code,
        "code:auth:set",
        "Covenant Code not ported (OpenCode secret exists)"
    ),
    local!(Code, "code:auth:clear", "Covenant Code not ported"),
    local!(Code, "code:auth:test", "Covenant Code not ported"),
    local!(Code, "code:models", "Covenant Code not ported"),
    local!(Code, "code:agents:list", "Covenant Code not ported"),
    local!(Code, "code:agents:switch", "Covenant Code not ported"),
    local!(Code, "code:projects:list", "Covenant Code not ported"),
    local!(Code, "code:projects:add", "Covenant Code not ported"),
    local!(Code, "code:projects:remove", "Covenant Code not ported"),
    local!(Code, "code:connections:list", "Covenant Code not ported"),
    local!(Code, "code:connections:add", "Covenant Code not ported"),
    local!(Code, "code:connections:update", "Covenant Code not ported"),
    local!(Code, "code:connections:remove", "Covenant Code not ported"),
    local!(Code, "code:connections:select", "Covenant Code not ported"),
    local!(Code, "code:connections:test", "Covenant Code not ported"),
    local!(
        Code,
        "code:connections:set-credential",
        "Covenant Code not ported"
    ),
    local!(
        Code,
        "code:remote:browse",
        "Covenant Code not ported (SFTP)"
    ),
    local!(
        Code,
        "code:pick-file",
        "Covenant Code not ported (file dialog)"
    ),
    local!(
        Code,
        "code:pick-directory",
        "Covenant Code not ported (file dialog)"
    ),
    local!(Code, "code:sessions:list", "Covenant Code not ported"),
    local!(Code, "code:sessions:create", "Covenant Code not ported"),
    local!(Code, "code:sessions:delete", "Covenant Code not ported"),
    local!(Code, "code:sessions:transcript", "Covenant Code not ported"),
    local!(Code, "code:prompt", "Covenant Code not ported"),
    local!(Code, "code:interrupt", "Covenant Code not ported"),
    local!(Code, "code:revert:stage", "Covenant Code not ported"),
    local!(Code, "code:revert:clear", "Covenant Code not ported"),
    local!(Code, "code:switch-model", "Covenant Code not ported"),
    local!(Code, "code:permissions:list", "Covenant Code not ported"),
    local!(Code, "code:permissions:reply", "Covenant Code not ported"),
    local!(Code, "code:forms:list", "Covenant Code not ported"),
    local!(Code, "code:forms:reply", "Covenant Code not ported"),
    local!(Code, "code:forms:cancel", "Covenant Code not ported"),
    local!(Code, "code:diff", "Covenant Code not ported"),
    local!(
        Code,
        "code:settings:get",
        "config.code exists; Code surface not ported"
    ),
    local!(
        Code,
        "code:settings:set",
        "config.code exists; Code surface not ported"
    ),
    local!(Code, "code:logs:open", "Covenant Code not ported"),
    local!(Code, "code:runtime:restart", "Covenant Code not ported"),
    local!(Code, "code:logs", "Covenant Code not ported"),
    local!(Code, "code:activity:ack", "Covenant Code not ported"),
    // ── §2.6 Lifecycle (tray + app menu) ────────────────────────────────────
    map!(
        Lifecycle,
        Window,
        "tray:open",
        "Show",
        "left click on the tray"
    ),
    map!(
        Lifecycle,
        Quit,
        "tray:quit",
        "Quit",
        "before-quit destroys the tray"
    ),
];

/// Finds the mapping for an Electron channel.
pub fn lookup(channel: &str) -> Option<&'static Mapping> {
    MAPPINGS.iter().find(|mapping| mapping.channel == channel)
}

/// The family of a concrete command (the inverse of [`Mapping::family`]).
pub fn family_of(command: &AppCommand) -> Family {
    match command {
        AppCommand::Window(_) => Family::Window,
        AppCommand::Config(_) => Family::Config,
        AppCommand::Chat(_) => Family::Chat,
        AppCommand::Tasks(_) => Family::Tasks,
        AppCommand::Notes(_) => Family::Notes,
        AppCommand::Paste(_) => Family::Paste,
        AppCommand::Terminal(_) => Family::Terminal,
        AppCommand::Mcp(_) => Family::Mcp,
        AppCommand::Usage(_) => Family::Usage,
        AppCommand::Ui(_) => Family::Ui,
        AppCommand::Quit => Family::Quit,
    }
}

/// Expected number of rows per audit section. A mismatch means a channel was
/// added or dropped without updating the port.
pub const SECTION_COUNTS: &[(Section, usize)] = &[
    (Section::Window, 11),
    (Section::Config, 28),
    (Section::Ai, 9),
    (Section::Usage, 4),
    (Section::Mcp, 5),
    (Section::Store, 22),
    (Section::Terminal, 11),
    (Section::Dialog, 3),
    (Section::Excalidraw, 3),
    (Section::Paste, 10),
    (Section::Notes, 15),
    (Section::Chat, 5),
    (Section::UiSandbox, 1),
    (Section::Code, 42),
    (Section::Lifecycle, 2),
];

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::protocol::{
        ChatCommand, ConfigCommand, McpCommand, NotesCommand, PasteCommand, TasksCommand,
        TerminalCommand, UiCommand, UsageCommand, WindowCommand,
    };
    use std::collections::HashSet;

    fn count(section: Section) -> usize {
        MAPPINGS
            .iter()
            .filter(|mapping| mapping.section == section)
            .count()
    }

    #[test]
    fn every_audit_channel_has_exactly_one_entry() {
        let mut seen = HashSet::new();
        for mapping in MAPPINGS {
            assert!(
                seen.insert(mapping.channel),
                "duplicate channel: {}",
                mapping.channel
            );
            assert!(
                !mapping.channel.is_empty(),
                "empty channel in {:?}",
                mapping.section
            );
            assert!(!mapping.note.is_empty(), "{} has no note", mapping.channel);
            assert_eq!(
                lookup(mapping.channel).map(|found| found.channel),
                Some(mapping.channel)
            );
        }
        assert_eq!(seen.len(), MAPPINGS.len());
    }

    #[test]
    fn section_counts_match_the_audit() {
        let mut total = 0;
        for (section, expected) in SECTION_COUNTS {
            assert_eq!(count(*section), *expected, "section {section:?}");
            total += *expected;
        }
        assert_eq!(MAPPINGS.len(), total);
    }

    #[test]
    fn every_protocol_family_is_reachable() {
        let commands = [
            AppCommand::Window(WindowCommand::Show),
            AppCommand::Config(ConfigCommand::Get),
            AppCommand::Chat(ChatCommand::ListConversations),
            AppCommand::Tasks(TasksCommand::List),
            AppCommand::Notes(NotesCommand::List),
            AppCommand::Paste(PasteCommand::List {
                query: None,
                limit: 1,
            }),
            AppCommand::Terminal(TerminalCommand::Start { session_id: None }),
            AppCommand::Mcp(McpCommand::List),
            AppCommand::Usage(UsageCommand::Load { range_days: 7 }),
            AppCommand::Ui(UiCommand::Lab),
            AppCommand::Quit,
        ];
        for command in commands {
            let family = family_of(&command);
            assert_ne!(family, Family::Local, "{command:?} maps to Local");
            assert!(
                MAPPINGS.iter().any(|mapping| mapping.family == family),
                "no channel maps to {family:?}"
            );
        }
    }

    #[test]
    fn variants_match_the_protocol_enums() {
        let window: HashSet<&str> = [
            "Show",
            "Hide",
            "Toggle",
            "SetPin",
            "SetContentHeight",
            "SetInteractiveRegions",
            "OpenSettings",
            "CloseSettings",
            "StartDrag",
            "Minimize",
            "Quit",
        ]
        .into_iter()
        .collect();
        let config: HashSet<&str> = [
            "Get",
            "Update",
            "SetThemeGradient",
            "SetApiKey",
            "SetOpenCodeKey",
            "KeyStatus",
            "SetShortcuts",
        ]
        .into_iter()
        .collect();
        let chat: HashSet<&str> = [
            "Stream",
            "Complete",
            "Cancel",
            "SuggestTitle",
            "SaveConversation",
            "DeleteConversation",
            "ListConversations",
            "LoadConversation",
            "TranscribeAudio",
        ]
        .into_iter()
        .collect();
        let tasks: HashSet<&str> = [
            "List",
            "Add",
            "Toggle",
            "Delete",
            "ClearCompleted",
            "Evaluate",
            "ApplyEvaluation",
            "GetGamification",
        ]
        .into_iter()
        .collect();
        let notes: HashSet<&str> = [
            "List",
            "Load",
            "Create",
            "Save",
            "Delete",
            "TogglePin",
            "StartMeeting",
            "StopMeeting",
            "AppendMeetingSegment",
            "Retranscribe",
        ]
        .into_iter()
        .collect();
        let paste: HashSet<&str> = [
            "List",
            "Detail",
            "Copy",
            "TogglePin",
            "Delete",
            "Clear",
            "OpenManager",
            "UpdateSettings",
        ]
        .into_iter()
        .collect();
        let terminal: HashSet<&str> = [
            "Start",
            "Write",
            "Resize",
            "Kill",
            "Run",
            "ReplyApproval",
            "GetState",
        ]
        .into_iter()
        .collect();
        let mcp: HashSet<&str> = [
            "List",
            "Connect",
            "Disconnect",
            "Sync",
            "Save",
            "Delete",
            "CallTool",
        ]
        .into_iter()
        .collect();
        let usage: HashSet<&str> = ["Load", "Refresh"].into_iter().collect();
        let ui: HashSet<&str> = ["Publish", "RowAction", "Lab"].into_iter().collect();
        let quit: HashSet<&str> = ["Quit"].into_iter().collect();

        let expected = |family: Family| match family {
            Family::Window => Some(&window),
            Family::Config => Some(&config),
            Family::Chat => Some(&chat),
            Family::Tasks => Some(&tasks),
            Family::Notes => Some(&notes),
            Family::Paste => Some(&paste),
            Family::Terminal => Some(&terminal),
            Family::Mcp => Some(&mcp),
            Family::Usage => Some(&usage),
            Family::Ui => Some(&ui),
            Family::Quit => Some(&quit),
            Family::Local => None,
        };

        for mapping in MAPPINGS {
            match expected(mapping.family) {
                Some(variants) => assert!(
                    variants.contains(mapping.variant),
                    "{} maps to unknown variant {}",
                    mapping.channel,
                    mapping.variant
                ),
                None => assert_eq!(mapping.variant, "—"),
            }
        }
    }

    #[test]
    fn spot_checks() {
        assert_eq!(
            lookup("hide-window").map(|mapping| (mapping.family, mapping.variant)),
            Some((Family::Window, "Hide"))
        );
        assert_eq!(
            lookup("covenant:chat-stream").map(|mapping| mapping.family),
            Some(Family::Chat)
        );
        assert_eq!(
            lookup("paste:copy").map(|mapping| mapping.family),
            Some(Family::Paste)
        );
        assert_eq!(
            lookup("code:subscribe").map(|mapping| mapping.family),
            Some(Family::Local)
        );
        assert_eq!(lookup("does-not-exist"), None);
        assert_eq!(Family::Window.app_command(), Some("AppCommand::Window"));
        assert_eq!(Family::Local.app_command(), None);
        assert_eq!(Family::Ui.label(), "ui");
    }
}
