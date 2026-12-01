//! Covenant native desktop shell.
//!
//! This binary owns the window, tray, global accelerators, the tokio runtime
//! and the reducer. Domain logic lives in `covenant-core`; rendering lives in
//! `covenant-ui` and the `views` module; every side effect is executed off the
//! UI thread.

#![forbid(unsafe_code)]

mod desktop;
mod persistence;
mod runtime;
mod state;
mod views;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use covenant_core::chat::{ChatConversation, ChatMessage, ChatRole, ChatStreamEventType};
use covenant_core::config::AppConfig;
use covenant_core::tasks::{evaluate_task_heuristically, Task, TaskTier};
use covenant_core::launcher::{rank_launcher_items, LauncherItem, LauncherItemKind};
use covenant_core::models::{model_options_for_provider, AiModelOption};
use covenant_core::theme::{theme_options, ThemeMode};
use covenant_ui::fonts::{self, Fonts};
use covenant_platform::pty::{default_shell_spec, PtySession, TerminalSize};
use covenant_ui::theme::UiTheme;

use desktop::{Desktop, DesktopEvent};
use persistence::Persistence;
use runtime::{AppEvent, Runtime, TrayAction};
use state::{
    AppView, ChatRow, ContextView, HistoryRow, Mode, NotesView, Popup, SettingsTab, SettingsView,
    Surface, ThemeOptionView, ToastView, UiAction,
};
use views::settings_window_size;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const WINDOW_WIDTH: f32 = 800.0;
const WINDOW_HEIGHT: f32 = 520.0;
const BOTTOM_MARGIN: f32 = 48.0;
const MAX_ATTACHMENTS: usize = 10;

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "covenant=info,warn".into()),
        )
        .init();

    let started = Instant::now();
    if std::env::args().any(|arg| arg == "--selftest") {
        run_selftest();
        return Ok(());
    }
    if std::env::args().any(|arg| arg == "--ui-selftest") {
        run_ui_selftest();
        return Ok(());
    }
    if std::env::args().any(|arg| arg == "--store-selftest") {
        run_store_selftest();
        return Ok(());
    }
    if std::env::args().any(|arg| arg == "--pty-selftest") {
        run_pty_selftest();
        return Ok(());
    }

    let data_dir = data_dir();
    let (persistence, config) = Persistence::open(data_dir);
    let theme = UiTheme::from_gradient(Some(&config.theme_gradient));

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([WINDOW_WIDTH, WINDOW_HEIGHT])
            .with_min_inner_size([WINDOW_WIDTH, WINDOW_HEIGHT])
            .with_transparent(true)
            .with_decorations(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_resizable(false)
            .with_active(true)
            .with_title("Covenant"),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    eframe::run_native(
        "Covenant",
        options,
        Box::new(move |cc| {
            let fonts = fonts::install_with(&cc.egui_ctx, Some(&config.terminal_font));
            let mut app = CovenantApp::new(cc, config, theme, fonts, persistence);
            tracing::info!(
                startup_ms = started.elapsed().as_secs_f64() * 1000.0,
                "shell ready"
            );
            app.on_startup();
            Ok(Box::new(app))
        }),
    )
}

fn data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("COVENANT_DATA_DIR") {
        return PathBuf::from(custom);
    }
    dirs::config_dir()
        .map(|dir| dir.join("Covenant"))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn run_store_selftest() {
    let root = std::env::temp_dir().join(format!("covenant-store-selftest-{}", uuid::Uuid::new_v4()));
    let (mut store, mut config) = Persistence::open(root.clone());
    config.chat_model = "glm-5.3".into();
    store.save_config(&config);
    let reloaded = covenant_store::ConfigStore::new(store.paths().config_file())
        .load()
        .expect("config reload");
    assert_eq!(reloaded.chat_model, "glm-5.3");

    let task = store
        .add_task("Verify the persistence wiring", state::now_ms())
        .expect("task add");
    assert_eq!(store.toggle_task(&task.id).len(), 1);

    let note = store.create_note().expect("note create");
    assert!(store.save_note(&note.id, "Native note", "Persisted body").is_some());
    assert_eq!(
        store.read_note(&note.id).map(|note| note.content),
        Some("Persisted body".into())
    );

    let conversation = ChatConversation {
        id: uuid::Uuid::new_v4().to_string(),
        title: "Store conversation".into(),
        created_at: state::now_ms(),
        updated_at: state::now_ms(),
        messages: Vec::new(),
        system_prompt: None,
        terminal_session_id: None,
    };
    store.save_conversation(&conversation);
    assert!(store
        .conversations()
        .iter()
        .any(|saved| saved.title == "Store conversation"));

    println!("store selftest");
    println!("root: {}", root.display());
    println!("tasks: {}", store.tasks().len());
    println!("notes: {}", store.note_metas().len());
    println!("conversations: {}", store.conversations().len());
    println!("ok");
    let _ = std::fs::remove_dir_all(&root);
}

fn run_pty_selftest() {
    use covenant_platform::pty::{PtyEvent, ShellSpec};
    let spec = ShellSpec::new("/bin/sh", std::env::temp_dir())
        .with_args(["-c", "echo covenant-pty"])
        .with_size(TerminalSize::clamped(80, 24));
    let mut session = match PtySession::spawn_native(&spec) {
        Ok(session) => session,
        Err(error) => {
            eprintln!("pty spawn failed: {error}");
            std::process::exit(1);
        }
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut output = Vec::new();
    while Instant::now() < deadline {
        match session.try_recv() {
            Some(PtyEvent::Output(bytes)) => output.extend_from_slice(&bytes),
            Some(PtyEvent::Closed) => break,
            Some(PtyEvent::Error(message)) => {
                eprintln!("pty error: {message}");
                std::process::exit(1);
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
        if String::from_utf8_lossy(&output).contains("covenant-pty") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&output);
    println!("pty selftest");
    println!("output: {}", text.trim());
    assert!(text.contains("covenant-pty"), "PTY output missing marker");
    let _ = session.kill();
    println!("ok");
}

fn run_ui_selftest() {
    let theme = UiTheme::default();
    let mut view = AppView::default();
    view.visible = true;
    view.surface = Some(Surface::Chat);
    view.chat.title = "Native parity".into();
    let mut row = ChatRow::empty_assistant("m1");
    row.streaming = false;
    row.content = "# Covenant\n\nThe **native** shell renders `Markdown`.\n\n- bar\n- chat\n- settings".into();
    row.reasoning = "Checking layout constants".into();
    row.reasoning_title = Some("Thinking".into());
    view.chat.rows.push(row);
    view.tasks.tasks = vec![Task {
        id: "t1".into(),
        title: "Verify 60 fps".into(),
        done: false,
        created_at: 0,
        evaluating: Some(false),
        tier: Some(TaskTier::Easy),
        xp_reward: Some(50),
        estimated_minutes: Some(20),
        category_tag: None,
        action_type: None,
        rationale: None,
    }];
    view.launcher.visible = true;
    view.launcher.items = vec![covenant_core::launcher::LauncherItem {
        id: "open-settings".into(),
        kind: covenant_core::launcher::LauncherItemKind::Command,
        title: "Open Settings".into(),
        subtitle: Some("Configure Covenant".into()),
        icon_base64: None,
        score: 120.0,
        app: None,
    }];

    let ctx = egui::Context::default();
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(WINDOW_WIDTH, WINDOW_HEIGHT),
        )),
        ..Default::default()
    };
    let mut actions = Vec::new();
    let mut output = ctx.run_ui(raw, |ui| {
        views::draw(&mut view, ui, &theme, &mut actions, 1.0);
    });
    let bar_shapes = output.shapes.len();
    output.textures_delta.clear();

    let mut settings_view = AppView::default();
    settings_view.settings = Some(SettingsView::default());
    let ctx2 = egui::Context::default();
    let raw2 = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1024.0, 576.0),
        )),
        ..Default::default()
    };
    let mut settings_actions = Vec::new();
    let mut output2 = ctx2.run_ui(raw2, |ui| {
        views::draw(&mut settings_view, ui, &UiTheme::default(), &mut settings_actions, 1.0);
    });
    let settings_shapes = output2.shapes.len();
    output2.textures_delta.clear();

    println!("ui selftest");
    println!("bar+chat shapes: {bar_shapes}");
    println!("settings shapes: {settings_shapes}");
    assert!(bar_shapes > 100, "bar/chat painted too little: {bar_shapes}");
    assert!(settings_shapes > 40, "settings painted too little: {settings_shapes}");
    println!("ok");
}

