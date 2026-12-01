//! Settings window: 1024×576, 40 px title bar, 256 px sidebar, cards.
//! Mirrors design audit §3.9 and the 13 tabs from UX audit §5.

use egui::{
    Align, Align2, Color32, FontId, Frame, Layout, Margin, Rect, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, Ui, Vec2,
};
use covenant_ui::components::{glass_panel, icon_button, primary_button, section_card, text_input, toggle};
use covenant_ui::icons::Icon;
use covenant_ui::theme::{radius, spacing, type_scale, UiTheme};

use crate::state::{AppView, SettingsTab, UiAction};

const TITLEBAR: f32 = 40.0;
const SIDEBAR: f32 = 256.0;

pub fn draw(app: &mut AppView, ui: &mut Ui, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let screen = ui.max_rect();
    {
            let panel = screen.shrink(0.5);
            glass_panel(ui.painter(), panel, 12.0, theme, true, true, 1);
            ui.painter().rect_stroke(
                panel,
                radius::corner(12.0),
                Stroke::new(1.0, theme.n800().gamma_multiply(0.85)),
                StrokeKind::Inside,
            );

            draw_titlebar(ui, panel, app, theme, actions);

            let body = Rect::from_min_max(
                egui::pos2(panel.left(), panel.top() + TITLEBAR),
                panel.right_bottom(),
            );
            let sidebar = Rect::from_min_size(body.left_top(), Vec2::new(SIDEBAR, body.height()));
            ui.painter()
                .rect_filled(sidebar, 0.0, theme.n950().gamma_multiply(0.85));
            ui.painter().line_segment(
                [sidebar.right_top(), sidebar.right_bottom()],
                Stroke::new(1.0, theme.n800()),
            );
            draw_sidebar(ui, sidebar, app, theme, actions);

            let main = Rect::from_min_max(
                egui::pos2(sidebar.right(), body.top()),
                body.right_bottom(),
            );
            draw_main(ui, main, app, theme, actions);
    }
}

