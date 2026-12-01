//! Command-bar routing and result ranking.
//!
//! The Electron bar has one input and several panels behind it
//! (`docs/rust-port/04-ux-flows-audit.md` §2.4-2.6): the AI composer, the
//! fuzzy launcher, the `@instruction` mentions and the terminal. The native
//! bar adds two explicit prefixes so every panel is reachable without a popup:
//!
//! | Input            | Route        | Panel                                    |
//! |------------------|--------------|------------------------------------------|
//! | `> settings`     | [`Route::Commands`]   | app commands (settings, new chat, quit) |
//! | `/ shorter`      | [`Route::Preprompts`] | saved instructions, insert on Enter     |
//! | `@ review`       | [`Route::Mentions`]   | same list, mention insertion            |
//! | anything else    | [`Route::Ai`]         | apps (fuzzy) → tasks/notes → AI row     |
//! | terminal mode    | [`Route::Terminal`]   | no rows; Enter writes to the shell      |
//!
//! `Ctrl+K` opens the command palette: it forces [`Route::Commands`] and the
//! whole input becomes the filter, so the list is reachable with a shortcut.
//!
//! Ranking must match the renderer bit for bit, so scoring delegates to
//! [`covenant_core::launcher`] (`scoreMatch`, `rankLauncherItems`,
//! `MIN_MATCH_SCORE`). The UI never ranks; it renders the rows this module
//! produces.

use covenant_core::launcher::{normalize_text, rank_launcher_items, score_match, LauncherItem};
use covenant_core::notes::NoteMeta;
use covenant_core::preprompt::Preprompt;
use covenant_core::tasks::Task;
use covenant_ui::model::result_row;
use covenant_ui::ResultRow;

/// Lowest score a row needs to be listed for a non-empty filter.
///
/// The launcher uses [`covenant_core::launcher::MIN_MATCH_SCORE`] (120) so the
/// AI row always wins a weak app match; the panels here list strict matches
/// (substring tier = 600) and keep a lower floor for the command palette
/// (subsequence tier starts at 60).
const PANEL_MIN_SCORE: f64 = 600.0;
/// Command titles accept loose subsequence matches (`Open Settings` ← `opst`).
const COMMAND_MIN_SCORE: f64 = 60.0;
/// Installed apps shown above the AI row (same as `rankLauncherItems(..., 6)`).
const MAX_APP_ROWS: usize = 6;
/// Tasks and notes shown in the launcher panel.
const MAX_SIDE_ROWS: usize = 3;

/// Which editor the bar is in (`mode` property, `Tab` toggles it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditorMode {
    /// Chat / launcher.
    #[default]
    Ai,
    /// Terminal input; the composer text goes to the active shell.
    Terminal,
}

impl EditorMode {
    /// The `mode` Slint property value.
    pub fn as_str(self) -> &'static str {
        match self {
            EditorMode::Ai => "chat",
            EditorMode::Terminal => "terminal",
        }
    }

    /// `Tab` / `Alt+T` flip.
    pub fn toggled(self) -> Self {
        match self {
            EditorMode::Ai => EditorMode::Terminal,
            EditorMode::Terminal => EditorMode::Ai,
        }
    }
}

/// The panel the current input routes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Ai,
    Terminal,
    Commands,
    Preprompts,
    Mentions,
}

/// A recognised leading character.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prefix {
    Commands,
    Preprompts,
    Mentions,
}

impl Prefix {
    /// The character as typed.
    pub fn as_char(self) -> char {
        match self {
            Prefix::Commands => '>',
            Prefix::Preprompts => '/',
            Prefix::Mentions => '@',
        }
    }
}

/// A query split into route + filter text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedQuery<'a> {
    pub route: Route,
    pub text: &'a str,
    pub prefix: Option<Prefix>,
    /// True when `Ctrl+K` forced the command palette.
    pub palette: bool,
}

