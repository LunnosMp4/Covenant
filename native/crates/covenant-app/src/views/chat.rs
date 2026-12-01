//! Chat surface: header, transcript, reasoning/tool rows and sources.
//! Layout follows design audit §3.4 and UX audit §4.

use egui::{
    Align, Align2, Color32, FontId, Frame, Id, Layout, Margin, Rect, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, Ui, Vec2,
};
use covenant_ui::components::{glass_panel, icon_button};
use covenant_ui::icons::Icon;
use covenant_ui::markdown::{layout_block, parse_markdown, MarkdownStyle};
use covenant_ui::theme::{radius, type_scale, UiTheme};

use crate::state::{
    AppView, ChatRow, ChatView, SourceView, StepStatus, StepView, Surface, UiAction,
};

pub fn draw_panel(ui: &mut Ui, app: &mut AppView, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let screen = ui.max_rect();
    let width = app.panel_width();
    let height = app.body_height() + 80.0;
    let rect = Rect::from_min_size(
        egui::pos2(
            screen.center().x - width / 2.0,
            screen.bottom() - crate::views::BOTTOM_MARGIN
                - crate::views::COMMAND_BAR_RESERVED
                - height,
        ),
        Vec2::new(width, height),
    );
    glass_panel(ui.painter(), rect, radius::BAR, theme, true, true, 2);

    let header = Rect::from_min_size(rect.left_top(), Vec2::new(rect.width(), 48.0));
    draw_header(ui, header, app, theme, actions);

    let body = Rect::from_min_max(
        egui::pos2(rect.left() + 8.0, header.bottom()),
        egui::pos2(rect.right() - 8.0, rect.bottom() - 8.0),
    );

    ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
        paint_transcript(ui, body, app, theme, actions);
    });

    if app.chat.wide {
        // The history rail occupies 240 px on the left with a 12 px gap.
        let rail = Rect::from_min_size(
            egui::pos2(rect.left() + 8.0, header.bottom() + 4.0),
            Vec2::new(240.0, body.height() - 8.0),
        );
        draw_history_rail(ui, rail, app, theme, actions);
    }
}

fn draw_header(
    ui: &mut Ui,
    rect: Rect,
    app: &mut AppView,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
) {
    let mut left = rect.left() + 8.0;
    let button_y = rect.center().y - 16.0;

    let pin_rect = Rect::from_min_size(egui::pos2(left, button_y), Vec2::splat(32.0));
    if icon_button(ui, pin_rect, Icon::Pin, app.pin, true, theme).clicked() {
        actions.push(UiAction::TogglePin);
    }
    left += 40.0;

    ui.painter().text(
        egui::pos2(left, rect.center().y - 8.0),
        Align2::LEFT_CENTER,
        "Conversation",
        FontId::proportional(11.0),
        theme.n500(),
    );
    ui.painter().text(
        egui::pos2(left, rect.center().y + 8.0),
        Align2::LEFT_CENTER,
        if app.chat.title.is_empty() { "New chat" } else { &app.chat.title },
        FontId::proportional(14.0),
        theme.n200(),
    );

    let mut right = rect.right() - 8.0;
    right -= 32.0;
    let close = Rect::from_min_size(egui::pos2(right, button_y), Vec2::splat(32.0));
    if icon_button(ui, close, Icon::Close, false, true, theme).clicked() {
        actions.push(UiAction::SelectSurface(None));
    }
    right -= 4.0;
    right -= 32.0;
    let expand = Rect::from_min_size(egui::pos2(right, button_y), Vec2::splat(32.0));
    if icon_button(ui, expand, if app.wide { Icon::ExpandWide } else { Icon::Expand }, app.expanded, true, theme).clicked() {
        actions.push(UiAction::ToggleExpand);
    }
    right -= 4.0;
    right -= 32.0;
    let history = Rect::from_min_size(egui::pos2(right, button_y), Vec2::splat(32.0));
    if icon_button(ui, history, Icon::History, app.chat.history_open, true, theme).clicked() {
        actions.push(UiAction::ToggleHistory);
    }
    right -= 4.0;
    if app.chat.search_open {
        let search = Rect::from_min_size(egui::pos2(right - 240.0, button_y), Vec2::new(240.0, 32.0));
        let mut query = app.chat.search_query.clone();
        let response = ui.put(
            search,
            egui::TextEdit::singleline(&mut query)
                .hint_text("Search all conversations…")
                .font(FontId::proportional(13.0))
                .text_color(theme.n100())
                .frame(egui::Frame::NONE),
        );
        if response.changed() {
            app.chat.search_query = query;
            actions.push(UiAction::SetConversationSearch(app.chat.search_query.clone()));
        }
        ui.painter().rect_stroke(
            search,
            radius::corner(8.0),
            Stroke::new(1.0, theme.n700()),
            StrokeKind::Inside,
        );
        right -= 250.0;
    }
    right -= 32.0;
    let search_button = Rect::from_min_size(egui::pos2(right, button_y), Vec2::splat(32.0));
    if icon_button(ui, search_button, Icon::Search, app.chat.search_open, true, theme).clicked() {
        app.chat.search_open = !app.chat.search_open;
        app.chat.search_query.clear();
    }

    if app.chat.history_open {
        draw_history_popover(ui, app, theme, actions, rect);
    }
}