fn draw_titlebar(
    ui: &mut Ui,
    panel: Rect,
    app: &mut AppView,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
) {
    let bar = Rect::from_min_size(panel.left_top(), Vec2::new(panel.width(), TITLEBAR));
    ui.painter()
        .rect_filled(bar, 0.0, theme.n900().gamma_multiply(0.40));
    ui.painter().line_segment(
        [bar.left_bottom(), bar.right_bottom()],
        Stroke::new(1.0, theme.n800().gamma_multiply(0.80)),
    );
    let drag = ui.allocate_rect(bar, Sense::click_and_drag());
    if drag.drag_started() {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    let is_mac = cfg!(target_os = "macos");
    ui.painter().text(
        egui::pos2(bar.left() + if is_mac { 76.0 } else { 16.0 }, bar.center().y),
        Align2::LEFT_CENTER,
        "Covenant Settings",
        FontId::proportional(12.0),
        theme.n500(),
    );
    if !is_mac {
        let mut right = bar.right() - 12.0;
        right -= 28.0;
        let close = Rect::from_min_size(egui::pos2(right, bar.center().y - 14.0), Vec2::splat(28.0));
        let hovered = ui.rect_contains_pointer(close);
        if hovered {
            ui.painter().rect_filled(close, radius::corner(6.0), theme.danger[6].gamma_multiply(0.2));
        }
        covenant_ui::icons::paint_icon(
            ui.painter(),
            close.shrink(8.0),
            Icon::Close,
            if hovered { theme.danger[3] } else { theme.n400() },
            1.6,
        );
        if ui.allocate_rect(close, Sense::click()).clicked() {
            actions.push(UiAction::CloseSettings);
        }
        right -= 29.0;
        let minimize = Rect::from_min_size(egui::pos2(right, bar.center().y - 14.0), Vec2::splat(28.0));
        if ui.rect_contains_pointer(minimize) {
            ui.painter().rect_filled(minimize, radius::corner(6.0), theme.n800());
        }
        covenant_ui::icons::paint_icon(ui.painter(), minimize.shrink(8.0), Icon::Minimize, theme.n400(), 1.6);
        if ui.allocate_rect(minimize, Sense::click()).clicked() {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }
    let _ = app;
}

fn draw_sidebar(
    ui: &mut Ui,
    rect: Rect,
    app: &mut AppView,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
) {
    let mut y = rect.top() + 16.0;
    let active = app.settings.as_ref().map(|settings| settings.tab);
    let mut last_group = "";
    for tab in SettingsTab::ALL {
        if tab.group() != last_group {
            if !last_group.is_empty() {
                y += 12.0;
            }
            last_group = tab.group();
            ui.painter().text(
                egui::pos2(rect.left() + 28.0, y),
                Align2::LEFT_CENTER,
                tab.group().to_uppercase(),
                FontId::proportional(10.0),
                theme.n500(),
            );
            y += 22.0;
        }
        let row = Rect::from_min_size(
            egui::pos2(rect.left() + 16.0, y),
            Vec2::new(SIDEBAR - 32.0, 38.0),
        );
        if row.bottom() > rect.bottom() - 8.0 {
            break;
        }
        let response = ui.allocate_rect(row, Sense::click());
        let selected = active == Some(tab);
        if selected {
            ui.painter().rect_filled(row, radius::corner(12.0), theme.n800());
            ui.painter().rect_stroke(
                row,
                radius::corner(12.0),
                Stroke::new(1.0, theme.n700()),
                StrokeKind::Inside,
            );
        } else if response.hovered() {
            ui.painter().rect_filled(
                row,
                radius::corner(12.0),
                theme.n800().gamma_multiply(0.55),
            );
        }
        let color = if selected { theme.n100() } else { theme.n400() };
        covenant_ui::icons::paint_icon(
            ui.painter(),
            Rect::from_center_size(egui::pos2(row.left() + 22.0, row.center().y), Vec2::splat(16.0)),
            icon_for(tab),
            color,
            1.8,
        );
        ui.painter().text(
            egui::pos2(row.left() + 40.0, row.center().y),
            Align2::LEFT_CENTER,
            tab.title(),
            FontId::proportional(14.0),
            color,
        );
        if selected {
            ui.painter()
                .circle_filled(egui::pos2(row.right() - 14.0, row.center().y), 3.0, theme.accent);
        }
        if response.clicked() {
            actions.push(UiAction::SelectTab(tab));
        }
        y += 42.0;
    }
}

fn draw_main(
    ui: &mut Ui,
    rect: Rect,
    app: &mut AppView,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
) {
    let Some(mut settings) = app.settings.take() else {
        return;
    };
    let content = rect.shrink2(Vec2::new(32.0, 24.0));
    ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
        ScrollArea::vertical()
            .id_salt("settings-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(content.width());
                ui.label(
                    RichText::new("Preferences")
                        .size(12.0)
                        .color(theme.n500()),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new(settings.tab.title())
                        .size(24.0)
                        .strong()
                        .color(theme.n100()),
                );
                ui.add_space(18.0);

                if let Some((ok, message)) = settings.feedback.clone() {
                    let color = if ok { theme.positive } else { theme.danger[3] };
                    ui.label(RichText::new(message).size(12.0).color(color));
                    ui.add_space(8.0);
                }

                match settings.tab {
                    SettingsTab::General => general(ui, theme, &mut settings, actions),
                    SettingsTab::Appearance => appearance(ui, theme, app, &mut settings, actions),
                    SettingsTab::Providers => providers(ui, theme, &mut settings, actions),
                    SettingsTab::Shortcuts => shortcuts(ui, theme, &mut settings, actions),
                    SettingsTab::Terminal => terminal(ui, theme, &mut settings, actions),
                    SettingsTab::WebSearch => web_search(ui, theme, &mut settings, actions),
                    SettingsTab::Notes => notes(ui, theme, &mut settings, actions),
                    SettingsTab::Clipboard => clipboard(ui, theme, &mut settings, actions),
                    SettingsTab::Usage => usage(ui, theme, &mut settings),
                    SettingsTab::Code => code(ui, theme, &mut settings),
                    SettingsTab::Workflows => list_tab(
                        ui,
                        theme,
                        "Workflows",
                        "Shell, Python and Node workflows available from the command bar.",
                        settings.workflow_count,
                    ),
                    SettingsTab::Instructions => list_tab(
                        ui,
                        theme,
                        "Instructions",
                        "Reusable system prompts triggered with @ in the composer.",
                        settings.instruction_count,
                    ),
                    SettingsTab::McpServers => list_tab(
                        ui,
                        theme,
                        "MCP Servers",
                        "Model Context Protocol servers and their enabled tools.",
                        settings.mcp_count,
                    ),
                }
                ui.add_space(32.0);
            });
    });
    app.settings = Some(settings);
}