/// Splits `query` into a route and its filter text.
pub fn parse(query: &str, mode: EditorMode, palette: bool) -> ParsedQuery<'_> {
    if mode == EditorMode::Terminal {
        return ParsedQuery {
            route: Route::Terminal,
            text: query,
            prefix: None,
            palette: false,
        };
    }
    if palette {
        return ParsedQuery {
            route: Route::Commands,
            text: query.trim_start(),
            prefix: None,
            palette: true,
        };
    }
    let mut chars = query.chars();
    let first = chars.next();
    let rest = chars.as_str();
    match first {
        Some('>') => ParsedQuery {
            route: Route::Commands,
            text: rest.trim_start(),
            prefix: Some(Prefix::Commands),
            palette: false,
        },
        Some('/') => ParsedQuery {
            route: Route::Preprompts,
            text: rest.trim_start(),
            prefix: Some(Prefix::Preprompts),
            palette: false,
        },
        Some('@') => ParsedQuery {
            route: Route::Mentions,
            text: rest.trim_start(),
            prefix: Some(Prefix::Mentions),
            palette: false,
        },
        _ => ParsedQuery {
            route: Route::Ai,
            text: query,
            prefix: None,
            palette: false,
        },
    }
}

/// Everything the bar can search over. All slices are borrowed from
/// [`crate::state::AppState`], so building rows never touches a store.
#[derive(Debug, Default)]
pub struct SearchContext<'a> {
    pub preprompts: &'a [Preprompt],
    pub apps: &'a [LauncherItem],
    pub tasks: &'a [Task],
    pub notes: &'a [NoteMeta],
}

/// A routed query with its rows.
#[derive(Debug, Default)]
pub struct SearchOutcome {
    pub route: Route,
    pub rows: Vec<ResultRow>,
}

impl Default for Route {
    fn default() -> Self {
        Route::Ai
    }
}

/// Routes `query` and builds the rows the results panel paints.
pub fn build(
    query: &str,
    mode: EditorMode,
    palette: bool,
    context: &SearchContext<'_>,
) -> SearchOutcome {
    let parsed = parse(query, mode, palette);
    let rows = match parsed.route {
        Route::Terminal => Vec::new(),
        Route::Commands => command_rows(parsed.text),
        Route::Preprompts => preprompt_rows(context.preprompts, parsed.text, "preprompt"),
        Route::Mentions => preprompt_rows(context.preprompts, parsed.text, "mention"),
        Route::Ai => ai_rows(parsed.text, context),
    };
    SearchOutcome {
        route: parsed.route,
        rows,
    }
}

/// One entry of the `>` palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandId {
    OpenSettings,
    NewChat,
    ToggleTerminal,
    OpenTasks,
    OpenNotes,
    OpenPaste,
    OpenCode,
    ClearConversation,
    CancelStream,
    Quit,
}

impl CommandId {
    /// Stable id used in row ids and the IPC map.
    pub const fn key(self) -> &'static str {
        match self {
            CommandId::OpenSettings => "open-settings",
            CommandId::NewChat => "new-chat",
            CommandId::ToggleTerminal => "toggle-terminal",
            CommandId::OpenTasks => "open-tasks",
            CommandId::OpenNotes => "open-notes",
            CommandId::OpenPaste => "open-paste",
            CommandId::OpenCode => "open-code",
            CommandId::ClearConversation => "clear-conversation",
            CommandId::CancelStream => "cancel-stream",
            CommandId::Quit => "quit",
        }
    }

    /// Parses a row id back.
    pub fn from_key(key: &str) -> Option<Self> {
        Some(match key {
            "open-settings" => CommandId::OpenSettings,
            "new-chat" => CommandId::NewChat,
            "toggle-terminal" => CommandId::ToggleTerminal,
            "open-tasks" => CommandId::OpenTasks,
            "open-notes" => CommandId::OpenNotes,
            "open-paste" => CommandId::OpenPaste,
            "open-code" => CommandId::OpenCode,
            "clear-conversation" => CommandId::ClearConversation,
            "cancel-stream" => CommandId::CancelStream,
            "quit" => CommandId::Quit,
            _ => return None,
        })
    }
}

/// A command listed by the palette.
#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    pub id: CommandId,
    pub title: &'static str,
    pub subtitle: &'static str,
    /// Icon name from `icons.slint`.
    pub icon: &'static str,
    pub badge: &'static str,
}