fn run_selftest() {
    let config = AppConfig::default();
    let theme = UiTheme::from_gradient(Some(&config.theme_gradient));
    println!("covenant selftest");
    println!("version: {APP_VERSION}");
    println!("theme: {:?}", theme.mode);
    println!("accent: {:?}", theme.accent);
    println!("models: {}", model_options_for_provider(config.chat_provider).len());
    assert_eq!(theme.mode, ThemeMode::Dark);
    let evaluation = evaluate_task_heuristically("Refactor the parser");
    assert_eq!(evaluation.tier, TaskTier::Hard);
    println!("task heuristic: {} XP", evaluation.xp_reward);
    println!("ok");
}

struct CovenantApp {
    view: AppView,
    theme: UiTheme,
    config: AppConfig,
    fonts: Fonts,
    store: Persistence,
    runtime: Runtime,
    desktop: Desktop,
    tasks: Vec<Task>,
    conversations: Vec<ChatConversation>,
    active_conversation: usize,
    stream_cancel: Option<tokio::sync::mpsc::Sender<()>>,
    last_frame: Instant,
    window_placed: bool,
    settings_open_prev: bool,
    visible_target: bool,
    enter_started: Instant,
    entered: f32,
    next_message_id: u64,
    pty: Option<PtySession>,
    terminal_parser: Option<vt100::Parser>,
}