fn general(
    ui: &mut Ui,
    theme: &UiTheme,
    settings: &mut crate::state::SettingsView,
    actions: &mut Vec<UiAction>,
) {
    section_card(ui, theme, "Startup", "Launch Covenant with your session.", |ui| {
        if toggle_row(ui, theme, "Launch on startup", "Open the command bar when you sign in.", &mut settings.launch_on_startup) {
            actions.push(UiAction::ToggleBoolean("launchOnStartup", settings.launch_on_startup));
        }
    });
    ui.add_space(16.0);
    section_card(ui, theme, "Updates", "Keep the app current.", |ui| {
        if toggle_row(ui, theme, "Automatic updates", "Check for releases at startup.", &mut settings.auto_update) {
            actions.push(UiAction::ToggleBoolean("autoUpdate", settings.auto_update));
        }
    });
    ui.add_space(16.0);
    section_card(ui, theme, "Interface", "Optional surfaces and behaviors.", |ui| {
        let mut changed = false;
        changed |= toggle_row(ui, theme, "Generative UI", "Render charts, metrics and tables inside answers.", &mut settings.generative_ui);
        changed |= toggle_row(ui, theme, "Generated surfaces", "Allow sandboxed custom visuals (disabled in the native build).", &mut settings.generated_ui);
        changed |= toggle_row(ui, theme, "Collapse reasoning", "Fold long thinking blocks once an answer starts.", &mut settings.auto_collapse);
        changed |= toggle_row(ui, theme, "Show system apps", "Include every installed application in the launcher.", &mut settings.launcher_apps);
        if changed {
            actions.push(UiAction::ToggleBoolean("interface", settings.generative_ui));
        }
    });
}

fn appearance(
    ui: &mut Ui,
    theme: &UiTheme,
    app: &mut AppView,
    settings: &mut crate::state::SettingsView,
    actions: &mut Vec<UiAction>,
) {
    ui.label(
        RichText::new("Theme")
            .size(16.0)
            .strong()
            .color(theme.n100()),
    );
    ui.add_space(8.0);
    let width = ui.available_width();
    let card_width = (width - 12.0) / 2.0;
    for row in 0..4 {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            for column in 0..2 {
                let index = row * 2 + column;
                let Some(option) = app.theme_options.get(index).cloned() else {
                    continue;
                };
                let (rect, response) = ui.allocate_exact_size(Vec2::new(card_width, 74.0), Sense::click());
                let selected = option.selected;
                let border = if selected { theme.accent } else { theme.n800() };
                ui.painter().rect_filled(rect, radius::corner(12.0), theme.n900());
                let preview = Rect::from_min_size(rect.min + Vec2::new(6.0, 6.0), Vec2::new(rect.width() - 12.0, 40.0));
                let from = Color32::from_rgb(option.from[0], option.from[1], option.from[2]);
                let to = Color32::from_rgb(option.to[0], option.to[1], option.to[2]);
                covenant_ui::components::paint_gradient_rect(ui.painter(), preview, 8.0, from, to);
                ui.painter().text(
                    egui::pos2(rect.left() + 8.0, rect.bottom() - 18.0),
                    Align2::LEFT_CENTER,
                    &option.label,
                    FontId::proportional(12.5),
                    theme.n200(),
                );
                ui.painter().text(
                    egui::pos2(rect.right() - 8.0, rect.bottom() - 18.0),
                    Align2::RIGHT_CENTER,
                    if option.mode.is_dark() { "Dark" } else { "Light" },
                    FontId::proportional(9.5),
                    theme.n500(),
                );
                ui.painter().rect_stroke(rect, radius::corner(12.0), Stroke::new(if selected { 2.0 } else { 1.0 }, border), StrokeKind::Inside);
                if response.hovered() && !selected {
                    ui.painter().rect_stroke(rect, radius::corner(12.0), Stroke::new(1.0, theme.n600()), StrokeKind::Inside);
                }
                if response.clicked() {
                    actions.push(UiAction::SetTheme(option.gradient.clone()));
                }
            }
        });
        ui.add_space(8.0);
    }

    ui.add_space(10.0);
    section_card(ui, theme, "Texture", "Subtle film grain over translucent surfaces.", |ui| {
        let mut intensity = app.texture_intensity.round() as u8;
        let slider = egui::Slider::new(&mut intensity, 0..=100)
            .show_value(true)
            .text("Intensity");
        if ui.add(slider).changed() {
            app.texture_intensity = intensity as f32;
            actions.push(UiAction::SetTextureIntensity(intensity));
        }
    });
    ui.add_space(16.0);
    section_card(ui, theme, "Command-bar buttons", "Which module shortcuts stay visible.", |ui| {
        let labels = ["Workflow", "Tasks", "Notes", "Code"];
        for (index, label) in labels.iter().enumerate() {
            if toggle_row(ui, theme, label, "", &mut settings.button_visibility[index]) {
                actions.push(UiAction::ToggleBoolean("buttonVisibility", settings.button_visibility[index]));
            }
        }
    });
}