/// Every palette entry, in default display order.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        id: CommandId::NewChat,
        title: "New chat",
        subtitle: "Start a fresh conversation",
        icon: "plus",
        badge: "",
    },
    CommandSpec {
        id: CommandId::OpenSettings,
        title: "Open settings",
        subtitle: "Providers, shortcuts, appearance",
        icon: "settings",
        badge: "Ctrl+,",
    },
    CommandSpec {
        id: CommandId::ToggleTerminal,
        title: "Toggle terminal",
        subtitle: "Send commands to the active shell",
        icon: "terminal",
        badge: "Tab",
    },
    CommandSpec {
        id: CommandId::OpenTasks,
        title: "Open tasks",
        subtitle: "Task list and XP",
        icon: "check",
        badge: "Alt+L",
    },
    CommandSpec {
        id: CommandId::OpenNotes,
        title: "Open notes",
        subtitle: "Notes and meeting recaps",
        icon: "note",
        badge: "Alt+N",
    },
    CommandSpec {
        id: CommandId::OpenPaste,
        title: "Open clipboard history",
        subtitle: "Paste manager",
        icon: "clipboard",
        badge: "Alt+V",
    },
    CommandSpec {
        id: CommandId::OpenCode,
        title: "Open Covenant Code",
        subtitle: "OpenCode sessions",
        icon: "code",
        badge: "Alt+C",
    },
    CommandSpec {
        id: CommandId::ClearConversation,
        title: "Clear conversation",
        subtitle: "Leave the current thread",
        icon: "trash",
        badge: "",
    },
    CommandSpec {
        id: CommandId::CancelStream,
        title: "Stop generating",
        subtitle: "Cancel the running answer",
        icon: "stop",
        badge: "Esc",
    },
    CommandSpec {
        id: CommandId::Quit,
        title: "Quit Covenant",
        subtitle: "Close the application",
        icon: "x",
        badge: "",
    },
];

/// What activating a row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activated {
    /// Send the current query to the model.
    Submit,
    /// Launch an installed application.
    App {
        path: String,
        arguments: Option<String>,
    },
    /// Run a palette command.
    Command(CommandId),
    /// Insert a saved instruction into the composer.
    InsertPreprompt(String),
    /// Insert an `@mention` into the composer.
    InsertMention(String),
    /// Toggle a task.
    Task(String),
    /// Open a note.
    Note(String),
}

/// Result rows plus the keyboard selection.
#[derive(Debug, Default)]
pub struct SearchState {
    pub route: Route,
    pub rows: Vec<ResultRow>,
    pub selected: usize,
}

impl SearchState {
    /// Replaces the rows and resets the selection to the first result.
    pub fn set(&mut self, outcome: SearchOutcome) {
        self.route = outcome.route;
        self.rows = outcome.rows;
        self.selected = 0;
        self.refresh_flags();
    }

    /// Clears every row (terminal mode, empty query).
    pub fn clear(&mut self) {
        self.route = Route::Ai;
        self.rows.clear();
        self.selected = 0;
    }

    /// Moves the selection by `delta`, clamped to the list bounds.
    pub fn move_selection(&mut self, delta: i32) {
        if self.rows.is_empty() {
            self.selected = 0;
            return;
        }
        let last = self.rows.len().saturating_sub(1) as i32;
        let next = (self.selected as i32 + delta).clamp(0, last);
        if next as usize != self.selected {
            self.selected = next as usize;
            self.refresh_flags();
        }
    }

    /// Selects one row by index.
    pub fn select(&mut self, index: usize) {
        self.selected = index.min(self.rows.len().saturating_sub(1));
        self.refresh_flags();
    }

    /// Selects the row carrying `id`, if present.
    pub fn select_id(&mut self, id: &str) -> Option<usize> {
        let index = self.rows.iter().position(|row| row.id == id)?;
        self.select(index);
        Some(index)
    }

    /// The highlighted row.
    pub fn selected_row(&self) -> Option<&ResultRow> {
        self.rows.get(self.selected)
    }

    /// What Enter does for the highlighted row.
    pub fn activate_selected(&self) -> Option<Activated> {
        self.selected_row().and_then(activated)
    }

    fn refresh_flags(&mut self) {
        for (index, row) in self.rows.iter_mut().enumerate() {
            row.selected = index == self.selected;
        }
    }
}