fn paint_transcript(
    ui: &mut Ui,
    rect: Rect,
    app: &mut AppView,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
) {
    let style = MarkdownStyle::from_theme(theme);
    let mut area = ScrollArea::vertical()
        .id_salt("chat-transcript")
        .auto_shrink([false, false])
        .stick_to_bottom(true);
    if app.chat.wide {
        let rail = 240.0 + 12.0;
        area = area.max_width(rect.width() - rail);
    }
    ui.scope_builder(
        egui::UiBuilder::new().max_rect(rect.shrink2(Vec2::new(8.0, 4.0))),
        |ui| {
            area.show(ui, |ui| {
                if app.chat.rows.is_empty() && !app.chat.busy {
                    ui.add_space(90.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("Ask anything — the answer streams here.")
                                .size(12.0)
                                .color(theme.n500()),
                        );
                    });
                    return;
                }
                for (index, row) in app.chat.rows.iter().enumerate() {
                    let is_last = index + 1 == app.chat.rows.len();
                    draw_row(ui, row, is_last, app.chat.wide, theme, &style, actions);
                }
                if app.chat.busy && app.chat.rows.last().map(|row| row.content.is_empty()).unwrap_or(true) {
                    draw_typing(ui, theme);
                }
            });
        },
    );
    if app.chat.busy {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(80));
    }
}