fn providers(
    ui: &mut Ui,
    theme: &UiTheme,
    settings: &mut crate::state::SettingsView,
    actions: &mut Vec<UiAction>,
) {
    section_card(ui, theme, "Chat provider", "Where chat requests are sent.", |ui| {
        ui.horizontal(|ui| {
            for (id, label) in [("openai", "OpenAI"), ("opencode", "OpenCode")] {
                let selected = settings.provider == id;
                let button = ui.add(
                    egui::Button::new(RichText::new(label).size(13.0).color(if selected { theme.on_accent } else { theme.n300() }))
                        .fill(if selected { theme.accent } else { theme.n900() })
                        .corner_radius(radius::corner(10.0))
                        .min_size(Vec2::new(120.0, 34.0)),
                );
                if button.clicked() {
                    settings.provider = id.to_string();
                    actions.push(UiAction::SetChatProvider(id.to_string()));
                }
            }
        });
        ui.add_space(12.0);
        ui.label(RichText::new("Model").size(12.0).color(theme.n400()));
        if settings.model_options.is_empty() {
            settings.model_options.push(settings.model.clone());
        }
        let mut selected = settings.model.clone();
        egui::ComboBox::from_id_salt("model-select")
            .selected_text(selected.clone())
            .width(320.0)
            .show_ui(ui, |ui| {
                for model in &settings.model_options {
                    ui.selectable_value(&mut selected, model.clone(), model);
                }
            });
        if selected != settings.model {
            settings.model = selected.clone();
            actions.push(UiAction::SetChatModel(selected));
        }
    });
    ui.add_space(16.0);
    section_card(ui, theme, "API key", "Stored encrypted; never exposed to the UI layer.", |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if settings.has_api_key { "Key saved" } else { "No key saved" })
                    .size(12.0)
                    .color(if settings.has_api_key { theme.positive } else { theme.n500() }),
            );
        });
        ui.add_space(8.0);
        text_input(ui, theme, "api-key", &mut settings.api_key_draft, "sk-…");
        ui.add_space(8.0);
        let enabled = !settings.api_key_draft.trim().is_empty();
        if primary_button(ui, theme, "Save key", enabled).clicked() && enabled {
            actions.push(UiAction::SaveApiKey(settings.api_key_draft.trim().to_string()));
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Admin key (usage & billing)").size(12.0).color(theme.n400()));
        text_input(ui, theme, "admin-key", &mut settings.admin_key_draft, "sk-admin-…");
        let enabled = !settings.admin_key_draft.trim().is_empty();
        if ui
            .add(egui::Button::new(RichText::new("Save admin key").size(13.0).color(theme.n200())).min_size(Vec2::new(140.0, 32.0)))
            .clicked()
            && enabled
        {
            actions.push(UiAction::SaveAdminKey(settings.admin_key_draft.trim().to_string()));
        }
    });
}

