//! The UI-thread view state.
//!
//! [`AppState`] is the native equivalent of the renderer's Zustand stores: it
//! owns every piece of data the window paints, and it is only ever touched from
//! the Slint thread. Nothing here performs I/O — reads and writes go through
//! [`AppCommand`]s handled by [`crate::commands::Dispatcher`], and the replies
//! arrive as [`AppEvent`]s (or [`LocalEvent`]s for the protocol gaps).
//!
//! Deltas are appended to a [`StreamBuffer`] and the transcript is only rebuilt
//! when the 16 ms tick renders (`Dirty::chat`), so a fast stream costs one
//! model rebuild per frame instead of one per token.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use covenant_core::chat::{
    ChatConversation, ChatMessage, ChatRole, ChatUsage, Source, DEFAULT_CONVERSATION_TITLE,
};
use covenant_core::config::AppConfig;
use covenant_core::launcher::LauncherItem;
use covenant_core::notes::{sort_note_metas, NoteMeta};
use covenant_core::paste::PasteItemMeta;
use covenant_core::preprompt::Preprompt;
use covenant_core::protocol::{
    AppCommand, AppEvent, ChatCommand, ChatEvent, ChatRequest, ConfigEvent, McpEvent, NotesCommand,
    NotesEvent, PasteCommand, PasteEvent, TasksCommand, TasksEvent, TerminalCommand, TerminalEvent,
    UiError, UiEvent, UsageEvent, WindowEvent,
};
use covenant_core::tasks::{GamificationState, Task};
use covenant_core::ui::UiPart;
use covenant_store::StoreDocument;
use uuid::Uuid;

use crate::bus::{CommandBus, LocalEvent};
use crate::search::{self, Activated, CommandId, EditorMode, Route, SearchContext, SearchState};

/// How long a toast stays on screen (the renderer's XP toast is 2800 ms).
pub const TOAST_DURATION: Duration = Duration::from_millis(2_800);

/// Cached API-key presence, kept apart from the redacted config.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyStatus {
    pub openai: bool,
    pub opencode: bool,
}

/// Which view-model slices changed since the last render.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dirty {
    pub chat: bool,
    pub results: bool,
    pub query: bool,
    pub mode: bool,
    pub toast: bool,
    pub status: bool,
    pub tasks: bool,
    pub notes: bool,
    pub paste: bool,
    pub conversations: bool,
}

impl Dirty {
    /// Everything changed (startup, theme reload).
    pub const fn all() -> Self {
        Self {
            chat: true,
            results: true,
            query: true,
            mode: true,
            toast: true,
            status: true,
            tasks: true,
            notes: true,
            paste: true,
            conversations: true,
        }
    }
}

/// Accumulates one assistant answer while it streams.
#[derive(Debug, Clone, Default)]
pub struct StreamBuffer {
    pub content: String,
    pub reasoning: String,
    pub reasoning_title: Option<String>,
    pub model: Option<String>,
    pub usage: Option<ChatUsage>,
    pub sources: Option<Vec<Source>>,
}

impl StreamBuffer {
    /// New buffer for `model`.
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: Some(model.into()),
            ..Self::default()
        }
    }
}

/// A toast plus its expiry deadline.
#[derive(Debug, Clone)]
pub struct ActiveToast {
    pub toast: covenant_core::protocol::Toast,
    pub shown_at: Instant,
    pub duration: Duration,
}

impl ActiveToast {
    fn is_expired(&self, now: Instant) -> bool {
        now.duration_since(self.shown_at) >= self.duration
    }
}

/// Everything the window paints.
pub struct AppState {
    pub config: AppConfig,
    pub key_status: KeyStatus,
    pub conversations: Vec<ChatConversation>,
    /// Currently open conversation, if any.
    pub active_id: Option<String>,
    /// Transcript of the open conversation (including the streaming answer).
    pub messages: Vec<ChatMessage>,
    pub tasks: Vec<Task>,
    pub gamification: GamificationState,
    pub notes: Vec<NoteMeta>,
    pub paste: Vec<PasteItemMeta>,
    pub preprompts: Vec<Preprompt>,
    /// Installed apps for the fuzzy launcher (empty until the platform crate
    /// exposes application discovery — see `TODO(platform)` in `main.rs`).
    pub apps: Vec<LauncherItem>,
    pub streams: BTreeMap<String, StreamBuffer>,
    pub surfaces: Vec<UiPart>,
    pub toast: Option<ActiveToast>,
    pub banner: Option<UiError>,
    pub query: String,
    pub mode: EditorMode,
    /// Active PTY session id, once `terminal:start` succeeds.
    pub terminal_session: Option<String>,
    /// `Ctrl+K` palette is active (forces the command route).
    pub palette: bool,
    pub expanded: bool,
    pub status: String,
    pub search: SearchState,
    dirty: Dirty,
    pending: Vec<AppCommand>,
}

