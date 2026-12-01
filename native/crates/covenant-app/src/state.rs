//! View state and user intents for the native shell.
//!
//! The UI is a pure function of this state; it never performs I/O. Every
//! interaction becomes a [`UiAction`] consumed by the reducer in `app.rs`.
//! Keeping the boundary explicit is what lets the renderer stay allocation
//! free per frame and lets the reducer be unit-tested without a display.

use covenant_core::chat::{ChatRole, ChatUsage};
use covenant_core::tasks::{GamificationState, Task, TaskTier};
use covenant_core::launcher::LauncherItem;
use covenant_core::notes::NoteMeta;
use covenant_core::paste::PasteItemMeta;
use covenant_core::theme::ThemeMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Chat,
    Code,
    Paste,
    Notes,
}

impl Surface {
    pub fn is_full(self) -> bool {
        matches!(self, Surface::Paste | Surface::Notes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Ai,
    Terminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Popup {
    Settings,
    Tasks,
    Workflow,
    Launcher,
    Instructions,
    Images,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Providers,
    WebSearch,
    Shortcuts,
    Usage,
    Appearance,
    Terminal,
    Workflows,
    Instructions,
    McpServers,
    Notes,
    Code,
    Clipboard,
}

impl SettingsTab {
    pub const ALL: [SettingsTab; 13] = [
        SettingsTab::General,
        SettingsTab::Providers,
        SettingsTab::WebSearch,
        SettingsTab::Shortcuts,
        SettingsTab::Usage,
        SettingsTab::Appearance,
        SettingsTab::Terminal,
        SettingsTab::Workflows,
        SettingsTab::Instructions,
        SettingsTab::McpServers,
        SettingsTab::Notes,
        SettingsTab::Code,
        SettingsTab::Clipboard,
    ];

    pub fn title(self) -> &'static str {
        match self {
            SettingsTab::General => "General",
            SettingsTab::Providers => "Providers & Keys",
            SettingsTab::WebSearch => "Web Search",
            SettingsTab::Shortcuts => "Shortcuts",
            SettingsTab::Usage => "Usage & Billing",
            SettingsTab::Appearance => "Appearance",
            SettingsTab::Terminal => "Terminal",
            SettingsTab::Workflows => "Workflows",
            SettingsTab::Instructions => "Instructions",
            SettingsTab::McpServers => "MCP Servers",
            SettingsTab::Notes => "Notes & Meetings",
            SettingsTab::Code => "Covenant Code",
            SettingsTab::Clipboard => "Clipboard",
        }
    }

    pub fn group(self) -> &'static str {
        match self {
            SettingsTab::General
            | SettingsTab::Appearance
            | SettingsTab::Shortcuts
            | SettingsTab::Terminal => "Application",
            SettingsTab::Providers
            | SettingsTab::WebSearch
            | SettingsTab::Instructions
            | SettingsTab::McpServers
            | SettingsTab::Workflows => "AI",
            SettingsTab::Code => "Covenant Code",
            SettingsTab::Notes | SettingsTab::Clipboard => "Tools",
            SettingsTab::Usage => "Account",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatAttachment {
    pub id: String,
    pub file_name: String,
    pub mime_type: String,
    pub data_url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StepView {
    Reasoning(String),
    WebSearch {
        query: String,
        status: StepStatus,
        sources: Vec<SourceView>,
        provider: Option<String>,
    },
    Tool {
        name: String,
        server: Option<String>,
        query: Option<String>,
        status: StepStatus,
        content: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    Running,
    Done,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceView {
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatRow {
    pub id: String,
    pub role: ChatRole,
    pub content: String,
    pub reasoning: String,
    pub reasoning_title: Option<String>,
    pub steps: Vec<StepView>,
    pub sources: Vec<SourceView>,
    pub usage: Option<ChatUsage>,
    pub model: Option<String>,
    pub attachments: Vec<ChatAttachment>,
    pub stopped: bool,
    pub streaming: bool,
    /// Validated generative-UI parts (rendered by the surface registry).
    pub parts: Vec<serde_json::Value>,
    pub created_at: i64,
}

impl ChatRow {
    pub fn empty_assistant(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            role: ChatRole::Assistant,
            content: String::new(),
            reasoning: String::new(),
            reasoning_title: None,
            steps: Vec::new(),
            sources: Vec::new(),
            usage: None,
            model: None,
            attachments: Vec::new(),
            stopped: false,
            streaming: true,
            parts: Vec::new(),
            created_at: now_ms(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextView {
    pub total_tokens: u64,
    pub max_tokens: u64,
    pub total_cost: f64,
    pub has_cost: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatView {
    pub title: String,
    pub rows: Vec<ChatRow>,
    pub busy: bool,
    pub expanded: bool,
    pub wide: bool,
    pub history_open: bool,
    pub history: Vec<HistoryRow>,
    pub search_open: bool,
    pub search_query: String,
    pub search_matches: usize,
    pub search_index: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HistoryRow {
    pub id: String,
    pub title: String,
    pub updated_at: i64,
    pub message_count: usize,
    pub active: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TaskView {
    pub tasks: Vec<Task>,
    pub gamification: GamificationState,
    pub input: String,
    pub evaluating: bool,
    pub xp_toast: Option<XpToast>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct XpToast {
    pub gained: u64,
    pub level: u32,
    pub level_up: bool,
    pub streak: u32,
    pub shown_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NotesView {
    pub notes: Vec<NoteMeta>,
    pub selected: Option<String>,
    pub title: String,
    pub content: String,
    pub query: String,
    pub meeting: Option<MeetingView>,
    pub ai_open: bool,
    pub ai_messages: Vec<(ChatRole, String)>,
    pub ai_busy: bool,
    pub ai_input: String,
    pub dirty: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MeetingView {
    pub status: String,
    pub duration_ms: i64,
    pub transcript: String,
    pub recap: String,
    pub error: Option<String>,
    pub recording: bool,
    pub level: f32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PasteView {
    pub items: Vec<PasteItemMeta>,
    pub selected: Option<String>,
    pub query: String,
    pub filter: Option<String>,
    pub detail_text: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TerminalView {
    pub sessions: Vec<TerminalTab>,
    pub active: usize,
    pub lines: Vec<TerminalLine>,
    pub shell_label: String,
    pub approval: Option<ApprovalView>,
    pub cwd: String,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TerminalTab {
    pub id: String,
    pub title: String,
    pub dead: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TerminalLine {
    pub cells: Vec<TerminalCell>,
    pub wrapped: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TerminalCell {
    pub text: String,
    pub fg: [u8; 3],
    pub bg: Option<[u8; 3]>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalView {
    pub command: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LauncherView {
    pub items: Vec<LauncherItem>,
    pub selected: usize,
    pub visible: bool,
    pub ai_fallback: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SettingsView {
    pub tab: SettingsTab,
    pub feedback: Option<(bool, String)>,
    pub shortcuts_recording: Option<usize>,
    // Providers
    pub provider: String,
    pub model: String,
    pub model_options: Vec<String>,
    pub has_api_key: bool,
    pub has_admin_key: bool,
    pub api_key_draft: String,
    pub admin_key_draft: String,
    // General
    pub launch_on_startup: bool,
    pub auto_update: bool,
    pub enable_web_search: bool,
    pub auto_collapse: bool,
    pub generative_ui: bool,
    pub generated_ui: bool,
    pub launcher_apps: bool,
    // Appearance
    pub texture_intensity: u8,
    pub button_visibility: [bool; 4],
    // Terminal
    pub terminal_font: String,
    pub preferred_shell: String,
    pub font_families: Vec<String>,
    // Web search
    pub web_search_provider: String,
    pub searxng_url: String,
    // Clipboard
    pub paste_enabled: bool,
    pub capture_images: bool,
    pub capture_rich: bool,
    pub fetch_previews: bool,
    pub ocr_enabled: bool,
    // Notes
    pub notes_capture_system: bool,
    pub notes_keep_audio: bool,
    // Shortcuts (label, value)
    pub shortcuts: Vec<(String, String)>,
    // Usage
    pub usage_tokens: u64,
    pub usage_cost: f64,
    pub usage_messages: usize,
    // Lists
    pub instruction_count: usize,
    pub mcp_count: usize,
    pub workflow_count: usize,
}

impl Default for SettingsView {
    fn default() -> Self {
        Self {
            tab: SettingsTab::General,
            feedback: None,
            shortcuts_recording: None,
            provider: "openai".into(),
            model: "gpt-6-luna".into(),
            model_options: Vec::new(),
            has_api_key: false,
            has_admin_key: false,
            api_key_draft: String::new(),
            admin_key_draft: String::new(),
            launch_on_startup: true,
            auto_update: true,
            enable_web_search: true,
            auto_collapse: true,
            generative_ui: true,
            generated_ui: true,
            launcher_apps: false,
            texture_intensity: 0,
            button_visibility: [true; 4],
            terminal_font: String::new(),
            preferred_shell: String::new(),
            font_families: Vec::new(),
            web_search_provider: "auto".into(),
            searxng_url: String::new(),
            paste_enabled: true,
            capture_images: true,
            capture_rich: true,
            fetch_previews: true,
            ocr_enabled: false,
            notes_capture_system: true,
            notes_keep_audio: true,
            shortcuts: Vec::new(),
            usage_tokens: 0,
            usage_cost: 0.0,
            usage_messages: 0,
            instruction_count: 0,
            mcp_count: 0,
            workflow_count: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToastView {
    pub text: String,
    pub error: bool,
    pub shown_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThemeOptionView {
    pub id: String,
    pub gradient: String,
    pub label: String,
    pub description: String,
    pub mode: ThemeMode,
    pub from: [u8; 3],
    pub to: [u8; 3],
    pub accent: [u8; 3],
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppView {
    pub visible: bool,
    pub enter_progress: f32,
    pub mode: Mode,
    pub surface: Option<Surface>,
    pub pin: bool,
    pub expanded: bool,
    pub wide: bool,
    pub alt_held: bool,
    pub query: String,
    pub attachments: Vec<ChatAttachment>,
    pub theme_gradient: String,
    pub theme_mode: ThemeMode,
    pub theme_options: Vec<ThemeOptionView>,
    pub dark: bool,
    pub chat: ChatView,
    pub tasks: TaskView,
    pub notes: NotesView,
    pub paste: PasteView,
    pub terminal: TerminalView,
    pub launcher: LauncherView,
    pub popup: Option<Popup>,
    pub settings: Option<SettingsView>,
    pub onboarding: bool,
    pub toast: Option<ToastView>,
    pub error: Option<String>,
    pub voice: VoiceView,
    pub provider_label: String,
    pub model_label: String,
    pub context: ContextView,
    pub shortcut_hints: Vec<(String, String)>,
    pub texture_intensity: f32,
    pub work_area: (f32, f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoiceState {
    #[default]
    Idle,
    Recording,
    Transcribing,
    Error,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VoiceView {
    pub state: VoiceState,
    pub level: f32,
    pub error: Option<String>,
}


impl Default for AppView {
    fn default() -> Self {
        Self {
            visible: false,
            enter_progress: 0.0,
            mode: Mode::Ai,
            surface: None,
            pin: false,
            expanded: false,
            wide: false,
            alt_held: false,
            query: String::new(),
            attachments: Vec::new(),
            theme_gradient: covenant_core::theme::DEFAULT_THEME_GRADIENT.into(),
            theme_mode: ThemeMode::Dark,
            theme_options: Vec::new(),
            dark: true,
            chat: ChatView::default(),
            tasks: TaskView::default(),
            notes: NotesView::default(),
            paste: PasteView::default(),
            terminal: TerminalView::default(),
            launcher: LauncherView::default(),
            popup: None,
            settings: None,
            onboarding: false,
            toast: None,
            error: None,
            voice: VoiceView::default(),
            provider_label: "OpenAI".into(),
            model_label: "GPT-6 Luna".into(),
            context: ContextView::default(),
            shortcut_hints: Vec::new(),
            texture_intensity: 0.0,
            work_area: (1440.0, 900.0),
        }
    }
}

impl AppView {
    pub fn is_full_surface(&self) -> bool {
        self.surface.map(Surface::is_full).unwrap_or(false)
    }

    pub fn chat_open(&self) -> bool {
        self.surface == Some(Surface::Chat)
    }

    pub fn panel_width(&self) -> f32 {
        if self.wide {
            (self.work_area.0 - 80.0).max(750.0)
        } else {
            750.0
        }
    }

    /// Body height from the Electron constants: 300 px collapsed, viewport
    /// minus header allowance when expanded.
    pub fn body_height(&self) -> f32 {
        if self.expanded {
            (self.work_area.1 - 210.0).max(300.0)
        } else {
            300.0
        }
    }
}

#[derive(Debug, Clone)]
pub enum UiAction {
    Show,
    Hide,
    SetQuery(String),
    Submit,
    CancelStream,
    SelectSurface(Option<Surface>),
    TogglePin,
    ToggleExpand,
    ToggleWide,
    ToggleMode,
    SelectLauncher(usize),
    HoverLauncher(usize),
    RunLauncher(usize),
    OpenPopup(Option<Popup>),
    OpenSettings(Option<SettingsTab>),
    CloseSettings,
    SelectTab(SettingsTab),
    SetTheme(String),
    SetShortcut(usize, String),
    StartShortcutRecording(usize),
    StopShortcutRecording,
    SaveApiKey(String),
    SaveAdminKey(String),
    SetChatProvider(String),
    SetChatModel(String),
    SetWebSearchProvider(String),
    SetTextureIntensity(u8),
    SetTerminalFont(String),
    SetPreferredShell(String),
    ToggleBoolean(&'static str, bool),
    AddTask(String),
    ToggleTask(String),
    DeleteTask(String),
    ClearCompleted,
    NewNote,
    SelectNote(String),
    SaveNote,
    DeleteNote,
    StartMeeting,
    StopMeeting,
    AskNote(String),
    SelectPaste(String),
    SetPasteQuery(String),
    SetPasteFilter(Option<String>),
    CopyPaste(String),
    PinPaste(String, bool),
    DeletePaste(String),
    ClearPaste,
    NewTerminal,
    SelectTerminal(usize),
    CloseTerminal(usize),
    TerminalInput(String),
    ResizeTerminal(u16, u16),
    ReplyApproval(bool, bool),
    LoadConversation(String),
    NewConversation,
    DeleteConversation(String),
    ToggleHistory,
    SetConversationSearch(String),
    NextSearchMatch(bool),
    OnboardingDone(String),
    CopyMessage(String),
    Regenerate,
    OpenExternal(String),
    AddAttachment(ChatAttachment),
    RemoveAttachment(String),
    DismissToast,
    DismissError,
    Quit,
}

pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

pub fn tier_label(tier: TaskTier) -> &'static str {
    match tier {
        TaskTier::Trivial => "Trivial",
        TaskTier::Easy => "Easy",
        TaskTier::Medium => "Medium",
        TaskTier::Hard => "Hard",
        TaskTier::Epic => "Epic",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_surfaces_match_the_electron_definition() {
        assert!(Surface::Paste.is_full());
        assert!(Surface::Notes.is_full());
        assert!(!Surface::Chat.is_full());
        assert!(!Surface::Code.is_full());
    }

    #[test]
    fn settings_groups_cover_every_tab_once() {
        let mut groups = std::collections::BTreeSet::new();
        for tab in SettingsTab::ALL {
            groups.insert(tab.group());
            assert!(!tab.title().is_empty());
        }
        assert_eq!(
            groups.into_iter().collect::<Vec<_>>(),
            vec!["AI", "Account", "Application", "Covenant Code", "Tools"]
        );
    }

    #[test]
    fn panel_geometry_tracks_wide_and_expanded_state() {
        let mut view = AppView::default();
        assert_eq!(view.panel_width(), 750.0);
        assert_eq!(view.body_height(), 300.0);
        view.wide = true;
        view.work_area = (1600.0, 1000.0);
        assert_eq!(view.panel_width(), 1520.0);
        view.expanded = true;
        assert_eq!(view.body_height(), 790.0);
        view.work_area = (800.0, 400.0);
        assert_eq!(view.body_height(), 300.0);
    }

    #[test]
    fn assistant_rows_start_streaming() {
        let row = ChatRow::empty_assistant("m1");
        assert!(row.streaming);
        assert!(row.content.is_empty());
        assert_eq!(row.role, ChatRole::Assistant);
    }


}