fn shortcuts(
    ui: &mut Ui,
    theme: &UiTheme,
    settings: &mut crate::state::SettingsView,
    actions: &mut Vec<UiAction>,
) {
    section_card(ui, theme, "Global shortcuts", "Work even when Covenant is hidden.", |ui| {
        for (index, (label, value)) in settings.shortcuts.clone().iter().enumerate() {
            ui.horizontal(|ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(label).size(14.0).color(theme.n100()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let recording = settings.shortcuts_recording == Some(index);
                    let text = if recording { "Press keys…" } else { value.as_str() };
                    let button = ui.add(
                        egui::Button::new(RichText::new(text).size(12.0).color(if recording { theme.accent } else { theme.n300() }))
                            .fill(theme.n950())
                            .corner_radius(radius::corner(8.0))
                            .min_size(Vec2::new(150.0, 30.0)),
                    );
                    if button.clicked() {
                        actions.push(UiAction::StartShortcutRecording(index));
                    }
                    if recording {
                        if let Some(captured) = capture_accelerator(ui) {
                            actions.push(UiAction::SetShortcut(index, captured));
                        }
                    }
                    if !value.is_empty() {
                        let clear = ui.add(
                            egui::Button::new(RichText::new("Clear").size(11.0).color(theme.n500()))
                                .fill(Color32::TRANSPARENT)
                                .min_size(Vec2::new(48.0, 26.0)),
                        );
                        if clear.clicked() {
                            actions.push(UiAction::SetShortcut(index, String::new()));
                        }
                    }
                });
            });
            ui.add_space(6.0);
        }
    });
}

fn terminal(
    ui: &mut Ui,
    theme: &UiTheme,
    settings: &mut crate::state::SettingsView,
    actions: &mut Vec<UiAction>,
) {
    section_card(ui, theme, "Terminal", "Font and shell used by every terminal tab.", |ui| {
        ui.label(RichText::new("Font family").size(12.0).color(theme.n400()));
        let mut selected = settings.terminal_font.clone();
        egui::ComboBox::from_id_salt("terminal-font")
            .selected_text(if selected.is_empty() { "System default".to_string() } else { selected.clone() })
            .width(340.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut selected, String::new(), "System default");
                for family in &settings.font_families {
                    ui.selectable_value(&mut selected, family.clone(), family);
                }
            });
        if selected != settings.terminal_font {
            settings.terminal_font = selected.clone();
            actions.push(UiAction::SetTerminalFont(selected));
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Preferred shell").size(12.0).color(theme.n400()));
        text_input(ui, theme, "shell", &mut settings.preferred_shell, "/bin/zsh");
        ui.add_space(6.0);
        let enabled = !settings.preferred_shell.trim().is_empty();
        if ui
            .add(egui::Button::new(RichText::new("Save shell").size(13.0).color(theme.n200())).min_size(Vec2::new(120.0, 32.0)))
            .clicked()
            && enabled
        {
            actions.push(UiAction::SetPreferredShell(settings.preferred_shell.trim().to_string()));
        }
    });
    ui.add_space(16.0);
    section_card(ui, theme, "Preview", "Cascadia Mono · 13 px · line height 1.2.", |ui| {
        ui.painter().rect_filled(ui.available_rect_before_wrap(), radius::corner(10.0), theme.n950());
        ui.label(
            RichText::new("$ covenant --status\n  runtime  ready\n  sessions 1")
                .monospace()
                .size(13.0)
                .color(theme.n300()),
        );
    });
}

fn web_search(
    ui: &mut Ui,
    theme: &UiTheme,
    settings: &mut crate::state::SettingsView,
    actions: &mut Vec<UiAction>,
) {
    section_card(ui, theme, "Web search provider", "Auto prefers SearXNG, then native search, then OpenAI.", |ui| {
        let options = ["auto", "searxng", "openai", "tavily", "exa", "native"];
        for id in options {
            let selected = settings.web_search_provider == id;
            if ui
                .radio(selected, RichText::new(id).size(13.0).color(if selected { theme.n100() } else { theme.n400() }))
                .clicked()
            {
                settings.web_search_provider = id.to_string();
                actions.push(UiAction::SetWebSearchProvider(id.to_string()));
            }
        }
        ui.add_space(10.0);
        ui.label(RichText::new("SearXNG endpoint").size(12.0).color(theme.n400()));
        text_input(ui, theme, "searxng", &mut settings.searxng_url, "https://searx.example");
    });
    ui.add_space(16.0);
    section_card(ui, theme, "Enable", "Search is offered to models that support it.", |ui| {
        if toggle_row(ui, theme, "Web search", "Let answers cite live sources.", &mut settings.enable_web_search) {
            actions.push(UiAction::ToggleBoolean("enableWebSearch", settings.enable_web_search));
        }
    });
}