impl AppState {
    /// Builds the state from the startup snapshots read before the first frame.
    pub fn new(
        config: AppConfig,
        document: StoreDocument,
        notes: Vec<NoteMeta>,
        paste: Vec<PasteItemMeta>,
    ) -> Self {
        Self {
            config,
            key_status: KeyStatus::default(),
            conversations: document.conversations,
            active_id: None,
            messages: Vec::new(),
            tasks: document.tasks,
            gamification: document.gamification,
            notes,
            paste,
            preprompts: document.preprompts,
            apps: Vec::new(),
            streams: BTreeMap::new(),
            surfaces: Vec::new(),
            toast: None,
            banner: None,
            query: String::new(),
            mode: EditorMode::Ai,
            terminal_session: None,
            palette: false,
            expanded: false,
            status: String::new(),
            search: SearchState::default(),
            dirty: Dirty::all(),
            pending: Vec::new(),
        }
    }

    /// True while at least one answer streams.
    pub fn busy(&self) -> bool {
        !self.streams.is_empty()
    }

    /// Takes the dirty flags, resetting them.
    pub fn take_dirty(&mut self) -> Dirty {
        std::mem::take(&mut self.dirty)
    }

    /// Marks every slice dirty (startup).
    pub fn mark_all_dirty(&mut self) {
        self.dirty = Dirty::all();
    }

    /// Commands queued by the state that the UI thread must forward.
    pub fn take_pending(&mut self) -> Vec<AppCommand> {
        std::mem::take(&mut self.pending)
    }