fn draw_row(
    ui: &mut Ui,
    row: &ChatRow,
    is_last: bool,
    wide: bool,
    theme: &UiTheme,
    style: &MarkdownStyle,
    actions: &mut Vec<UiAction>,
) {
    let full = wide || !row.parts.is_empty();
    let max_width = if full {
        ui.available_width() - 12.0
    } else {
        (ui.available_width() * 0.78).max(220.0)
    };
    if row.role == covenant_core::chat::ChatRole::User {
        ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
            Frame::new()
                .fill(theme.user_bg)
                .stroke(Stroke::new(1.0, theme.user_border))
                .corner_radius(radius::corner(16.0))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_max_width(max_width.min(520.0));
                    ui.label(
                        RichText::new(&row.content)
                            .size(type_scale::CHAT)
                            .line_height(Some(21.0))
                            .color(theme.user_text),
                    );
                });
        });
        ui.add_space(12.0);
        return;
    }

    let mut bubble = Frame::new()
        .fill(theme.assistant_bg)
        .stroke(Stroke::new(1.0, theme.assistant_border))
        .corner_radius(radius::corner(16.0))
        .inner_margin(Margin::symmetric(12, 8));
    if row.content.is_empty() && row.reasoning.is_empty() && row.steps.is_empty() {
        bubble = bubble.stroke(Stroke::NONE).fill(Color32::TRANSPARENT);
    }
    bubble.show(ui, |ui| {
        ui.set_max_width(max_width);
        if !row.reasoning.is_empty() || !row.steps.is_empty() {
            draw_reasoning(ui, row, theme, actions);
        }
        if !row.content.is_empty() {
            let blocks = parse_markdown(&row.content);
            for block in &blocks {
                if let Some(job) = layout_block(block, style, ui.available_width().min(max_width)) {
                    match block {
                        covenant_ui::markdown::Block::Code { language, code } => {
                            draw_code_block(ui, language, code, theme, actions);
                        }
                        _ => {
                            ui.label(job);
                        }
                    }
                }
            }
            if row.streaming {
                ui.painter().circle_filled(
                    egui::pos2(ui.cursor().left() + 2.0, ui.cursor().top() + 8.0),
                    2.0,
                    theme.accent,
                );
            }
        }
        if !row.sources.is_empty() {
            draw_sources(ui, &row.sources, theme);
        }
        if let Some(usage) = &row.usage {
            let footer = usage_footer(usage);
            ui.add_space(4.0);
            ui.label(
                RichText::new(footer)
                    .size(11.0)
                    .color(theme.n500()),
            );
        }
        if is_last && !row.streaming && !row.content.is_empty() {
            let copy = ui.allocate_response(Vec2::new(24.0, 18.0), Sense::click());
            covenant_ui::icons::paint_icon(ui.painter(), copy.rect.shrink(4.0), Icon::Copy, theme.n500(), 1.8);
            if copy.clicked() {
                actions.push(UiAction::CopyMessage(row.content.clone()));
            }
        }
    });
    ui.add_space(12.0);
}

fn draw_reasoning(ui: &mut Ui, row: &ChatRow, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let open = row.streaming;
    let header = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (chevron, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
        covenant_ui::icons::paint_icon(ui.painter(), chevron, Icon::ChevronRight, theme.n500(), 1.8);
        ui.label(
            RichText::new(row.reasoning_title.as_deref().unwrap_or("Thinking…"))
                .size(12.0)
                .color(if row.streaming { theme.accent } else { theme.n400() }),
        );
    });
    let _ = header;
    if open && !row.reasoning.is_empty() {
        Frame::new()
            .inner_margin(Margin::symmetric(14, 4))
            .show(ui, |ui| {
                ui.painter().vline(
                    ui.cursor().left() - 14.0,
                    ui.cursor().top()..=ui.cursor().top() + 40.0,
                    Stroke::new(2.0, theme.n700()),
                );
                ui.label(
                    RichText::new(&row.reasoning)
                        .size(12.0)
                        .line_height(Some(18.0))
                        .color(theme.n400()),
                );
            });
    }
    for step in &row.steps {
        match step {
            StepView::WebSearch {
                query,
                status,
                sources,
                ..
            } => {
                let (icon, color) = match status {
                    StepStatus::Running => (Icon::Search, theme.accent),
                    StepStatus::Done => (Icon::Globe, theme.n500()),
                    StepStatus::Error => (Icon::Alert, theme.danger[4]),
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                    covenant_ui::icons::paint_icon(ui.painter(), rect, icon, color, 1.8);
                    ui.label(RichText::new(format!("Web search · {query}")).size(12.0).color(theme.n400()));
                });
                if !sources.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        for source in sources.iter().take(5) {
                            ui.label(
                                RichText::new(host_of(&source.url))
                                    .size(10.5)
                                    .color(theme.n500()),
                            );
                        }
                    });
                }
            }
            StepView::Tool {
                name,
                server,
                query,
                status,
                content,
            } => {
                let color = match status {
                    StepStatus::Running => theme.accent,
                    StepStatus::Done => theme.n500(),
                    StepStatus::Error => theme.danger[4],
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                    covenant_ui::icons::paint_icon(ui.painter(), rect, Icon::Tool, color, 1.8);
                    let label = match server {
                        Some(server) => format!("{server} › {name}"),
                        None => name.clone(),
                    };
                    ui.label(RichText::new(label).size(12.0).color(theme.n400()));
                    if let Some(query) = query {
                        ui.label(RichText::new(truncate(query, 42)).size(11.0).color(theme.n500()));
                    }
                });
                if let Some(content) = content {
                    Frame::new()
                        .fill(theme.n950())
                        .corner_radius(radius::corner(6.0))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_max_height(120.0);
                            ui.label(
                                RichText::new(truncate(content, 400))
                                    .size(11.0)
                                    .monospace()
                                    .color(theme.n400()),
                            );
                        });
                }
            }
            StepView::Reasoning(text) => {
                ui.label(RichText::new(text).size(12.0).color(theme.n400()));
            }
        }
    }
    ui.add_space(6.0);
}