fn notes(
    ui: &mut Ui,
    theme: &UiTheme,
    settings: &mut crate::state::SettingsView,
    actions: &mut Vec<UiAction>,
) {
    section_card(ui, theme, "Meetings", "Recording and transcription defaults.", |ui| {
        if toggle_row(ui, theme, "Capture system audio", "Include other participants in the recording.", &mut settings.notes_capture_system) {
            actions.push(UiAction::ToggleBoolean("notesCaptureSystem", settings.notes_capture_system));
        }
        if toggle_row(ui, theme, "Keep audio files", "Retain the webm segments after transcription.", &mut settings.notes_keep_audio) {
            actions.push(UiAction::ToggleBoolean("notesKeepAudio", settings.notes_keep_audio));
        }
        ui.add_space(8.0);
        ui.label(
            RichText::new("Transcription always uses OpenAI (gpt-4o-transcribe-diarize by default).")
                .size(11.0)
                .color(theme.n500()),
        );
    });
}

fn clipboard(
    ui: &mut Ui,
    theme: &UiTheme,
    settings: &mut crate::state::SettingsView,
    actions: &mut Vec<UiAction>,
) {
    section_card(ui, theme, "Clipboard history", "Stored locally under the app data folder.", |ui| {
        if toggle_row(ui, theme, "Enable clipboard manager", "Watch the clipboard in the background.", &mut settings.paste_enabled) {
            actions.push(UiAction::ToggleBoolean("pasteEnabled", settings.paste_enabled));
        }
        ui.add_enabled_ui(settings.paste_enabled, |ui| {
            if toggle_row(ui, theme, "Capture images", "Store screenshots and copied images.", &mut settings.capture_images) {
                actions.push(UiAction::ToggleBoolean("captureImages", settings.capture_images));
            }
            if toggle_row(ui, theme, "Capture rich text", "Keep HTML alongside plain text.", &mut settings.capture_rich) {
                actions.push(UiAction::ToggleBoolean("captureRich", settings.capture_rich));
            }
            if toggle_row(ui, theme, "Fetch link previews", "Resolve page titles for copied URLs.", &mut settings.fetch_previews) {
                actions.push(UiAction::ToggleBoolean("fetchLinkPreviews", settings.fetch_previews));
            }
            if toggle_row(ui, theme, "OCR images", "Extract text from screenshots (requires a vision key).", &mut settings.ocr_enabled) {
                actions.push(UiAction::ToggleBoolean("ocrEnabled", settings.ocr_enabled));
            }
        });
    });
}

fn usage(ui: &mut Ui, theme: &UiTheme, settings: &mut crate::state::SettingsView) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        for (label, value) in [
            ("TOKENS", settings.usage_tokens.to_string()),
            ("MESSAGES", settings.usage_messages.to_string()),
            ("COST", format!("${:.4}", settings.usage_cost)),
        ] {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(200.0, 84.0), Sense::hover());
            ui.painter().rect_filled(rect, radius::corner(16.0), theme.n900().gamma_multiply(0.7));
            ui.painter().text(
                rect.left_top() + Vec2::new(16.0, 14.0),
                Align2::LEFT_TOP,
                label,
                FontId::proportional(10.0),
                theme.n500(),
            );
            ui.painter().text(
                rect.left_top() + Vec2::new(16.0, 38.0),
                Align2::LEFT_TOP,
                value,
                FontId::new(22.0, egui::FontFamily::Proportional),
                theme.n100(),
            );
        }
    });
    ui.add_space(16.0);
    section_card(ui, theme, "Usage & billing", "Live OpenAI/OpenCode metrics are read from the provider APIs.", |ui| {
        ui.label(
            RichText::new("Usage is recorded locally for every request. Remote organization usage requires an admin key.")
                .size(12.0)
                .color(theme.n400()),
        );
        let rect = ui.available_rect_before_wrap();
        ui.painter().rect_filled(Rect::from_min_size(rect.min, Vec2::new(rect.width(), 140.0)), radius::corner(12.0), theme.n950().gamma_multiply(0.6));
        ui.allocate_space(Vec2::new(rect.width(), 148.0));
    });
}