    /// Routes one core event into the state.
    pub fn apply_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::Window(event) => self.apply_window(event),
            AppEvent::Config(event) => self.apply_config(event),
            AppEvent::Chat(event) => self.apply_chat(event),
            AppEvent::Tasks(event) => self.apply_tasks(event),
            AppEvent::Notes(event) => self.apply_notes(event),
            AppEvent::Paste(event) => self.apply_paste(event),
            AppEvent::Terminal(TerminalEvent::Started { session_id, .. }) => {
                self.terminal_session = Some(session_id);
                self.dirty.status = true;
            }
            AppEvent::Terminal(TerminalEvent::Error(error)) => self.fail(error),
            AppEvent::Terminal(_) => {}
            AppEvent::Mcp(McpEvent::Servers(servers)) => {
                self.config.mcp_servers = servers;
            }
            AppEvent::Mcp(McpEvent::Error(error)) => self.fail(error),
            AppEvent::Mcp(_) => {}
            AppEvent::Usage(UsageEvent::Error(error)) => self.fail(error),
            AppEvent::Usage(UsageEvent::Loaded(_)) => {}
            AppEvent::Ui(UiEvent::Surface(part)) => {
                self.surfaces.push(*part);
                self.dirty.chat = true;
            }
            AppEvent::Ui(UiEvent::Closed(id)) => {
                self.surfaces.retain(|surface| surface.id != id);
                self.dirty.chat = true;
            }
            AppEvent::Toast(toast) => {
                self.toast = Some(ActiveToast {
                    toast,
                    shown_at: Instant::now(),
                    duration: TOAST_DURATION,
                });
                self.dirty.toast = true;
            }
            AppEvent::Error(error) => self.fail(error),
        }
    }

    /// Routes an app-local reply into the state.
    pub fn apply_local(&mut self, event: LocalEvent) {
        match event {
            LocalEvent::Conversations(conversations) => {
                self.conversations = conversations;
                self.dirty.conversations = true;
            }
            LocalEvent::Conversation(conversation) => {
                let conversation = *conversation;
                let id = conversation.id.clone();
                if !self.conversations.iter().any(|known| known.id == id) {
                    self.conversations.push(conversation.clone());
                }
                self.active_id = Some(id);
                self.messages = conversation.messages;
                self.dirty.chat = true;
            }
        }
    }

    fn apply_window(&mut self, event: WindowEvent) {
        if event == WindowEvent::Hidden {
            self.search.clear();
            self.dirty.results = true;
            // Hiding resets the composer, like `hideWindow()` in the renderer.
            self.palette = false;
            self.query.clear();
            self.dirty.query = true;
            self.dirty.mode = true;
        }
    }

    fn apply_config(&mut self, event: ConfigEvent) {
        match event {
            ConfigEvent::Loaded(config) | ConfigEvent::Updated(config) => {
                self.config = *config;
                self.dirty.status = true;
            }
            ConfigEvent::KeyStatus { openai, opencode } => {
                self.key_status = KeyStatus { openai, opencode };
                self.dirty.status = true;
            }
            ConfigEvent::Error(error) => self.fail(error),
        }
    }

    fn apply_chat(&mut self, event: ChatEvent) {
        match event {
            ChatEvent::Delta { stream_id, delta } => {
                let buffer = self
                    .streams
                    .entry(stream_id)
                    .or_insert_with(StreamBuffer::default);
                buffer.content.push_str(&delta);
                self.dirty.chat = true;
            }
            ChatEvent::ReasoningDelta { stream_id, delta } => {
                let buffer = self
                    .streams
                    .entry(stream_id)
                    .or_insert_with(StreamBuffer::default);
                buffer.reasoning.push_str(&delta);
                self.dirty.chat = true;
            }
            ChatEvent::ReasoningStart { .. } | ChatEvent::ReasoningEnd { .. } => {}
            ChatEvent::ReasoningTitle { stream_id, title } => {
                if let Some(buffer) = self.streams.get_mut(&stream_id) {
                    buffer.reasoning_title = Some(title);
                    self.dirty.chat = true;
                }
            }
            ChatEvent::ToolStart { .. } | ChatEvent::ToolQuery { .. } => {
                self.dirty.chat = true;
            }
            ChatEvent::ToolResult { .. } => {
                self.dirty.chat = true;
            }
            ChatEvent::Sources { stream_id, sources } => {
                let buffer = self
                    .streams
                    .entry(stream_id)
                    .or_insert_with(StreamBuffer::default);
                buffer.sources = Some(sources);
                self.dirty.chat = true;
            }
            ChatEvent::UiSurface { part, .. } => {
                self.surfaces.push(*part);
                self.dirty.chat = true;
            }
            ChatEvent::Done {
                stream_id,
                usage,
                model,
                stopped,
            } => self.finish_stream(&stream_id, None, usage, model, stopped),
            ChatEvent::Completed { stream_id, content } => {
                // Title replies use a `title:` stream id: apply the title to the
                // conversation instead of appending a message.
                if let Some(conversation_id) = stream_id.strip_prefix("title:") {
                    self.apply_title(conversation_id, &content);
                } else {
                    self.finish_stream(&stream_id, Some(content), None, None, false);
                }
            }
            ChatEvent::Error { stream_id, error } => {
                self.fail(UiError::new("CHAT_STREAM", error));
                self.finish_stream(&stream_id, None, None, None, true);
            }
        }
    }

    fn apply_title(&mut self, conversation_id: &str, title: &str) {
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        if let Some(conversation) = self
            .conversations
            .iter_mut()
            .find(|conversation| conversation.id == conversation_id)
        {
            conversation.title = title.to_string();
            let conversation = conversation.clone();
            self.pending
                .push(AppCommand::Chat(ChatCommand::SaveConversation(Box::new(
                    conversation,
                ))));
            self.dirty.conversations = true;
        }
    }

    fn apply_tasks(&mut self, event: TasksEvent) {
        match event {
            TasksEvent::Updated {
                tasks,
                gamification,
            } => {
                self.tasks = tasks;
                self.gamification = gamification;
                self.dirty.tasks = true;
                self.rebuild_results();
            }
            TasksEvent::Completed(result) => {
                let result = *result;
                self.tasks = result.tasks;
                self.gamification = result.gamification;
                self.dirty.tasks = true;
                if result.cleared_count > 0 {
                    self.toast = Some(ActiveToast {
                        toast: covenant_core::protocol::Toast {
                            message: format!(
                                "Cleared {} · +{} XP{}",
                                result.cleared_count,
                                result.xp_gained,
                                if result.level_up { " · level up!" } else { "" }
                            ),
                            kind: covenant_core::protocol::ToastKind::Success,
                            xp: Some(covenant_core::protocol::XpToast {
                                gained: result.xp_gained.max(0) as u32,
                                level: result.gamification.current_level.max(0) as u32,
                                level_up: result.level_up,
                                streak_bonus: result.streak_bonus_applied,
                            }),
                        },
                        shown_at: Instant::now(),
                        duration: TOAST_DURATION,
                    });
                    self.dirty.toast = true;
                }
                self.rebuild_results();
            }
            TasksEvent::Evaluating(id) => {
                if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                    task.evaluating = Some(true);
                    self.dirty.tasks = true;
                }
            }
            TasksEvent::Error(error) => self.fail(error),
        }
    }

    fn apply_notes(&mut self, event: NotesEvent) {
        match event {
            NotesEvent::Listed(mut notes) => {
                sort_note_metas(&mut notes);
                self.notes = notes;
                self.dirty.notes = true;
                self.rebuild_results();
            }
            NotesEvent::Loaded(note) => {
                let note = *note;
                upsert_note(&mut self.notes, covenant_core::notes::to_note_meta(&note));
                self.dirty.notes = true;
            }
            NotesEvent::Saved(meta) => {
                upsert_note(&mut self.notes, *meta);
                self.dirty.notes = true;
                self.rebuild_results();
            }
            NotesEvent::Deleted(id) => {
                self.notes.retain(|note| note.id != id);
                self.dirty.notes = true;
                self.rebuild_results();
            }
            NotesEvent::Meeting(_) | NotesEvent::RecapDelta { .. } => {
                // Meetings are not ported yet; the dispatcher reports
                // NOT_IMPLEMENTED before any of these can be emitted.
            }
            NotesEvent::Error(error) => self.fail(error),
        }
    }

    fn apply_paste(&mut self, event: PasteEvent) {
        match event {
            PasteEvent::Listed(items) => {
                self.paste = items;
                self.dirty.paste = true;
            }
            PasteEvent::Changed => {
                self.dirty.paste = true;
                self.pending.push(AppCommand::Paste(PasteCommand::List {
                    query: None,
                    limit: 200,
                }));
            }
            PasteEvent::Detail(_) => {}
            PasteEvent::Captured(_) => {
                self.dirty.paste = true;
            }
            PasteEvent::Error(error) => self.fail(error),
        }
    }

    /// Rebuilds the launcher rows from the current query and data.
    pub fn rebuild_results(&mut self) {
        let outcome = {
            let context = SearchContext {
                preprompts: &self.preprompts,
                apps: &self.apps,
                tasks: &self.tasks,
                notes: &self.notes,
            };
            search::build(&self.query, self.mode, self.palette, &context)
        };
        self.search.set(outcome);
        self.dirty.results = true;
    }

    /// Typing in the composer.
    pub fn on_query_edited(&mut self, text: &str) {
        self.query = text.to_string();
        self.rebuild_results();
    }

    /// `Tab` / `Alt+T` / the toolbar terminal button.
    pub fn toggle_mode(&mut self) {
        self.mode = self.mode.toggled();
        self.palette = false;
        self.dirty.mode = true;
        if self.mode == EditorMode::Terminal {
            self.pending
                .push(AppCommand::Terminal(TerminalCommand::Start {
                    session_id: None,
                }));
            self.status = "Terminal".to_string();
        } else {
            self.status.clear();
        }
        self.dirty.status = true;
        self.rebuild_results();
    }

    /// `Ctrl+K`.
    pub fn open_palette(&mut self) {
        self.palette = true;
        self.mode = EditorMode::Ai;
        self.dirty.mode = true;
        self.rebuild_results();
    }

    /// Arrow navigation in the results panel.
    pub fn move_selection(&mut self, delta: i32) {
        self.search.move_selection(delta);
        self.dirty.results = true;
    }

    /// Selects a row by id (mouse click).
    pub fn select_row(&mut self, id: &str) -> bool {
        let found = self.search.select_id(id).is_some();
        if found {
            self.dirty.results = true;
        }
        found
    }

    /// Enter / row click.
    pub fn submit(&mut self, bus: &CommandBus) {
        match self.search.route {
            Route::Terminal => self.submit_terminal(bus),
            Route::Preprompts | Route::Mentions => match self.search.activate_selected() {
                Some(action) => self.activate(action, bus),
                None => self.send_message(bus),
            },
            Route::Commands => {
                if let Some(action) = self.search.activate_selected() {
                    self.activate(action, bus);
                }
            }
            Route::Ai => match self.search.activate_selected() {
                Some(Activated::Submit) | None => self.send_message(bus),
                Some(action) => self.activate(action, bus),
            },
        }
    }

    /// Activates the row carrying `id`, then performs its action.
    pub fn activate_row(&mut self, id: &str, bus: &CommandBus) {
        if !self.select_row(id) {
            return;
        }
        if let Some(action) = self.search.activate_selected() {
            self.activate(action, bus);
        }
    }

    fn submit_terminal(&mut self, bus: &CommandBus) {
        let command = self.query.trim().to_string();
        if command.is_empty() {
            return;
        }
        let session_id = self.terminal_session.clone().unwrap_or_default();
        bus.send(AppCommand::Terminal(TerminalCommand::Run {
            session_id,
            command: command.clone(),
        }));
        self.query.clear();
        self.dirty.query = true;
    }

    fn activate(&mut self, action: Activated, bus: &CommandBus) {
        match action {
            Activated::Submit => self.send_message(bus),
            Activated::Command(command) => self.run_command(command, bus),
            Activated::InsertPreprompt(id) | Activated::InsertMention(id) => {
                if let Some(preprompt) = self.preprompts.iter().find(|preprompt| preprompt.id == id)
                {
                    self.query = preprompt.content.clone();
                    self.palette = false;
                    self.dirty.query = true;
                    self.rebuild_results();
                }
            }
            Activated::Task(id) => {
                if let Some(task) = self.tasks.iter().find(|task| task.id == id) {
                    let done = !task.done;
                    bus.send(AppCommand::Tasks(TasksCommand::Toggle {
                        id: id.clone(),
                        done,
                    }));
                }
            }
            Activated::Note(id) => {
                bus.send(AppCommand::Notes(NotesCommand::Load(id)));
                self.not_implemented(
                    "notes.open",
                    "The notes surface is not ported to Slint yet.",
                );
            }
            Activated::App { path, arguments } => {
                self.not_implemented(
                    "launcher.launch",
                    format!(
                        "Launching {path}{} needs covenant-platform (not ported yet).",
                        arguments
                            .map(|arguments| format!(" {arguments}"))
                            .unwrap_or_default()
                    ),
                );
            }
        }
    }

    fn run_command(&mut self, command: CommandId, bus: &CommandBus) {
        match command {
            CommandId::OpenSettings => {
                bus.send(AppCommand::Window(
                    covenant_core::protocol::WindowCommand::OpenSettings,
                ));
            }
            CommandId::NewChat | CommandId::ClearConversation => self.start_new_conversation(),
            CommandId::ToggleTerminal => self.toggle_mode(),
            CommandId::OpenTasks => {
                bus.send(AppCommand::Tasks(TasksCommand::List));
                self.not_implemented("tasks.open", "The tasks popup is not ported to Slint yet.");
            }
            CommandId::OpenNotes => {
                bus.send(AppCommand::Notes(NotesCommand::List));
                self.not_implemented(
                    "notes.open",
                    "The notes surface is not ported to Slint yet.",
                );
            }
            CommandId::OpenPaste => {
                bus.send(AppCommand::Paste(PasteCommand::OpenManager));
            }
            CommandId::OpenCode => {
                self.not_implemented("code.open", "Covenant Code is not ported to Slint yet.");
            }
            CommandId::CancelStream => self.cancel_streams(bus),
            CommandId::Quit => {
                bus.send(AppCommand::Quit);
            }
        }
    }

    /// Cancels every running answer (`Esc`, "Stop generating").
    pub fn cancel_streams(&mut self, bus: &CommandBus) {
        for stream_id in self.streams.keys() {
            bus.send(AppCommand::Chat(ChatCommand::Cancel(stream_id.clone())));
        }
    }

    /// Sends the composer text to the chat backend.
    fn send_message(&mut self, bus: &CommandBus) {
        let text = self.query.trim().to_string();
        if text.is_empty() {
            return;
        }
        let now = covenant_store::now_ms();
        self.messages.push(ChatMessage {
            id: Uuid::new_v4().to_string(),
            role: ChatRole::User,
            content: text,
            created_at: now,
            reasoning: None,
            reasoning_title: None,
            steps: None,
            usage: None,
            model: None,
            sources: None,
            stopped: None,
            images: None,
            parts: None,
        });

        let stream_id = Uuid::new_v4().to_string();
        let model = self.config.active_chat_model();
        self.streams
            .insert(stream_id.clone(), StreamBuffer::new(&model));

        let request = ChatRequest {
            stream_id: stream_id.clone(),
            conversation_id: self.active_id.clone(),
            messages: self.messages.clone(),
            model,
            provider: self.config.chat_provider.as_str().to_string(),
            system_prompt: None,
            reasoning_effort: Some(self.config.reasoning_effort.clone()),
            web_search: self.config.enable_web_search,
            generative_ui: self.config.enable_generative_ui,
            terminal_session_id: None,
            mcp_servers: self.config.mcp_servers.clone(),
        };
        bus.send(AppCommand::Chat(ChatCommand::Stream(Box::new(request))));

        self.query.clear();
        self.palette = false;
        self.search.clear();
        self.dirty.query = true;
        self.dirty.chat = true;
        self.dirty.results = true;
    }

    /// Re-sends a user message: the transcript is truncated at that message so
    /// the retry replaces the previous answer.
    pub fn retry(&mut self, message_id: &str, bus: &CommandBus) {
        let index = self
            .messages
            .iter()
            .position(|message| message.id == message_id && message.role == ChatRole::User)
            .or_else(|| {
                self.messages
                    .iter()
                    .rposition(|message| message.role == ChatRole::User)
            });
        let Some(index) = index else {
            return;
        };
        let content = self.messages[index].content.clone();
        self.messages.truncate(index);
        self.query = content;
        self.send_message(bus);
    }

    /// Starts an empty conversation (`New chat`).
    pub fn start_new_conversation(&mut self) {
        self.active_id = None;
        self.messages.clear();
        self.query.clear();
        self.surfaces.clear();
        self.palette = false;
        self.search.clear();
        self.dirty.chat = true;
        self.dirty.query = true;
        self.dirty.results = true;
        self.dirty.conversations = true;
    }

    /// Drops a finished stream into the transcript and persists the thread.
    fn finish_stream(
        &mut self,
        stream_id: &str,
        content: Option<String>,
        usage: Option<ChatUsage>,
        model: Option<String>,
        stopped: bool,
    ) {
        let Some(buffer) = self.streams.remove(stream_id) else {
            if let Some(content) = content {
                self.push_assistant(content, None, usage, model, stopped);
            }
            return;
        };
        let content = content.unwrap_or_else(|| buffer.content.clone());
        self.push_assistant(content, Some(buffer), usage, model, stopped);
    }

    fn push_assistant(
        &mut self,
        content: String,
        buffer: Option<StreamBuffer>,
        usage: Option<ChatUsage>,
        model: Option<String>,
        stopped: bool,
    ) {
        let buffer = buffer.unwrap_or_default();
        let message = ChatMessage {
            id: Uuid::new_v4().to_string(),
            role: ChatRole::Assistant,
            content,
            created_at: covenant_store::now_ms(),
            reasoning: (!buffer.reasoning.is_empty()).then_some(buffer.reasoning),
            reasoning_title: buffer.reasoning_title,
            steps: None,
            usage: usage.or(buffer.usage),
            model: model.or(buffer.model),
            sources: buffer.sources,
            stopped: stopped.then_some(true),
            images: None,
            parts: None,
        };
        self.messages.push(message);
        self.dirty.chat = true;
        self.persist_active_conversation();
    }

    fn persist_active_conversation(&mut self) {
        let now = covenant_store::now_ms();
        let id = match self.active_id.clone() {
            Some(id) => id,
            None => {
                let id = Uuid::new_v4().to_string();
                self.active_id = Some(id.clone());
                id
            }
        };
        let title = title_from_messages(&self.messages);
        let created_at = self
            .conversations
            .iter()
            .find(|conversation| conversation.id == id)
            .map(|conversation| conversation.created_at)
            .unwrap_or(now);
        let conversation = ChatConversation {
            id: id.clone(),
            title,
            created_at,
            updated_at: now,
            messages: self.messages.clone(),
            system_prompt: None,
            terminal_session_id: None,
        };
        self.conversations
            .retain(|existing| existing.id != conversation.id);
        self.conversations.insert(0, conversation.clone());
        self.conversations
            .sort_by_key(|conversation| std::cmp::Reverse(conversation.updated_at));
        self.dirty.conversations = true;
        self.pending
            .push(AppCommand::Chat(ChatCommand::SaveConversation(Box::new(
                conversation,
            ))));
    }

    /// Expires the toast; returns true when the view must be refreshed.
    pub fn tick(&mut self, now: Instant) -> bool {
        let expired = self
            .toast
            .as_ref()
            .is_some_and(|toast| toast.is_expired(now));
        if expired {
            self.toast = None;
            self.dirty.toast = true;
        }
        expired
    }

    /// Records an error banner and a toast.
    pub fn fail(&mut self, error: UiError) {
        self.status = error.message.clone();
        self.toast = Some(ActiveToast {
            toast: covenant_core::protocol::Toast {
                message: error.message.clone(),
                kind: covenant_core::protocol::ToastKind::Error,
                xp: None,
            },
            shown_at: Instant::now(),
            duration: TOAST_DURATION,
        });
        self.banner = Some(error);
        self.dirty.status = true;
        self.dirty.toast = true;
    }

    /// Reports a feature that is not ported yet (no `todo!()` anywhere).
    pub fn not_implemented(&mut self, code: &str, message: impl Into<String>) {
        self.fail(UiError::new("NOT_IMPLEMENTED", message));
        tracing::info!(code, "feature not ported");
    }

    /// The transcript the chat surface paints: persisted messages plus the
    /// in-flight answer, which stays "streaming" until `Done`.
    pub fn view_messages(&self) -> Vec<ChatMessage> {
        let mut messages = self.messages.clone();
        for (stream_id, buffer) in &self.streams {
            messages.push(ChatMessage {
                id: format!("stream:{stream_id}"),
                role: ChatRole::Assistant,
                content: buffer.content.clone(),
                created_at: 0,
                reasoning: (!buffer.reasoning.is_empty()).then_some(buffer.reasoning.clone()),
                reasoning_title: buffer.reasoning_title.clone(),
                steps: None,
                usage: buffer.usage.clone(),
                model: buffer.model.clone(),
                sources: buffer.sources.clone(),
                stopped: None,
                images: None,
                parts: None,
            });
        }
        messages
    }
}