fn draw_sources(ui: &mut Ui, sources: &[SourceView], theme: &UiTheme) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
        covenant_ui::icons::paint_icon(ui.painter(), rect, Icon::Globe, theme.n500(), 1.8);
        ui.label(
            RichText::new(format!("Sources · {}", sources.len()))
                .size(11.0)
                .color(theme.n500()),
        );
    });
    for source in sources.iter().take(4) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(
                RichText::new(host_of(&source.url))
                    .size(10.0)
                    .color(theme.n500()),
            );
            ui.label(
                RichText::new(truncate(&source.title, 60))
                    .size(10.5)
                    .color(theme.n300()),
            );
        });
    }
}

fn draw_code_block(
    ui: &mut Ui,
    language: &str,
    code: &str,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
) {
    Frame::new()
        .fill(theme.n950())
        .corner_radius(radius::corner(12.0))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(language.to_uppercase())
                        .size(11.0)
                        .color(theme.n500()),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let copy = ui.allocate_response(Vec2::splat(20.0), Sense::click());
                    covenant_ui::icons::paint_icon(ui.painter(), copy.rect, Icon::Copy, theme.n500(), 1.8);
                    if copy.clicked() {
                        actions.push(UiAction::CopyMessage(code.to_string()));
                    }
                });
            });
            ui.label(
                RichText::new(code)
                    .size(12.0)
                    .monospace()
                    .color(theme.n300()),
            );
        });
    ui.add_space(6.0);
}

fn draw_typing(ui: &mut Ui, theme: &UiTheme) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let time = ui.input(|input| input.time) as f32;
        for index in 0..3 {
            let phase = (time * 2.0 - index as f32 * 0.28).rem_euclid(1.0);
            let alpha = 0.28 + 0.57 * (phase * std::f32::consts::PI).sin().max(0.0);
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(5.0), Sense::hover());
            ui.painter()
                .circle_filled(rect.center(), 2.5, theme.n400().gamma_multiply(alpha));
        }
    });
    ui.ctx().request_repaint();
}