/// Maps a row back to the action it represents.
pub fn activated(row: &ResultRow) -> Option<Activated> {
    let id = row.id.as_str();
    match row.kind.as_str() {
        "ai" => Some(Activated::Submit),
        "app" => id.strip_prefix("app:").map(|path| Activated::App {
            path: path.to_string(),
            arguments: None,
        }),
        "task" => id
            .strip_prefix("task:")
            .map(|task| Activated::Task(task.to_string())),
        "note" => id
            .strip_prefix("note:")
            .map(|note| Activated::Note(note.to_string())),
        "preprompt" => id
            .strip_prefix("preprompt:")
            .map(|preprompt| Activated::InsertPreprompt(preprompt.to_string())),
        "mention" => id
            .strip_prefix("mention:")
            .map(|preprompt| Activated::InsertMention(preprompt.to_string())),
        "command" => id
            .strip_prefix("cmd:")
            .and_then(CommandId::from_key)
            .map(Activated::Command),
        _ => None,
    }
}

fn command_rows(filter: &str) -> Vec<ResultRow> {
    let normalized = normalize_text(filter);
    let mut scored: Vec<(f64, usize, &CommandSpec)> = Vec::new();
    for (index, spec) in COMMANDS.iter().enumerate() {
        let score = if normalized.is_empty() {
            0.0
        } else {
            let title = score_match(&normalized, &normalize_text(spec.title));
            let subtitle = score_match(&normalized, &normalize_text(spec.subtitle)) * 0.6;
            title.max(subtitle)
        };
        if normalized.is_empty() || score >= COMMAND_MIN_SCORE {
            scored.push((score, index, spec));
        }
    }
    // Stable: equal scores keep the declaration order (and the UI order).
    scored.sort_by(|left, right| right.0.total_cmp(&left.0).then(left.1.cmp(&right.1)));
    scored
        .into_iter()
        .map(|(_, _, spec)| {
            result_row(
                format!("cmd:{}", spec.id.key()),
                "command",
                spec.title,
                spec.subtitle,
                spec.badge,
                spec.icon,
                false,
            )
        })
        .collect()
}

fn preprompt_rows(preprompts: &[Preprompt], filter: &str, kind: &str) -> Vec<ResultRow> {
    let normalized = normalize_text(filter);
    let mut scored: Vec<(f64, usize, &Preprompt)> = Vec::new();
    for (index, preprompt) in preprompts.iter().enumerate() {
        let score = if normalized.is_empty() {
            0.0
        } else {
            let title = score_match(&normalized, &normalize_text(&preprompt.title));
            let content = score_match(&normalized, &normalize_text(&preprompt.content)) * 0.6;
            title.max(content)
        };
        if normalized.is_empty() || score >= COMMAND_MIN_SCORE {
            scored.push((score, index, preprompt));
        }
    }
    if !normalized.is_empty() {
        scored.sort_by(|left, right| {
            right
                .0
                .total_cmp(&left.0)
                .then_with(|| left.2.title.cmp(&right.2.title))
                .then(left.1.cmp(&right.1))
        });
    }
    scored
        .into_iter()
        .map(|(_, _, preprompt)| {
            result_row(
                format!("{kind}:{}", preprompt.id),
                kind,
                preprompt.title.clone(),
                preview(&preprompt.content, 80),
                if kind == "mention" { "@" } else { "/" },
                "sparkles",
                false,
            )
        })
        .collect()
}

fn ai_rows(query: &str, context: &SearchContext<'_>) -> Vec<ResultRow> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<ResultRow> = Vec::new();

    for item in rank_launcher_items(trimmed, context.apps, MAX_APP_ROWS) {
        rows.push(app_row(&item));
    }
    rows.extend(task_rows(trimmed, context.tasks));
    rows.extend(note_rows(trimmed, context.notes));

    // Always last: the renderer's "ask AI" fallback row.
    rows.push(result_row(
        "chat:submit",
        "ai",
        trimmed,
        "Ask Covenant",
        "AI",
        "sparkles",
        false,
    ));
    rows
}

fn app_row(item: &LauncherItem) -> ResultRow {
    let path = item
        .app
        .as_ref()
        .map(|app| app.path.clone())
        .unwrap_or_default();
    result_row(
        format!("app:{path}"),
        "app",
        item.title.clone(),
        item.subtitle.clone().unwrap_or_else(|| path.clone()),
        "APP",
        "app",
        false,
    )
}