fn upsert_note(notes: &mut Vec<NoteMeta>, meta: NoteMeta) {
    match notes.iter_mut().find(|note| note.id == meta.id) {
        Some(existing) => *existing = meta,
        None => notes.push(meta),
    }
    sort_note_metas(notes);
}

/// `New chat` until the first user message gives a 60-character title.
pub(crate) fn title_from_messages(messages: &[ChatMessage]) -> String {
    let prompt = messages
        .iter()
        .find(|message| message.role == ChatRole::User)
        .map(|message| message.content.trim())
        .unwrap_or_default();
    if prompt.is_empty() {
        return DEFAULT_CONVERSATION_TITLE.to_string();
    }
    let count = prompt.chars().count();
    if count <= 60 {
        return prompt.to_string();
    }
    let title: String = prompt.chars().take(60).collect();
    format!("{}…", title.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::protocol::{AppEvent, ToastKind, WindowEvent};

    fn state() -> AppState {
        AppState::new(
            AppConfig::default(),
            StoreDocument::default(),
            Vec::new(),
            Vec::new(),
        )
    }

    fn user(text: &str) -> ChatMessage {
        ChatMessage {
            id: "u1".into(),
            role: ChatRole::User,
            content: text.into(),
            created_at: 1,
            reasoning: None,
            reasoning_title: None,
            steps: None,
            usage: None,
            model: None,
            sources: None,
            stopped: None,
            images: None,
            parts: None,
        }
    }

    #[test]
    fn title_falls_back_to_the_first_prompt() {
        assert_eq!(title_from_messages(&[]), DEFAULT_CONVERSATION_TITLE);
        assert_eq!(
            title_from_messages(&[user("  Fix the build  ")]),
            "Fix the build"
        );
        let long = "a".repeat(80);
        let title = title_from_messages(&[user(&long)]);
        assert_eq!(title.chars().count(), 61);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn deltas_accumulate_until_done() {
        let mut state = state();
        state.apply_event(AppEvent::Chat(ChatEvent::Delta {
            stream_id: "s".into(),
            delta: "Hel".into(),
        }));
        state.apply_event(AppEvent::Chat(ChatEvent::Delta {
            stream_id: "s".into(),
            delta: "lo".into(),
        }));
        assert_eq!(
            state.streams.get("s").map(|b| b.content.as_str()),
            Some("Hello")
        );
        assert!(state.busy());
        assert_eq!(state.view_messages().len(), 1);

        state.apply_event(AppEvent::Chat(ChatEvent::Done {
            stream_id: "s".into(),
            usage: None,
            model: Some("gpt-6-luna".into()),
            stopped: false,
        }));
        assert!(!state.busy());
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].content, "Hello");
        assert_eq!(state.messages[0].model.as_deref(), Some("gpt-6-luna"));
        // The conversation was created and queued for persistence.
        assert!(state.active_id.is_some());
        assert!(state
            .take_pending()
            .iter()
            .any(|command| matches!(command, AppCommand::Chat(ChatCommand::SaveConversation(_)))));
    }

    #[test]
    fn titles_reply_updates_the_conversation() {
        let mut state = state();
        state.conversations.push(ChatConversation {
            id: "c1".into(),
            title: "New chat".into(),
            created_at: 1,
            updated_at: 1,
            messages: Vec::new(),
            system_prompt: None,
            terminal_session_id: None,
        });
        state.apply_event(AppEvent::Chat(ChatEvent::Completed {
            stream_id: "title:c1".into(),
            content: "Build fixes".into(),
        }));
        assert_eq!(state.conversations[0].title, "Build fixes");
    }

    #[test]
    fn errors_finish_the_stream_and_show_a_banner() {
        let mut state = state();
        state.streams.insert("s".into(), StreamBuffer::new("m"));
        state.apply_event(AppEvent::Chat(ChatEvent::Error {
            stream_id: "s".into(),
            error: "boom".into(),
        }));
        assert!(state.banner.is_some());
        assert!(!state.busy());
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].stopped, Some(true));
    }

    #[test]
    fn notes_and_paste_lists_replace_their_snapshot() {
        let mut state = state();
        state.apply_event(AppEvent::Paste(PasteEvent::Changed));
        assert!(state
            .take_pending()
            .iter()
            .any(|command| matches!(command, AppCommand::Paste(PasteCommand::List { .. }))));

        state.apply_event(AppEvent::Notes(NotesEvent::Deleted("n1".into())));
        assert!(state.notes.is_empty());
    }

    #[test]
    fn typing_rebuilds_the_rows() {
        let mut state = state();
        state.on_query_edited("> quit");
        assert_eq!(state.search.route, Route::Commands);
        assert_eq!(state.search.rows[0].id, "cmd:quit");
        state.on_query_edited("");
        assert!(state.search.rows.is_empty());
    }

    #[test]
    fn palette_and_terminal_modes() {
        let mut state = state();
        state.open_palette();
        assert!(state.palette);
        assert_eq!(state.search.rows.len(), search::COMMANDS.len());

        state.toggle_mode();
        assert_eq!(state.mode, EditorMode::Terminal);
        assert!(state.search.rows.is_empty());
        assert!(state
            .take_pending()
            .iter()
            .any(|command| matches!(command, AppCommand::Terminal(TerminalCommand::Start { .. }))));
    }

    #[test]
    fn toast_expires() {
        let mut state = state();
        state.apply_event(AppEvent::Toast(covenant_core::protocol::Toast {
            message: "hi".into(),
            kind: ToastKind::Info,
            xp: None,
        }));
        assert!(state.toast.is_some());
        let later = Instant::now() + TOAST_DURATION + Duration::from_millis(1);
        assert!(state.tick(later));
        assert!(state.toast.is_none());
        assert!(!state.tick(later));
    }

    #[test]
    fn hiding_resets_the_composer() {
        let mut state = state();
        state.query = "hello".into();
        state.apply_event(AppEvent::Window(WindowEvent::Hidden));
        assert!(state.query.is_empty());
        assert!(state.search.rows.is_empty());
    }

    #[test]
    fn starting_a_new_conversation_clears_the_thread() {
        let mut state = state();
        state.messages.push(user("hi"));
        state.active_id = Some("c1".into());
        state.start_new_conversation();
        assert!(state.messages.is_empty());
        assert!(state.active_id.is_none());
    }
}