impl CovenantApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        config: AppConfig,
        theme: UiTheme,
        fonts: Fonts,
        store: Persistence,
    ) -> Self {
        let styling_theme = theme.clone();
        cc.egui_ctx.all_styles_mut(|style| {
            covenant_ui::components::apply_scrollbar_colors(style, &styling_theme);
            covenant_ui::components::apply_focus_color(style, &styling_theme);
        });
        // Keep the hotkey poll alive while the window is hidden: winit does not
        // wake for global-hotkey channel events, so a lightweight tick drives
        // `App::logic` without painting.
        let repaint_ctx = cc.egui_ctx.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(120));
            repaint_ctx.request_repaint();
        });
        let light_icon = !theme.mode.is_dark();
        let mut app = Self {
            view: AppView {
                theme_gradient: config.theme_gradient.clone(),
                theme_mode: theme.mode,
                dark: theme.mode.is_dark(),
                provider_label: match config.chat_provider {
                    covenant_core::models::ChatProviderId::Openai => "OpenAI".into(),
                    covenant_core::models::ChatProviderId::Opencode => "OpenCode".into(),
                },
                model_label: config.active_chat_model(),
                ..AppView::default()
            },
            theme,
            config,
            fonts,
            store,
            runtime: Runtime::new().unwrap_or_default(),
            desktop: Desktop::new(light_icon),
            tasks: Vec::new(),
            conversations: vec![ChatConversation {
                id: uuid::Uuid::new_v4().to_string(),
                title: "New chat".into(),
                created_at: state::now_ms(),
                updated_at: state::now_ms(),
                messages: Vec::new(),
                system_prompt: None,
                terminal_session_id: None,
            }],
            active_conversation: 0,
            stream_cancel: None,
            last_frame: Instant::now(),
            window_placed: false,
            settings_open_prev: false,
            visible_target: true,
            enter_started: Instant::now(),
            entered: 0.0,
            next_message_id: 1,
            pty: None,
            terminal_parser: None,
        };
        app.refresh_theme_options();
        app.sync_shortcuts();
        app
    }

    fn on_startup(&mut self) {
        self.view.onboarding = !self.config.has_onboarded && self.config.api_key.trim().is_empty();
        self.register_hotkeys();
        self.view.visible = true;

        let stored = self.store.conversations();
        if !stored.is_empty() {
            self.conversations = stored;
            self.active_conversation = 0;
            self.view.chat.title = self.conversations[0].title.clone();
        }
        self.tasks = self.store.tasks();
        self.view.tasks.tasks = self.tasks.clone();
        self.view.tasks.gamification = self.store.gamification();
        self.view.notes.notes = self.store.note_metas();
        self.view.paste.items = self.store.paste_items();
        self.view.paste.enabled = self.config.paste_manager.enabled;
        self.view.texture_intensity = self.config.texture_intensity as f32;
        self.refresh_history();
    }

    fn register_hotkeys(&mut self) {
        let config = &self.config.shortcuts;
        let pairs = [
            ("openApp", &config.open_app),
            ("openLastConversation", &config.open_last_conversation),
            ("openAppTerminal", &config.open_app_terminal),
            ("openTasks", &config.open_tasks),
            ("openPaste", &config.open_paste),
            ("openNotes", &config.open_notes),
            ("openCode", &config.open_code),
            ("toggleCodeMode", &config.toggle_code_mode),
            ("togglePin", &config.toggle_pin),
        ];
        let mut parsed = Vec::new();
        for (action, accelerator) in pairs {
            if let Ok(hotkey) = desktop::parse_accelerator(accelerator) {
                parsed.push((action.to_string(), hotkey));
            }
        }
        let count = self.desktop.register(&parsed);
        tracing::info!(count, "global shortcuts registered");
    }

    fn refresh_theme_options(&mut self) {
        self.view.theme_options = theme_options()
            .iter()
            .map(|option| ThemeOptionView {
                id: option.id.to_string(),
                gradient: option.gradient_class.to_string(),
                label: option.label.to_string(),
                description: option.description.to_string(),
                mode: option.mode,
                from: [option.preview.from.r, option.preview.from.g, option.preview.from.b],
                to: [option.preview.to.r, option.preview.to.g, option.preview.to.b],
                accent: [
                    option.palette.accent.r,
                    option.palette.accent.g,
                    option.palette.accent.b,
                ],
                selected: option.gradient_class == self.config.theme_gradient,
            })
            .collect();
    }

    fn sync_shortcuts(&mut self) {
        let shortcuts = &self.config.shortcuts;
        let entries = [
            ("Open Covenant", &shortcuts.open_app),
            ("Open last conversation", &shortcuts.open_last_conversation),
            ("Open terminal", &shortcuts.open_app_terminal),
            ("Open tasks", &shortcuts.open_tasks),
            ("Open clipboard", &shortcuts.open_paste),
            ("Open notes", &shortcuts.open_notes),
            ("Open Covenant Code", &shortcuts.open_code),
            ("Toggle code mode", &shortcuts.toggle_code_mode),
            ("Toggle pin", &shortcuts.toggle_pin),
        ];
        if let Some(settings) = self.view.settings.as_mut() {
            settings.shortcuts = entries
                .iter()
                .map(|(label, value)| ((*label).to_string(), (*value).clone()))
                .collect();
        }
    }

    fn open_settings(&mut self, tab: Option<SettingsTab>) {
        let mut settings = SettingsView::default();
        settings.tab = tab.unwrap_or(SettingsTab::General);
        settings.provider = match self.config.chat_provider {
            covenant_core::models::ChatProviderId::Openai => "openai".into(),
            covenant_core::models::ChatProviderId::Opencode => "opencode".into(),
        };
        settings.model = self.config.active_chat_model();
        settings.model_options = model_options_for_provider(self.config.chat_provider)
            .into_iter()
            .map(|model| model.id)
            .collect();
        settings.has_api_key = !self.config.api_key.trim().is_empty();
        settings.has_admin_key = !self.config.admin_api_key.trim().is_empty();
        settings.launch_on_startup = self.config.launch_on_startup;
        settings.auto_update = self.config.auto_update;
        settings.enable_web_search = self.config.enable_web_search;
        settings.auto_collapse = self.config.auto_collapse_reasoning;
        settings.generative_ui = self.config.enable_generative_ui;
        settings.generated_ui = self.config.enable_generated_ui;
        settings.launcher_apps = self.config.launcher_show_system_apps;
        settings.texture_intensity = self.config.texture_intensity as u8;
        settings.terminal_font = self.config.terminal_font.clone();
        settings.preferred_shell = self.config.preferred_shell.clone().unwrap_or_default();
        settings.web_search_provider = self.config.web_search_provider.as_str().to_string();
        settings.searxng_url = self.config.web_search_searxng_url.clone().unwrap_or_default();
        settings.paste_enabled = self.config.paste_manager.enabled;
        settings.capture_images = self.config.paste_manager.capture_images;
        settings.capture_rich = self.config.paste_manager.capture_rich_text;
        settings.fetch_previews = self.config.paste_manager.fetch_link_previews;
        settings.ocr_enabled = self.config.paste_manager.ocr_enabled;
        settings.notes_capture_system = self.config.notes.capture_system_audio;
        settings.notes_keep_audio = self.config.notes.keep_audio;
        settings.usage_tokens = self.view.context.total_tokens;
        settings.usage_cost = self.view.context.total_cost;
        settings.usage_messages = self.view.chat.rows.len();
        settings.font_families = self
            .fonts
            .ui
            .is_empty()
            .then(Vec::new)
            .unwrap_or_default();
        self.sync_shortcuts_into(&mut settings);
        self.view.settings = Some(settings);
        self.view.popup = None;
    }

    fn sync_shortcuts_into(&self, settings: &mut SettingsView) {
        let shortcuts = &self.config.shortcuts;
        settings.shortcuts = [
            ("Open Covenant", &shortcuts.open_app),
            ("Open last conversation", &shortcuts.open_last_conversation),
            ("Open terminal", &shortcuts.open_app_terminal),
            ("Open tasks", &shortcuts.open_tasks),
            ("Open clipboard", &shortcuts.open_paste),
            ("Open notes", &shortcuts.open_notes),
            ("Open Covenant Code", &shortcuts.open_code),
            ("Toggle code mode", &shortcuts.toggle_code_mode),
            ("Toggle pin", &shortcuts.toggle_pin),
        ]
        .iter()
        .map(|(label, value)| ((*label).to_string(), (*value).clone()))
        .collect();
    }

    fn set_shortcut(&mut self, index: usize, accelerator: String) {
        let mut shortcuts = self.config.shortcuts.clone();
        match index {
            0 => shortcuts.open_app = accelerator,
            1 => shortcuts.open_last_conversation = accelerator,
            2 => shortcuts.open_app_terminal = accelerator,
            3 => shortcuts.open_tasks = accelerator,
            4 => shortcuts.open_paste = accelerator,
            5 => shortcuts.open_notes = accelerator,
            6 => shortcuts.open_code = accelerator,
            7 => shortcuts.toggle_code_mode = accelerator,
            8 => shortcuts.toggle_pin = accelerator,
            _ => {}
        }
        self.config.shortcuts = shortcuts;
        self.desktop.unregister_all();
        self.register_hotkeys();
        self.sync_shortcuts();
        self.persist();
    }

    fn persist(&self) {
        let mut config = self.config.clone();
        config.has_onboarded = config.has_onboarded || !self.view.onboarding;
        self.store.save_config(&config);
    }

    fn apply_theme(&mut self, gradient: String) {
        self.config.theme_gradient = gradient.clone();
        self.theme = UiTheme::from_gradient(Some(&gradient));
        self.view.theme_gradient = gradient;
        self.view.theme_mode = self.theme.mode;
        self.view.dark = self.theme.mode.is_dark();
        self.refresh_theme_options();
        self.persist();
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.view.toast = Some(ToastView {
            text: text.into(),
            error,
            shown_at: state::now_ms(),
        });
    }

    fn current_conversation(&mut self) -> &mut ChatConversation {
        if self.active_conversation >= self.conversations.len() {
            self.active_conversation = 0;
        }
        &mut self.conversations[self.active_conversation]
    }

    fn refresh_history(&mut self) {
        self.view.chat.history = self
            .conversations
            .iter()
            .enumerate()
            .map(|(index, conversation)| HistoryRow {
                id: conversation.id.clone(),
                title: conversation.title.clone(),
                updated_at: conversation.updated_at,
                message_count: conversation.messages.len(),
                active: index == self.active_conversation,
            })
            .collect();
    }

    fn ensure_terminal(&mut self) {
        if self.pty.is_some() {
            return;
        }
        let spec = default_shell_spec().with_size(TerminalSize::clamped(100, 30));
        match PtySession::spawn_native(&spec) {
            Ok(session) => {
                self.view.terminal.shell_label = spec
                    .program
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| "shell".into());
                self.view.terminal.running = true;
                self.pty = Some(session);
                self.terminal_parser = Some(vt100::Parser::new(30, 100, 2000));
                self.start_terminal_session();
            }
            Err(error) => {
                self.toast(format!("Terminal unavailable: {error}"), true);
            }
        }
    }

    fn start_terminal_session(&mut self) {
        self.view.terminal.sessions = vec![state::TerminalTab {
            id: "local".into(),
            title: self.view.terminal.shell_label.clone(),
            dead: false,
        }];
        self.view.terminal.active = 0;
    }

    fn sync_terminal_grid(&mut self) {
        let Some(parser) = &self.terminal_parser else {
            return;
        };
        let contents = parser.screen().contents();
        let mut lines: Vec<state::TerminalLine> = contents
            .split('\n')
            .map(|line| state::TerminalLine {
                cells: vec![state::TerminalCell {
                    text: line.trim_end().to_string(),
                    fg: [230, 230, 230],
                    bg: None,
                    bold: false,
                    italic: false,
                    underline: false,
                }],
                wrapped: false,
            })
            .collect();
        if lines.len() > 2000 {
            lines.drain(..lines.len() - 2000);
        }
        self.view.terminal.lines = lines;
    }

    fn poll_terminal(&mut self) {
        let mut closed = false;
        let mut error = None;
        if let Some(pty) = self.pty.as_mut() {
            while let Some(event) = pty.try_recv() {
                match event {
                    covenant_platform::pty::PtyEvent::Output(bytes) => {
                        if let Some(parser) = self.terminal_parser.as_mut() {
                            parser.process(&bytes);
                        }
                    }
                    covenant_platform::pty::PtyEvent::Closed => {
                        closed = true;
                        break;
                    }
                    covenant_platform::pty::PtyEvent::Error(message) => {
                        error = Some(message);
                        break;
                    }
                }
            }
        }
        if closed || error.is_some() {
            self.view.terminal.running = false;
            if let Some(message) = error {
                self.toast(format!("Terminal: {message}"), true);
            }
            self.pty = None;
        }
        self.sync_terminal_grid();
    }

    fn submit(&mut self) {
        let text = self.view.query.trim().to_string();
        if text.is_empty() {
            return;
        }
        if self.view.mode == Mode::Terminal {
            self.ensure_terminal();
            if let Some(pty) = self.pty.as_mut() {
                if let Err(error) = pty.write_line(&text) {
                    self.toast(format!("Terminal write failed: {error}"), true);
                }
            }
            self.view.query.clear();
            return;
        }
        if self.view.chat.busy {
            self.cancel_stream();
            return;
        }
        if self.view.surface.is_none() {
            self.view.surface = Some(Surface::Chat);
        }
        self.view.launcher.visible = false;
        self.view.query.clear();
        let now = state::now_ms();
        let conversation_id = {
            let conversation = self.current_conversation();
            if conversation.messages.is_empty() {
                conversation.title = covenant_core::conversation::create_conversation_title(&text);
                conversation.updated_at = now;
            }
            conversation.id.clone()
        };
        let attachments = self.view.attachments.clone();
        let user = ChatMessage {
            id: format!("m{}", self.next_id()),
            role: ChatRole::User,
            content: text.clone(),
            created_at: now,
            reasoning: None,
            reasoning_title: None,
            steps: None,
            usage: None,
            model: None,
            sources: None,
            stopped: None,
            images: attachments.iter().map(|image| covenant_core::chat::ChatMessageImage {
                base64: image.data_url.clone(),
                file_name: image.file_name.clone(),
                mime_type: image.mime_type.clone(),
            }).collect::<Vec<_>>().into(),
            parts: None,
        };
        let assistant = ChatRow::empty_assistant(format!("m{}", self.next_id()));
        let assistant_id = assistant.id.clone();
        if let Some(conversation) = self.conversations.get_mut(self.active_conversation) {
            conversation.messages.push(user.clone());
            conversation.updated_at = now;
        }
        self.view.chat.rows.push(ChatRow {
            id: user.id,
            role: ChatRole::User,
            content: text.clone(),
            reasoning: String::new(),
            reasoning_title: None,
            steps: Vec::new(),
            sources: Vec::new(),
            usage: None,
            model: None,
            attachments,
            stopped: false,
            streaming: false,
            parts: Vec::new(),
            created_at: now,
        });
        self.view.chat.rows.push(assistant);
        self.view.chat.busy = true;
        self.view.chat.title = self.conversations[self.active_conversation].title.clone();
        self.refresh_history();

        let history: Vec<serde_json::Value> = self.conversations[self.active_conversation]
            .messages
            .iter()
            .map(|message| {
                serde_json::json!({
                    "role": match message.role { ChatRole::System => "system", ChatRole::User => "user", ChatRole::Assistant => "assistant" },
                    "content": message.content,
                })
            })
            .collect();
        self.start_stream(conversation_id, assistant_id, history);
    }

    fn next_id(&mut self) -> u64 {
        self.next_message_id += 1;
        self.next_message_id
    }

    fn cancel_stream(&mut self) {
        if let Some(cancel) = self.stream_cancel.take() {
            let _ = cancel.try_send(());
        }
    }

    fn start_stream(&mut self, conversation_id: String, message_id: String, history: Vec<serde_json::Value>) {
        use covenant_ai::provider::{resolve_chat_provider, ProviderKeys, ResolveProviderOptions};
        use covenant_ai::params::{
            build_response_params, build_responses_input, sanitize_messages, ResponseParamsInput,
        };
        use covenant_ai::stream::{start_chat_stream, NoToolInvoker, StreamConfig, ToolCatalog};
        use covenant_ai::transport::ReqwestTransport;

        if self.config.chat_provider == covenant_core::models::ChatProviderId::Openai
            && self.config.api_key.trim().is_empty()
        {
            self.fail_stream(&message_id, "Add an OpenAI API key in Settings → Providers & Keys.");
            return;
        }
        let keys = ProviderKeys {
            openai_api_key: Some(self.config.api_key.clone()).filter(|key| !key.trim().is_empty()),
            opencode_api_key: None,
            app_version: APP_VERSION.into(),
        };
        let model = self.config.active_chat_model();
        let catalog = model_options_for_provider(self.config.chat_provider);
        let resolved = resolve_chat_provider(
            &self.config,
            &keys,
            &ResolveProviderOptions {
                session_id: Some(conversation_id.clone()),
                model: Some(model.clone()),
            },
            &catalog,
        );
        let provider = match resolved {
            Ok(provider) => provider,
            Err(error) => {
                self.fail_stream(&message_id, &error.to_string());
                return;
            }
        };
        let option: Option<&AiModelOption> = catalog.iter().find(|entry| entry.id == model);
        let params = build_response_params(&ResponseParamsInput {
            provider: provider.provider,
            model: &model,
            model_option: option,
            reasoning_effort: &self.config.reasoning_effort,
            global_instructions: None,
        });
        let messages = sanitize_messages(&history);
        let input = build_responses_input(&messages);
        let transport = match ReqwestTransport::new() {
            Ok(transport) => Arc::new(transport),
            Err(error) => {
                self.fail_stream(&message_id, &error.to_string());
                return;
            }
        };
        let stream_config = StreamConfig {
            stream_id: format!("stream-{message_id}"),
            provider: provider.provider,
            model: provider.model.clone(),
            base_url: provider.base_url.clone(),
            headers: provider.request_headers(),
            params,
            tools: Vec::new(),
            catalog: ToolCatalog::new(Vec::new(), Vec::new()),
            web_search_provider_label: None,
            max_output_tokens: None,
            parallel_tool_calls: None,
            truncation: None,
            request_timeout_ms: Some(120_000),
        };
        let mut stream = start_chat_stream(transport, Arc::new(NoToolInvoker), stream_config, input);
        let tx = self.runtime.sender();
        let (cancel_tx, mut cancel_rx) = tokio::sync::mpsc::channel::<()>(1);
        self.stream_cancel = Some(cancel_tx);
        let message_for_task = message_id.clone();
        self.runtime.spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel_rx.recv() => {
                        stream.cancel();
                        break;
                    }
                    event = stream.recv() => {
                        match event {
                            Some(event) => {
                                let done = event.event_type == ChatStreamEventType::Done;
                                let error = event.event_type == ChatStreamEventType::Error;
                                if tx.send(AppEvent::Chat(event)).await.is_err() {
                                    break;
                                }
                                if done || error {
                                    let _ = tx.send(AppEvent::ChatFinished {
                                        message_id: message_for_task.clone(),
                                        stopped: false,
                                    }).await;
                                    break;
                                }
                            }
                            None => {
                                let _ = tx.send(AppEvent::ChatFinished {
                                    message_id: message_for_task.clone(),
                                    stopped: false,
                                }).await;
                                break;
                            }
                        }
                    }
                }
            }
        });
    }

    fn fail_stream(&mut self, message_id: &str, error: &str) {
        if let Some(row) = self.view.chat.rows.iter_mut().find(|row| row.id == message_id) {
            row.streaming = false;
            row.content = format!("⚠ {error}");
        }
        self.view.chat.busy = false;
        self.toast(error, true);
    }

    fn apply_stream_event(&mut self, event: covenant_core::chat::ChatStreamEvent) {
        let Some(active_id) = self
            .view
            .chat
            .rows
            .iter()
            .rev()
            .find(|row| row.streaming)
            .map(|row| row.id.clone())
        else {
            return;
        };
        let Some(row) = self.view.chat.rows.iter_mut().find(|row| row.id == active_id) else {
            return;
        };
        let mut finished = false;
        let mut errored = false;
        match event.event_type {
            ChatStreamEventType::Content => {
                if let Some(delta) = event.delta {
                    row.content.push_str(&delta);
                }
            }
            ChatStreamEventType::Reasoning => {
                if let Some(delta) = event.delta {
                    row.reasoning.push_str(&delta);
                    row.reasoning_title.get_or_insert_with(|| "Thinking…".into());
                }
            }
            ChatStreamEventType::ReasoningDelta => {
                if let Some(delta) = event.delta {
                    row.reasoning.push_str(&delta);
                }
            }
            ChatStreamEventType::ReasoningTitle => {
                if let Some(title) = event.title {
                    row.reasoning_title = Some(title);
                }
            }
            ChatStreamEventType::ReasoningStart => {
                row.reasoning_title.get_or_insert_with(|| "Thinking…".into());
            }
            ChatStreamEventType::Sources => {
                if let Some(sources) = event.sources {
                    row.sources = sources
                        .into_iter()
                        .map(|source| state::SourceView {
                            title: source.title,
                            url: source.url,
                        })
                        .collect();
                }
            }
            ChatStreamEventType::ToolStart => {
                row.steps.push(state::StepView::Tool {
                    name: event.tool_name.unwrap_or_else(|| "tool".into()),
                    server: event.server_name,
                    query: event.query,
                    status: state::StepStatus::Running,
                    content: None,
                });
            }
            ChatStreamEventType::ToolQuery => {
                if let Some(state::StepView::Tool { query, .. }) = row.steps.last_mut() {
                    *query = event.query;
                }
            }
            ChatStreamEventType::ToolResult => {
                if let Some(state::StepView::Tool { status, content, .. }) = row.steps.last_mut() {
                    *status = match event.status {
                        Some(covenant_core::chat::ToolStatus::Error) => state::StepStatus::Error,
                        _ => state::StepStatus::Done,
                    };
                    *content = event.content;
                }
            }
            ChatStreamEventType::Done => {
                row.streaming = false;
                row.stopped = event.stopped.unwrap_or(false);
                row.usage = event.usage;
                row.model = event.model;
                finished = true;
            }
            ChatStreamEventType::Error => {
                row.streaming = false;
                row.content = format!(
                    "⚠ {}",
                    event.error.unwrap_or_else(|| "The model failed to complete the response.".into())
                );
                errored = true;
            }
            _ => {}
        }
        if errored {
            self.view.chat.busy = false;
        }
        if finished {
            self.view.chat.busy = false;
            let model = self.config.active_chat_model();
            self.view.context = compute_context(&self.view.chat.rows, &model);
            self.persist_conversation_message();
        }
    }

    fn persist_conversation_message(&mut self) {
        let Some(row) = self.view.chat.rows.iter().rev().find(|row| !row.streaming).cloned() else {
            return;
        };
        let now = state::now_ms();
        let conversation = self.current_conversation();
        let message = ChatMessage {
            id: row.id.clone(),
            role: row.role,
            content: row.content.clone(),
            created_at: row.created_at,
            reasoning: (!row.reasoning.is_empty()).then(|| row.reasoning.clone()),
            reasoning_title: row.reasoning_title.clone(),
            steps: None,
            usage: row.usage.clone(),
            model: row.model.clone(),
            sources: (!row.sources.is_empty()).then(|| {
                row.sources
                    .iter()
                    .map(|source| covenant_core::chat::Source {
                        title: source.title.clone(),
                        url: source.url.clone(),
                    })
                    .collect()
            }),
            stopped: row.stopped.then_some(true),
            images: None,
            parts: None,
        };
        if !conversation.messages.iter().any(|existing| existing.id == message.id) {
            conversation.messages.push(message);
        }
        conversation.updated_at = now;
        let title = conversation.title.clone();
        self.view.chat.title = title;
        self.refresh_history();
        self.persist_chat();
    }

    fn persist_chat(&mut self) {
        let conversations = self.conversations.clone();
        for conversation in &conversations {
            self.store.save_conversation(conversation);
        }
        let store = self.store.paths().app_store_file();
        tracing::debug!(path = %store.display(), "conversations persisted");
    }

    fn run_launcher(&mut self, index: usize) {
        let Some(item) = self.view.launcher.items.get(index).cloned() else {
            return;
        };
        self.view.launcher.visible = false;
        self.view.query.clear();
        match item.id.as_str() {
            "open-settings" => self.open_settings(None),
            "open-tasks" => self.view.popup = Some(Popup::Tasks),
            "open-notes" => self.view.surface = Some(Surface::Notes),
            "open-paste" => self.view.surface = Some(Surface::Paste),
            "open-terminal" => {
                self.view.mode = Mode::Terminal;
                self.ensure_terminal();
            }
            "new-chat" => self.new_conversation(),
            "toggle-pin" => self.view.pin = !self.view.pin,
            "toggle-expand" => self.view.expanded = !self.view.expanded,
            _ => {}
        }
    }

    fn new_conversation(&mut self) {
        let now = state::now_ms();
        self.conversations.push(ChatConversation {
            id: uuid::Uuid::new_v4().to_string(),
            title: "New chat".into(),
            created_at: now,
            updated_at: now,
            messages: Vec::new(),
            system_prompt: None,
            terminal_session_id: None,
        });
        self.active_conversation = self.conversations.len() - 1;
        self.view.chat.rows.clear();
        self.view.chat.title = "New chat".into();
        self.view.chat.busy = false;
        self.view.surface = Some(Surface::Chat);
        self.refresh_history();
    }

    fn update_launcher(&mut self) {
        let query = self.view.query.clone();
        if query.trim().is_empty() {
            self.view.launcher.visible = false;
            self.view.launcher.items.clear();
            return;
        }
        let commands = [
            ("open-settings", "Open Settings", "Configure Covenant"),
            ("open-tasks", "Open Tasks", "Gamified task list"),
            ("open-notes", "Open Notes", "Notes and meetings"),
            ("open-paste", "Open Clipboard", "Clipboard history"),
            ("open-terminal", "Open Terminal", "Shell sessions"),
            ("new-chat", "New Chat", "Start a conversation"),
            ("toggle-pin", "Toggle Pin", "Keep the window open"),
            ("toggle-expand", "Toggle Expand", "Maximize the active surface"),
        ];
        let items: Vec<LauncherItem> = commands
            .iter()
            .map(|(id, title, subtitle)| LauncherItem {
                id: (*id).into(),
                kind: LauncherItemKind::Command,
                title: (*title).into(),
                subtitle: Some((*subtitle).into()),
                icon_base64: None,
                score: 0.0,
                app: None,
            })
            .collect();
        let ranked = rank_launcher_items(&query, &items, 8);
        self.view.launcher.visible = !ranked.is_empty();
        self.view.launcher.items = ranked;
        if self.view.launcher.selected >= self.view.launcher.items.len() {
            self.view.launcher.selected = 0;
        }
    }

    fn handle_action(&mut self, action: UiAction, ctx: &egui::Context) {
        match action {
            UiAction::Show => {
                self.visible_target = true;
                self.enter_started = Instant::now();
            }
            UiAction::Hide => {
                self.visible_target = false;
            }
            UiAction::SetQuery(query) => {
                self.view.query = query;
                self.update_launcher();
            }
            UiAction::Submit => {
                if self.view.launcher.visible && !self.view.launcher.items.is_empty() {
                    let index = self.view.launcher.selected;
                    self.run_launcher(index);
                } else {
                    self.submit();
                }
            }
            UiAction::CancelStream => self.cancel_stream(),
            UiAction::SelectSurface(surface) => {
                self.view.surface = surface;
                if surface.is_some_and(|surface| surface.is_full()) {
                    self.view.expanded = true;
                }
            }
            UiAction::TogglePin => {
                self.view.pin = !self.view.pin;
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if self.view.pin {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                }));
            }
            UiAction::ToggleExpand => {
                self.view.expanded = !self.view.expanded;
                self.view.wide = self.view.expanded;
            }
            UiAction::ToggleWide => self.view.wide = !self.view.wide,
            UiAction::ToggleMode => {
                self.view.mode = match self.view.mode {
                    Mode::Ai => Mode::Terminal,
                    Mode::Terminal => Mode::Ai,
                };
                if self.view.mode == Mode::Terminal {
                    self.ensure_terminal();
                }
            }
            UiAction::HoverLauncher(index) => self.view.launcher.selected = index,
            UiAction::SelectLauncher(index) => self.view.launcher.selected = index,
            UiAction::RunLauncher(index) => self.run_launcher(index),
            UiAction::OpenPopup(popup) => {
                self.view.popup = popup;
                if popup == Some(Popup::Tasks) {
                    self.view.surface = None;
                }
            }
            UiAction::OpenSettings(tab) => self.open_settings(tab),
            UiAction::CloseSettings => {
                self.view.settings = None;
                self.view.popup = None;
            }
            UiAction::SelectTab(tab) => {
                if let Some(settings) = self.view.settings.as_mut() {
                    settings.tab = tab;
                    settings.feedback = None;
                }
            }
            UiAction::SetTheme(gradient) => self.apply_theme(gradient),
            UiAction::SetTextureIntensity(value) => {
                self.config.texture_intensity = value as u32;
                self.view.texture_intensity = value as f32;
                if let Some(settings) = self.view.settings.as_mut() {
                    settings.texture_intensity = value;
                }
                self.persist();
            }
            UiAction::StartShortcutRecording(index) => {
                if let Some(settings) = self.view.settings.as_mut() {
                    settings.shortcuts_recording = Some(index);
                }
            }
            UiAction::StopShortcutRecording => {
                if let Some(settings) = self.view.settings.as_mut() {
                    settings.shortcuts_recording = None;
                }
            }
            UiAction::SetShortcut(index, accelerator) => {
                self.set_shortcut(index, accelerator);
                if let Some(settings) = self.view.settings.as_mut() {
                    settings.shortcuts_recording = None;
                }
            }
            UiAction::SaveApiKey(key) => {
                self.config.api_key = key;
                self.config.has_onboarded = true;
                self.view.onboarding = false;
                if let Some(settings) = self.view.settings.as_mut() {
                    settings.has_api_key = true;
                    settings.api_key_draft.clear();
                }
                self.persist();
                self.toast("API key saved", false);
            }
            UiAction::SaveAdminKey(key) => {
                self.config.admin_api_key = key;
                if let Some(settings) = self.view.settings.as_mut() {
                    settings.has_admin_key = true;
                    settings.admin_key_draft.clear();
                }
                self.persist();
                self.toast("Admin key saved", false);
            }
            UiAction::SetChatProvider(provider) => {
                self.config.chat_provider = covenant_core::models::ChatProviderId::normalize(Some(&provider));
                self.view.provider_label = if provider == "opencode" { "OpenCode".into() } else { "OpenAI".into() };
                self.open_settings(Some(SettingsTab::Providers));
                self.persist();
            }
            UiAction::SetChatModel(model) => {
                match self.config.chat_provider {
                    covenant_core::models::ChatProviderId::Openai => self.config.chat_model = model.clone(),
                    covenant_core::models::ChatProviderId::Opencode => self.config.opencode_chat_model = model.clone(),
                }
                self.view.model_label = model;
                self.persist();
            }
            UiAction::SetWebSearchProvider(provider) => {
                self.config.web_search_provider = covenant_core::models::WebSearchProviderId::normalize(Some(&provider));
                self.persist();
            }
            UiAction::SetTerminalFont(font) => {
                self.config.terminal_font = font;
                self.persist();
            }
            UiAction::SetPreferredShell(shell) => {
                self.config.preferred_shell = (!shell.trim().is_empty()).then_some(shell);
                self.persist();
            }
            UiAction::ToggleBoolean(key, value) => self.apply_toggle(key, value),
            UiAction::AddTask(title) => {
                if let Some(task) = self.store.add_task(&title, state::now_ms()) {
                    self.tasks.push(task);
                }
                self.view.tasks.tasks = self.tasks.clone();
                self.view.tasks.gamification = self.store.gamification();
            }
            UiAction::ToggleTask(id) => {
                let tasks = self.store.toggle_task(&id);
                if !tasks.is_empty() {
                    self.tasks = tasks;
                }
                self.view.tasks.tasks = self.tasks.clone();
                self.view.tasks.gamification = self.store.gamification();
            }
            UiAction::DeleteTask(id) => {
                let tasks = self.store.delete_task(&id);
                if !tasks.is_empty() {
                    self.tasks = tasks;
                }
                self.view.tasks.tasks = self.tasks.clone();
            }
            UiAction::ClearCompleted => {
                if let Some(result) = self.store.clear_completed() {
                    let level = result.gamification.current_level.max(1) as u32;
                    let streak = result.gamification.streak_days.max(0) as u32;
                    self.tasks = result.tasks.clone();
                    self.view.tasks.gamification = result.gamification;
                    self.view.tasks.xp_toast = Some(state::XpToast {
                        gained: result.xp_gained.max(0) as u64,
                        level,
                        level_up: result.level_up,
                        streak,
                        shown_at: state::now_ms(),
                    });
                }
                self.view.tasks.tasks = self.tasks.clone();
            }
            UiAction::NewNote => {
                if let Some(note) = self.store.create_note() {
                    self.view.notes.selected = Some(note.id.clone());
                    self.view.notes.title = note.title.clone();
                    self.view.notes.content = note.content.clone();
                    self.view.notes.notes = self.store.note_metas();
                }
                self.view.surface = Some(Surface::Notes);
            }
            UiAction::SelectNote(id) => {
                self.view.notes.selected = Some(id.clone());
                match self.store.read_note(&id) {
                    Some(note) => {
                        self.view.notes.title = note.title;
                        self.view.notes.content = note.content;
                    }
                    None => {
                        if let Some(note) = self.view.notes.notes.iter().find(|note| note.id == id) {
                            self.view.notes.title = note.title.clone();
                            self.view.notes.content.clear();
                        }
                    }
                }
            }
            UiAction::SaveNote => {
                if let Some(id) = self.view.notes.selected.clone() {
                    let title = self.view.notes.title.clone();
                    let content = self.view.notes.content.clone();
                    if self.store.save_note(&id, &title, &content).is_some() {
                        self.view.notes.dirty = false;
                        self.view.notes.notes = self.store.note_metas();
                        self.toast("Note saved", false);
                    } else {
                        self.toast("Could not save the note", true);
                    }
                }
            }
            UiAction::DeleteNote => {
                if let Some(id) = self.view.notes.selected.clone() {
                    self.view.notes.notes = self.store.delete_note(&id);
                    self.view.notes.selected = None;
                    self.view.notes.title.clear();
                    self.view.notes.content.clear();
                }
            }
            UiAction::StartMeeting => {
                self.view.notes.meeting = Some(state::MeetingView {
                    status: "recording".into(),
                    duration_ms: 0,
                    transcript: String::new(),
                    recap: String::new(),
                    error: None,
                    recording: true,
                    level: 0.4,
                });
                self.view.surface = Some(Surface::Notes);
            }
            UiAction::StopMeeting => {
                if let Some(meeting) = self.view.notes.meeting.as_mut() {
                    meeting.recording = false;
                    meeting.status = "transcribing".into();
                }
            }
            UiAction::SelectPaste(id) => {
                self.view.paste.selected = Some(id.clone());
                self.view.paste.detail_text = self
                    .store
                    .paste_detail(&id)
                    .and_then(|detail| detail.text)
                    .or_else(|| {
                        self.view
                            .paste
                            .items
                            .iter()
                            .find(|item| item.id == id)
                            .and_then(|item| item.inline_text.clone())
                    });
            }
            UiAction::SetPasteQuery(query) => self.view.paste.query = query,
            UiAction::CopyPaste(id) => {
                let text = self
                    .view
                    .paste
                    .items
                    .iter()
                    .find(|item| item.id == id)
                    .and_then(|item| item.inline_text.clone())
                    .unwrap_or_default();
                if let Ok(mut clipboard) = arboard::Clipboard::new() {
                    let _ = clipboard.set_text(text);
                    self.toast("Copied to clipboard", false);
                }
            }
            UiAction::CopyMessage(text) => {
                if let Ok(mut clipboard) = arboard::Clipboard::new() {
                    let _ = clipboard.set_text(text);
                    self.toast("Copied", false);
                }
            }
            UiAction::NewTerminal => {
                self.view.mode = Mode::Terminal;
                self.ensure_terminal();
            }
            UiAction::ToggleHistory => {
                self.view.chat.history_open = !self.view.chat.history_open;
                if self.view.chat.history_open {
                    self.refresh_history();
                }
            }
            UiAction::LoadConversation(id) => {
                if let Some(index) = self.conversations.iter().position(|conversation| conversation.id == id) {
                    self.active_conversation = index;
                    self.view.chat.rows = self.conversations[index]
                        .messages
                        .iter()
                        .map(|message| ChatRow {
                            id: message.id.clone(),
                            role: message.role,
                            content: message.content.clone(),
                            reasoning: message.reasoning.clone().unwrap_or_default(),
                            reasoning_title: message.reasoning_title.clone(),
                            steps: Vec::new(),
                            sources: message
                                .sources
                                .clone()
                                .unwrap_or_default()
                                .into_iter()
                                .map(|source| state::SourceView {
                                    title: source.title,
                                    url: source.url,
                                })
                                .collect(),
                            usage: message.usage.clone(),
                            model: message.model.clone(),
                            attachments: Vec::new(),
                            stopped: message.stopped.unwrap_or(false),
                            streaming: false,
                            parts: Vec::new(),
                            created_at: message.created_at,
                        })
                        .collect();
                    self.view.chat.title = self.conversations[index].title.clone();
                    self.view.chat.history_open = false;
                    self.refresh_history();
                }
            }
            UiAction::NewConversation => self.new_conversation(),
            UiAction::DeleteConversation(id) => {
                self.store.delete_conversation(&id);
                self.conversations.retain(|conversation| conversation.id != id);
                if self.conversations.is_empty() {
                    self.new_conversation();
                } else {
                    self.active_conversation = self.active_conversation.min(self.conversations.len() - 1);
                    self.refresh_history();
                }
            }
            UiAction::SetConversationSearch(query) => {
                self.view.chat.search_query = query;
            }
            UiAction::OnboardingDone(key) => {
                self.config.api_key = key;
                self.config.has_onboarded = true;
                self.view.onboarding = false;
                self.persist();
                self.toast("Welcome to Covenant", false);
            }
            UiAction::AddAttachment(_) | UiAction::RemoveAttachment(_) => {}
            UiAction::DismissToast => self.view.toast = None,
            UiAction::DismissError => self.view.error = None,
            UiAction::OpenExternal(url) => {
                if url.starts_with("https://") || url.starts_with("http://") {
                    let _ = std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" })
                        .arg(url)
                        .spawn();
                }
            }
            UiAction::ReplyApproval(allow, always) => {
                let _ = (allow, always);
                self.view.terminal.approval = None;
            }
            UiAction::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            _ => {}
        }
    }

    fn apply_toggle(&mut self, key: &str, value: bool) {
        match key {
            "launchOnStartup" => self.config.launch_on_startup = value,
            "autoUpdate" => self.config.auto_update = value,
            "enableWebSearch" => self.config.enable_web_search = value,
            "interface" => {
                self.config.enable_generative_ui = value;
            }
            "buttonVisibility" => {}
            "pasteEnabled" => self.config.paste_manager.enabled = value,
            "captureImages" => self.config.paste_manager.capture_images = value,
            "captureRich" => self.config.paste_manager.capture_rich_text = value,
            "fetchLinkPreviews" => self.config.paste_manager.fetch_link_previews = value,
            "ocrEnabled" => self.config.paste_manager.ocr_enabled = value,
            "notesCaptureSystem" => self.config.notes.capture_system_audio = value,
            "notesKeepAudio" => self.config.notes.keep_audio = value,
            _ => {}
        }
        self.persist();
    }

    fn poll_desktop(&mut self, ctx: &egui::Context) {
        while let Some(event) = self.desktop.poll() {
            match event {
                DesktopEvent::Hotkey(id) => {
                    let action = self.desktop.action_for(id).unwrap_or("openApp").to_string();
                    self.apply_hotkey(&action, ctx);
                }
                DesktopEvent::Tray(action) => self.apply_desktop_action(action, ctx),
            }
        }
    }

    fn apply_hotkey(&mut self, action: &str, ctx: &egui::Context) {
        match action {
            "openApp" => {
                if self.view.visible && self.view.surface.is_none() && self.view.popup.is_none() {
                    self.view.visible = false;
                    self.visible_target = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                } else {
                    self.view.visible = true;
                    self.visible_target = true;
                    self.enter_started = Instant::now();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
            }
            "openLastConversation" | "openTasks" => {
                if action == "openTasks" {
                    self.view.popup = Some(Popup::Tasks);
                } else {
                    self.view.surface = Some(Surface::Chat);
                    self.refresh_history();
                }
                self.view.visible = true;
                self.visible_target = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            "openAppTerminal" => {
                self.view.mode = Mode::Terminal;
                self.view.visible = true;
                self.visible_target = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            "openPaste" => {
                self.view.surface = Some(Surface::Paste);
                self.view.visible = true;
                self.visible_target = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            "openNotes" => {
                self.view.surface = Some(Surface::Notes);
                self.view.visible = true;
                self.visible_target = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            "openCode" => {
                self.view.surface = Some(Surface::Code);
                self.view.visible = true;
                self.visible_target = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            "toggleCodeMode" => {
                self.view.surface = if self.view.surface == Some(Surface::Code) {
                    Some(Surface::Chat)
                } else {
                    Some(Surface::Code)
                };
                self.view.visible = true;
                self.visible_target = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            "togglePin" => {
                self.view.pin = !self.view.pin;
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if self.view.pin {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                }));
            }
            _ => {}
        }
    }

    fn apply_desktop_action(&mut self, action: TrayAction, ctx: &egui::Context) {
        match action {
            TrayAction::Toggle => {
                self.view.visible = !self.view.visible;
                self.visible_target = self.view.visible;
                if self.view.visible {
                    self.enter_started = Instant::now();
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(self.view.visible));
            }
            TrayAction::OpenChat => {
                self.view.surface = Some(Surface::Chat);
                self.view.visible = true;
                self.visible_target = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            TrayAction::OpenTasks => {
                self.view.popup = Some(Popup::Tasks);
                self.view.visible = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            TrayAction::OpenNotes => {
                self.view.surface = Some(Surface::Notes);
                self.view.visible = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            TrayAction::OpenPaste => {
                self.view.surface = Some(Surface::Paste);
                self.view.visible = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            TrayAction::OpenSettings => {
                self.open_settings(None);
                self.view.visible = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            TrayAction::NewConversation => {
                self.new_conversation();
                self.view.visible = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            TrayAction::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    fn handle_global_keys(&mut self, ctx: &egui::Context) {
        let (escape, alt_space) = ctx.input(|input| {
            (
                input.key_pressed(egui::Key::Escape),
                input.key_pressed(egui::Key::Space) && input.modifiers.alt,
            )
        });
        if alt_space {
            self.apply_desktop_action(TrayAction::Toggle, ctx);
        }
        if escape {
            if self.view.settings.is_some() {
                self.view.settings = None;
            } else if self.view.popup.is_some() || self.view.chat.history_open {
                self.view.popup = None;
                self.view.chat.history_open = false;
            } else if self.view.launcher.visible {
                self.view.launcher.visible = false;
            } else if self.view.surface.is_some() {
                self.view.surface = None;
            } else {
                self.view.visible = false;
                self.visible_target = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
        }
        let (up, down) = ctx.input(|input| {
            (
                input.key_pressed(egui::Key::ArrowUp),
                input.key_pressed(egui::Key::ArrowDown),
            )
        });
        if self.view.launcher.visible {
            let len = self.view.launcher.items.len();
            if down && len > 0 {
                self.view.launcher.selected = (self.view.launcher.selected + 1) % len;
            }
            if up && len > 0 {
                self.view.launcher.selected = self.view.launcher.selected.saturating_sub(1);
            }
        }
    }

    fn place_window(&mut self, ctx: &egui::Context) {
        if self.window_placed {
            return;
        }
        self.window_placed = true;
        if let Some(monitor) = ctx.input(|input| input.viewport().monitor_size) {
            let x = (monitor.x - WINDOW_WIDTH) / 2.0;
            let y = monitor.y - WINDOW_HEIGHT - BOTTOM_MARGIN;
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(x, y)));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn sync_settings_window(&mut self, ctx: &egui::Context) {
        let open = self.view.settings.is_some();
        if open == self.settings_open_prev {
            return;
        }
        self.settings_open_prev = open;
        if open {
            let (width, height) = settings_window_size();
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(width, height)));
            if let Some(monitor) = ctx.input(|input| input.viewport().monitor_size) {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                    (monitor.x - width) / 2.0,
                    (monitor.y - height) / 2.0,
                )));
            }
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                WINDOW_WIDTH,
                WINDOW_HEIGHT,
            )));
            if let Some(monitor) = ctx.input(|input| input.viewport().monitor_size) {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                    (monitor.x - WINDOW_WIDTH) / 2.0,
                    monitor.y - WINDOW_HEIGHT - BOTTOM_MARGIN,
                )));
            }
            self.window_placed = true;
        }
    }
}

/// Sums the usage reported by the provider; the native port never estimates
/// tokens, matching the Electron context meter.
fn compute_context(rows: &[ChatRow], model: &str) -> ContextView {
    let mut total_tokens = 0u64;
    let mut cost = 0.0f64;
    let mut has_cost = false;
    for row in rows {
        let Some(usage) = &row.usage else {
            continue;
        };
        let prompt = usage.prompt_tokens.unwrap_or(0.0);
        let completion = usage.completion_tokens.unwrap_or(0.0);
        total_tokens += usage
            .total_tokens
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(prompt + completion) as u64;
        if let Some(value) = usage.cost.filter(|value| value.is_finite()) {
            cost += value;
            has_cost = true;
        }
    }
    let max_tokens = covenant_core::models::get_chat_model_any(model)
        .map(|option| option.max_context_tokens)
        .or_else(|| {
            covenant_core::models::get_model_capabilities(model)
                .map(|option| option.max_context_tokens)
        })
        .unwrap_or(1_000_000);
    ContextView {
        total_tokens,
        max_tokens,
        total_cost: cost,
        has_cost,
    }
}

impl eframe::App for CovenantApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    /// Non-painting work: runs before every frame and also while the window is
    /// hidden (global shortcuts, stream events, persistence).
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.05);
        self.last_frame = now;

        self.place_window(ctx);
        self.sync_settings_window(ctx);
        self.poll_desktop(ctx);
        self.handle_global_keys(ctx);

        // Enter/leave animation (0.32 s in, 0.16 s out).
        if self.visible_target && self.entered < 1.0 {
            self.entered = (self.entered + dt / 0.32).min(1.0);
            ctx.request_repaint();
        } else if !self.visible_target && self.entered > 0.0 {
            self.entered = (self.entered - dt / 0.16).max(0.0);
            ctx.request_repaint();
        }
        self.view.enter_progress = self.entered;
        self.view.visible = self.view.visible && self.visible_target;

        self.poll_terminal();

        // Drain background events (bounded per frame so paint time stays flat).
        for event in self.runtime.drain(64) {
            match event {
                AppEvent::Chat(event) => self.apply_stream_event(event),
                AppEvent::ChatFinished { message_id, stopped } => {
                    if let Some(row) = self.view.chat.rows.iter_mut().find(|row| row.id == message_id) {
                        row.streaming = false;
                        row.stopped = stopped;
                    }
                    self.view.chat.busy = false;
                    self.stream_cancel = None;
                    self.persist_conversation_message();
                }
                AppEvent::ChatError { message_id, error } => {
                    self.fail_stream(&message_id, &error);
                }
                AppEvent::Toast { text, error } => self.toast(text, error),
                AppEvent::TerminalData { data, .. } => {
                    let text = String::from_utf8_lossy(&data).to_string();
                    for line in text.split('\n') {
                        self.view.terminal.lines.push(state::TerminalLine {
                            cells: vec![state::TerminalCell {
                                text: line.to_string(),
                                fg: [230, 230, 230],
                                bg: None,
                                bold: false,
                                italic: false,
                                underline: false,
                            }],
                            wrapped: false,
                        });
                    }
                }
                AppEvent::SettingsFeedback { ok, text } => {
                    if let Some(settings) = self.view.settings.as_mut() {
                        settings.feedback = Some((ok, text));
                    }
                }
                AppEvent::TrayAction(action) => self.apply_desktop_action(action, ctx),
                _ => {}
            }
        }

        // Idle discipline: only schedule frames when something is moving.
        if !self.view.visible
            || self.view.chat.busy
            || self.view.terminal.running
            || self.view.tasks.xp_toast.is_some()
            || self.entered < 1.0
        {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let theme = self.theme.clone();
        let mut actions = Vec::new();
        views::draw(&mut self.view, ui, &theme, &mut actions, self.entered);
        let had_actions = !actions.is_empty();
        for action in actions {
            self.handle_action(action, &ctx);
        }
        if had_actions {
            ctx.request_repaint();
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(mut pty) = self.pty.take() {
            let _ = pty.kill();
        }
        self.cancel_stream();
        self.persist();
        self.persist_chat();
    }
}