fn task_rows(query: &str, tasks: &[Task]) -> Vec<ResultRow> {
    let normalized = normalize_text(query);
    let mut matches: Vec<(f64, &Task)> = tasks
        .iter()
        .filter(|task| !task.done)
        .filter_map(|task| {
            let score = score_match(&normalized, &normalize_text(&task.title));
            (score >= PANEL_MIN_SCORE).then_some((score, task))
        })
        .collect();
    matches.sort_by(|left, right| right.0.total_cmp(&left.0));
    matches
        .into_iter()
        .take(MAX_SIDE_ROWS)
        .map(|(_, task)| {
            let subtitle = match task.xp_reward {
                Some(xp) => format!("Task · +{xp} XP"),
                None => "Task".to_string(),
            };
            result_row(
                format!("task:{}", task.id),
                "task",
                task.title.clone(),
                subtitle,
                "TODO",
                "check",
                false,
            )
        })
        .collect()
}

fn note_rows(query: &str, notes: &[NoteMeta]) -> Vec<ResultRow> {
    let normalized = normalize_text(query);
    let mut matches: Vec<(f64, &NoteMeta)> = notes
        .iter()
        .filter_map(|note| {
            let title = score_match(&normalized, &normalize_text(&note.title));
            let preview = score_match(&normalized, &normalize_text(&note.preview)) * 0.6;
            let score = title.max(preview);
            (score >= PANEL_MIN_SCORE).then_some((score, note))
        })
        .collect();
    matches.sort_by(|left, right| right.0.total_cmp(&left.0));
    matches
        .into_iter()
        .take(MAX_SIDE_ROWS)
        .map(|(_, note)| {
            result_row(
                format!("note:{}", note.id),
                "note",
                note.title.clone(),
                preview(&note.preview, 80),
                "NOTE",
                "note",
                false,
            )
        })
        .collect()
}