fn code(ui: &mut Ui, theme: &UiTheme, settings: &mut crate::state::SettingsView) {
    section_card(ui, theme, "Covenant Code", "OpenCode sessions run on a local or SSH project.", |ui| {
        ui.label(
            RichText::new("The OpenCode runtime and SSH connection manager are not wired in this build.")
                .size(12.0)
                .color(theme.n400()),
        );
        ui.add_space(6.0);
        ui.label(RichText::new(format!("Projects and sessions: {}", settings.workflow_count)).size(11.0).color(theme.n500()));
    });
}

fn list_tab(ui: &mut Ui, theme: &UiTheme, title: &str, description: &str, count: usize) {
    section_card(ui, theme, title, description, |ui| {
        ui.label(
            RichText::new(format!("{count} item(s) configured"))
                .size(12.0)
                .color(theme.n400()),
        );
        ui.add_space(6.0);
        ui.label(
            RichText::new("Management UI is pending in the native port; data loads from the same store.")
                .size(11.0)
                .color(theme.n500()),
        );
    });
}

fn toggle_row(
    ui: &mut Ui,
    theme: &UiTheme,
    title: &str,
    description: &str,
    value: &mut bool,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.set_width(ui.available_width());
        ui.vertical(|ui| {
            ui.label(
                RichText::new(title)
                    .size(14.0)
                    .color(if *value { theme.n100() } else { theme.n200() }),
            );
            if !description.is_empty() {
                ui.label(
                    RichText::new(description)
                        .size(12.0)
                        .color(theme.n400()),
                );
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if toggle(ui, theme, value).changed() {
                changed = true;
            }
        });
    });
    ui.add_space(10.0);
    changed
}

fn capture_accelerator(ui: &mut Ui) -> Option<String> {
    let mut captured = None;
    ui.input(|input| {
        for event in &input.events {
            if let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            {
                if matches!(key, egui::Key::Escape) {
                    continue;
                }
                let mut parts = Vec::new();
                if modifiers.ctrl || modifiers.command {
                    parts.push("Ctrl".to_string());
                }
                if modifiers.alt {
                    parts.push("Alt".to_string());
                }
                if modifiers.shift {
                    parts.push("Shift".to_string());
                }
                parts.push(key_name(*key));
                if !parts.is_empty() {
                    captured = Some(parts.join("+"));
                }
            }
        }
    });
    captured
}

fn key_name(key: egui::Key) -> String {
    match key {
        egui::Key::Space => "Space".into(),
        egui::Key::Enter => "Enter".into(),
        egui::Key::Tab => "Tab".into(),
        egui::Key::Escape => "Escape".into(),
        egui::Key::ArrowUp => "Up".into(),
        egui::Key::ArrowDown => "Down".into(),
        egui::Key::ArrowLeft => "Left".into(),
        egui::Key::ArrowRight => "Right".into(),
        other => format!("{other:?}"),
    }
}

fn icon_for(tab: SettingsTab) -> Icon {
    match tab {
        SettingsTab::General => Icon::Settings,
        SettingsTab::Appearance => Icon::Palette,
        SettingsTab::Shortcuts => Icon::Keyboard,
        SettingsTab::Terminal => Icon::Terminal,
        SettingsTab::Providers => Icon::Key,
        SettingsTab::WebSearch => Icon::Globe,
        SettingsTab::Workflows => Icon::Workflow,
        SettingsTab::Instructions => Icon::Sparkles,
        SettingsTab::McpServers => Icon::Server,
        SettingsTab::Notes => Icon::Notes,
        SettingsTab::Code => Icon::Code,
        SettingsTab::Usage => Icon::Dollar,
        SettingsTab::Clipboard => Icon::Clipboard,
    }
}

/// Native settings window size (design audit §3.1).
pub fn settings_window_size() -> (f32, f32) {
    (1024.0, 576.0)
}