fn draw_history_rail(
    ui: &mut Ui,
    rect: Rect,
    app: &mut AppView,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
) {
    ui.painter().rect_filled(rect, radius::corner(12.0), Color32::from_white_alpha(6));
    ui.painter().text(
        rect.left_top() + Vec2::new(12.0, 12.0),
        Align2::LEFT_TOP,
        "HISTORY",
        FontId::proportional(10.0),
        theme.n500(),
    );
    let new = Rect::from_min_size(
        egui::pos2(rect.left() + 8.0, rect.top() + 30.0),
        Vec2::new(rect.width() - 16.0, 30.0),
    );
    let response = ui.allocate_rect(new, Sense::click());
    if response.hovered() {
        ui.painter().rect_filled(new, radius::corner(8.0), theme.n800());
    }
    covenant_ui::icons::paint_icon(
        ui.painter(),
        Rect::from_center_size(egui::pos2(new.left() + 14.0, new.center().y), Vec2::splat(12.0)),
        Icon::Plus,
        theme.n300(),
        1.8,
    );
    ui.painter().text(
        egui::pos2(new.left() + 28.0, new.center().y),
        Align2::LEFT_CENTER,
        "New chat",
        FontId::proportional(12.0),
        theme.n200(),
    );
    if response.clicked() {
        actions.push(UiAction::NewConversation);
    }
    let mut row = Rect::from_min_size(
        egui::pos2(rect.left() + 8.0, rect.top() + 66.0),
        Vec2::new(rect.width() - 16.0, 34.0),
    );
    for entry in &app.chat.history {
        if row.bottom() > rect.bottom() - 8.0 {
            break;
        }
        let response = ui.allocate_rect(row, Sense::click());
        if response.clicked() {
            actions.push(UiAction::LoadConversation(entry.id.clone()));
        }
        if entry.active {
            ui.painter().rect_filled(row, radius::corner(8.0), Color32::from_white_alpha(12));
        } else if response.hovered() {
            ui.painter().rect_filled(row, radius::corner(8.0), Color32::from_white_alpha(8));
        }
        ui.painter().text(
            egui::pos2(row.left() + 8.0, row.center().y),
            Align2::LEFT_CENTER,
            truncate(&entry.title, 28),
            FontId::proportional(12.0),
            if entry.active { theme.n100() } else { theme.n300() },
        );
        row = row.translate(Vec2::new(0.0, 38.0));
    }
}

fn draw_history_popover(
    ui: &mut Ui,
    app: &mut AppView,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
    header: Rect,
) {
    let rect = Rect::from_min_size(
        egui::pos2(header.right() - 328.0, header.top() + 40.0),
        Vec2::new(320.0, 300.0),
    );
    glass_panel(ui.painter(), rect, 12.0, theme, false, true, 2);
    ui.painter()
        .rect_filled(rect, radius::corner(12.0), theme.n950().gamma_multiply(0.92));
    let mut row = Rect::from_min_size(
        rect.left_top() + Vec2::new(8.0, 10.0),
        Vec2::new(rect.width() - 16.0, 34.0),
    );
    for entry in &app.chat.history {
        if row.bottom() > rect.bottom() {
            break;
        }
        let response = ui.allocate_rect(row, Sense::click());
        if entry.active {
            ui.painter().rect_filled(row, radius::corner(8.0), theme.n800());
        }
        ui.painter().text(
            row.left_center() + Vec2::new(8.0, 0.0),
            Align2::LEFT_CENTER,
            truncate(&entry.title, 32),
            FontId::proportional(12.0),
            theme.n200(),
        );
        ui.painter().text(
            row.right_center() - Vec2::new(8.0, 0.0),
            Align2::RIGHT_CENTER,
            entry.message_count.to_string(),
            FontId::proportional(10.0),
            theme.n500(),
        );
        if response.clicked() {
            actions.push(UiAction::LoadConversation(entry.id.clone()));
            app.chat.history_open = false;
        }
        row = row.translate(Vec2::new(0.0, 38.0));
    }
}

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(|host| host.trim_start_matches("www.").to_string()))
        .unwrap_or_else(|| url.to_string())
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// `>1.2ktk · 300tk · $0.0004`, using reported usage only.
fn usage_footer(usage: &covenant_core::chat::ChatUsage) -> String {
    fn count(value: f64) -> String {
        if value >= 1_000_000.0 {
            format!("{:.1}M", value / 1_000_000.0)
        } else if value >= 1_000.0 {
            format!("{:.1}k", value / 1_000.0)
        } else {
            format!("{value:.0}")
        }
    }
    let prompt = usage.prompt_tokens.unwrap_or(0.0);
    let completion = usage.completion_tokens.unwrap_or(0.0);
    let mut parts = vec![format!(">{}tk", count(prompt)), format!("{}tk", count(completion))];
    match usage.cost.filter(|value| value.is_finite()) {
        Some(cost) => parts.push(format!("${cost:.4}")),
        None => parts.push(format!("{}tk", count(usage.total_tokens.unwrap_or(prompt + completion)))),
    }
    parts.join(" · ")
}