fn preview(text: &str, max_chars: usize) -> String {
    let flattened = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.chars().count() <= max_chars {
        return flattened;
    }
    let truncated: String = flattened.chars().take(max_chars).collect();
    format!("{truncated}…")
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::launcher::{LauncherAppPayload, LauncherItemKind};
    use covenant_core::notes::NoteKind;
    use covenant_core::tasks::TaskTier;

    fn preprompt(id: &str, title: &str, content: &str) -> Preprompt {
        Preprompt {
            id: id.to_string(),
            title: title.to_string(),
            content: content.to_string(),
        }
    }

    fn task(id: &str, title: &str) -> Task {
        Task {
            id: id.to_string(),
            title: title.to_string(),
            done: false,
            created_at: 0,
            evaluating: None,
            tier: Some(TaskTier::Easy),
            xp_reward: Some(50),
            estimated_minutes: Some(10),
            category_tag: None,
            action_type: None,
            rationale: None,
        }
    }

    fn note(id: &str, title: &str, preview: &str) -> NoteMeta {
        NoteMeta {
            id: id.to_string(),
            title: title.to_string(),
            created_at: 0,
            updated_at: 0,
            pinned: false,
            tags: Vec::new(),
            kind: NoteKind::Note,
            preview: preview.to_string(),
            meeting_status: None,
            meeting_duration_ms: None,
            meeting_segment_count: None,
        }
    }

    fn app(title: &str, path: &str) -> LauncherItem {
        LauncherItem {
            id: path.to_string(),
            kind: LauncherItemKind::App,
            title: title.to_string(),
            subtitle: None,
            icon_base64: None,
            score: 0.0,
            app: Some(LauncherAppPayload {
                path: path.to_string(),
                arguments: None,
            }),
        }
    }

    fn context<'a>(
        preprompts: &'a [Preprompt],
        apps: &'a [LauncherItem],
        tasks: &'a [Task],
        notes: &'a [NoteMeta],
    ) -> SearchContext<'a> {
        SearchContext {
            preprompts,
            apps,
            tasks,
            notes,
        }
    }

    #[test]
    fn prefixes_route_to_their_panels() {
        assert_eq!(
            parse("> settings", EditorMode::Ai, false).route,
            Route::Commands
        );
        assert_eq!(
            parse("/ shorter", EditorMode::Ai, false).route,
            Route::Preprompts
        );
        assert_eq!(
            parse("@ review", EditorMode::Ai, false).route,
            Route::Mentions
        );
        assert_eq!(parse("hello", EditorMode::Ai, false).route, Route::Ai);
        assert_eq!(
            parse("hello", EditorMode::Terminal, false).route,
            Route::Terminal
        );
        assert_eq!(parse("hello", EditorMode::Ai, true).route, Route::Commands);
    }

    #[test]
    fn prefix_character_is_stripped_from_the_filter() {
        let parsed = parse(">  open", EditorMode::Ai, false);
        assert_eq!(parsed.text, "open");
        assert_eq!(parsed.prefix, Some(Prefix::Commands));
        assert_eq!(Prefix::Commands.as_char(), '>');

        let palette = parse("sett", EditorMode::Ai, true);
        assert_eq!(palette.text, "sett");
        assert!(palette.palette);
        assert_eq!(palette.prefix, None);
    }

    #[test]
    fn command_palette_filters_by_title() {
        let outcome = build("> sett", EditorMode::Ai, false, &SearchContext::default());
        assert_eq!(outcome.route, Route::Commands);
        let first = outcome.rows.first().map(|row| row.id.to_string());
        assert_eq!(first.as_deref(), Some("cmd:open-settings"));
        assert!(!outcome.rows[0].selected);
    }

    #[test]
    fn empty_palette_lists_every_command_in_order() {
        let outcome = build(">", EditorMode::Ai, false, &SearchContext::default());
        assert_eq!(outcome.rows.len(), COMMANDS.len());
        assert_eq!(outcome.rows[0].id, "cmd:new-chat");
    }

    #[test]
    fn palette_is_reachable_with_ctrl_k() {
        let outcome = build("", EditorMode::Ai, true, &SearchContext::default());
        assert_eq!(outcome.route, Route::Commands);
        assert_eq!(outcome.rows.len(), COMMANDS.len());
    }

    #[test]
    fn preprompts_prefer_title_matches() {
        let preprompts = [
            preprompt("a", "Review code", "Look for bugs."),
            preprompt("b", "Fix grammar", "Review the structure carefully."),
        ];
        let context = context(&preprompts, &[], &[], &[]);
        let outcome = build("/ review", EditorMode::Ai, false, &context);
        assert_eq!(outcome.rows[0].id, "preprompt:a");

        let all = build("/", EditorMode::Ai, false, &context);
        assert_eq!(all.rows.len(), 2);
        assert_eq!(all.rows[0].id, "preprompt:a");
    }

    #[test]
    fn mentions_use_their_own_row_kind() {
        let preprompts = [preprompt("a", "Review code", "")];
        let context = context(&preprompts, &[], &[], &[]);
        let outcome = build("@ rev", EditorMode::Ai, false, &context);
        assert_eq!(outcome.route, Route::Mentions);
        assert_eq!(outcome.rows[0].kind, "mention");
        assert_eq!(outcome.rows[0].id, "mention:a");
    }

    #[test]
    fn launcher_ranks_apps_then_ai() {
        let apps = [
            app("Firefox", "/usr/bin/firefox"),
            app("Files", "/usr/bin/files"),
        ];
        let context = context(&[], &apps, &[], &[]);
        let outcome = build("fire", EditorMode::Ai, false, &context);
        assert_eq!(outcome.route, Route::Ai);
        assert_eq!(outcome.rows.len(), 2);
        assert_eq!(outcome.rows[0].kind, "app");
        assert_eq!(outcome.rows[0].id, "app:/usr/bin/firefox");
        assert_eq!(outcome.rows[1].kind, "ai");
    }

    #[test]
    fn tasks_and_notes_are_searched_between_apps_and_ai() {
        let tasks = [task("t1", "Review the pull request")];
        let notes = [note("n1", "Weekly review", "review notes")];
        let context = context(&[], &[], &tasks, &notes);
        let outcome = build("review", EditorMode::Ai, false, &context);
        let kinds: Vec<&str> = outcome.rows.iter().map(|row| row.kind.as_str()).collect();
        assert_eq!(kinds, vec!["task", "note", "ai"]);
    }

    #[test]
    fn empty_query_has_no_rows() {
        let context = SearchContext::default();
        assert!(build("", EditorMode::Ai, false, &context).rows.is_empty());
        assert!(build("   ", EditorMode::Ai, false, &context)
            .rows
            .is_empty());
    }

    #[test]
    fn terminal_mode_lists_nothing() {
        let context = SearchContext::default();
        let outcome = build("ls -la", EditorMode::Terminal, false, &context);
        assert_eq!(outcome.route, Route::Terminal);
        assert!(outcome.rows.is_empty());
    }

    #[test]
    fn selection_is_clamped_and_flags_follow_it() {
        let mut state = SearchState::default();
        state.set(build(">", EditorMode::Ai, false, &SearchContext::default()));
        assert_eq!(state.selected, 0);
        assert!(state.rows[0].selected);

        state.move_selection(-1);
        assert_eq!(state.selected, 0);
        state.move_selection(2);
        assert_eq!(state.selected, 2);
        assert!(state.rows[2].selected);
        assert!(!state.rows[0].selected);

        state.move_selection(10_000);
        assert_eq!(state.selected, state.rows.len() - 1);
        state.select(1);
        assert_eq!(state.selected, 1);
    }

    #[test]
    fn empty_list_ignores_navigation() {
        let mut state = SearchState::default();
        state.move_selection(3);
        assert_eq!(state.selected, 0);
        assert!(state.selected_row().is_none());
        assert!(state.activate_selected().is_none());
    }

    #[test]
    fn select_id_finds_by_row_id() {
        let mut state = SearchState::default();
        state.set(build(">", EditorMode::Ai, false, &SearchContext::default()));
        let index = state.select_id("cmd:quit");
        assert_eq!(index, Some(COMMANDS.len() - 1));
        assert_eq!(state.selected, COMMANDS.len() - 1);
        assert_eq!(state.select_id("missing"), None);
    }

    #[test]
    fn activation_decodes_every_row_kind() {
        let contexts = SearchContext {
            preprompts: &[preprompt("p1", "Review", "")],
            apps: &[app("Notes", "/usr/bin/notes")],
            tasks: &[task("t1", "Review")],
            notes: &[note("n1", "Review", "")],
        };
        assert_eq!(
            activated(&result_row("chat:submit", "ai", "", "", "", "", false)),
            Some(Activated::Submit)
        );
        assert_eq!(
            activated(&result_row("cmd:quit", "command", "", "", "", "", false)),
            Some(Activated::Command(CommandId::Quit))
        );
        assert_eq!(
            activated(&result_row(
                "preprompt:p1",
                "preprompt",
                "",
                "",
                "",
                "",
                false
            )),
            Some(Activated::InsertPreprompt("p1".into()))
        );
        assert_eq!(
            activated(&result_row("mention:p1", "mention", "", "", "", "", false)),
            Some(Activated::InsertMention("p1".into()))
        );
        assert_eq!(
            activated(&result_row(
                "app:/usr/bin/notes",
                "app",
                "",
                "",
                "",
                "",
                false
            )),
            Some(Activated::App {
                path: "/usr/bin/notes".into(),
                arguments: None
            })
        );
        assert_eq!(
            activated(&result_row("task:t1", "task", "", "", "", "", false)),
            Some(Activated::Task("t1".into()))
        );
        assert_eq!(
            activated(&result_row("note:n1", "note", "", "", "", "", false)),
            Some(Activated::Note("n1".into()))
        );
        assert_eq!(
            activated(&result_row("??", "unknown", "", "", "", "", false)),
            None
        );

        let outcome = build("note", EditorMode::Ai, false, &contexts);
        assert!(outcome.rows.iter().any(|row| row.kind == "app"));
    }

    #[test]
    fn command_keys_round_trip() {
        for spec in COMMANDS {
            assert_eq!(CommandId::from_key(spec.id.key()), Some(spec.id));
        }
        assert_eq!(CommandId::from_key("nope"), None);
    }

    #[test]
    fn preview_is_flattened_and_truncated() {
        assert_eq!(preview("  hello \n world ", 40), "hello world");
        assert_eq!(preview("abcdef", 3), "abc…");
    }

    #[test]
    fn editor_mode_maps_to_the_slint_value() {
        assert_eq!(EditorMode::Ai.as_str(), "chat");
        assert_eq!(EditorMode::Terminal.as_str(), "terminal");
        assert_eq!(EditorMode::Ai.toggled(), EditorMode::Terminal);
    }
}
