//! Command-bar surface: the floating 750 px input, its toolbar and transient
//! popups. Geometry and states are taken from the design audit (§3.2, §3.10).

use egui::{
    Align2, Color32, FontId, Id, Margin, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2,
};
use covenant_ui::components::{self, glass_panel, icon_button, kbd};
use covenant_ui::icons::Icon;
use covenant_ui::theme::{radius, spacing, type_scale, UiTheme};

use crate::state::{AppView, ChatAttachment, LauncherView, VoiceState};
use crate::state::UiAction;
use crate::views::{self, BAR_HEIGHT, BAR_WIDTH, BOTTOM_MARGIN};

const BUTTON: f32 = 32.0;
const BUTTON_GAP: f32 = 4.0;
const BUTTON_BOTTOM: f32 = 10.0;

/// Height of the bar for the current number of input lines (1..=4).
pub fn bar_height(query: &str) -> f32 {
    let lines = query.split('\n').count().clamp(1, 4);
    BAR_HEIGHT + (lines.saturating_sub(1) as f32) * 28.0
}

pub fn bar_rect(screen: Rect, height: f32) -> Rect {
    Rect::from_min_size(
        egui::pos2(
            screen.center().x - BAR_WIDTH / 2.0,
            screen.bottom() - BOTTOM_MARGIN - height,
        ),
        Vec2::new(BAR_WIDTH, height),
    )
}

/// Draws the bar and returns the input response (used for focus/keys).
pub fn draw(
    ui: &mut Ui,
    view: &mut AppView,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
    enter: f32,
) -> Option<Response> {
    let screen = ui.max_rect();
    let height = bar_height(&view.query);
    let mut rect = bar_rect(screen, height);
    // 0.32 s critically damped entry: 24 px rise and 0.97→1 scale.
    let eased = 1.0 - (1.0 - enter).powi(3);
    rect = Rect::from_center_size(
        rect.center() + Vec2::new(0.0, (1.0 - eased) * 24.0),
        rect.size() * (0.97 + 0.03 * eased),
    );

    let painter = ui.painter();
    glass_panel(painter, rect, radius::BAR, theme, true, true, 2);

    // Film grain: 1 px dots at 0.22 max opacity; intensity comes from config.
    if view.texture_intensity > 0.001 {
        views::paint_texture(painter, rect, radius::BAR, view.texture_intensity);
    }

    let content_bottom = rect.bottom() - 8.0;
    let button_y = content_bottom - BUTTON_BOTTOM - BUTTON;
    let settings_rect = Rect::from_min_size(
        egui::pos2(rect.left() + 12.0, button_y),
        Vec2::splat(BUTTON),
    );
    let settings = icon_button(
        ui,
        settings_rect,
        Icon::Settings,
        view.popup == Some(crate::state::Popup::Settings),
        true,
        theme,
    );
    if settings.clicked() {
        actions.push(UiAction::OpenPopup(if view.popup == Some(crate::state::Popup::Settings) {
            None
        } else {
            Some(crate::state::Popup::Settings)
        }));
    }

    // Right-hand toolbar.
    let mut right = rect.right() - 12.0;
    let modules: [(Icon, bool, &'static str); 4] = [
        (Icon::Code, true, "code"),
        (Icon::Notes, true, "notes"),
        (Icon::Tasks, true, "tasks"),
        (Icon::Workflow, true, "workflow"),
    ];
    for (icon, enabled, name) in modules {
        if !enabled {
            continue;
        }
        right -= BUTTON;
        let button = Rect::from_min_size(egui::pos2(right, button_y), Vec2::splat(BUTTON));
        let response = icon_button(ui, button, icon, false, true, theme);
        if response.clicked() {
            actions.push(match name {
                "tasks" => UiAction::OpenPopup(Some(crate::state::Popup::Tasks)),
                "workflow" => UiAction::OpenPopup(Some(crate::state::Popup::Workflow)),
                "notes" => UiAction::SelectSurface(Some(crate::state::Surface::Notes)),
                _ => UiAction::SelectSurface(Some(crate::state::Surface::Code)),
            });
        }
        right -= BUTTON_GAP;
    }

    right -= BUTTON;
    let attach_rect = Rect::from_min_size(egui::pos2(right, button_y), Vec2::splat(BUTTON));
    let attach = icon_button(ui, attach_rect, Icon::Image, !view.attachments.is_empty(), true, theme);
    if attach.clicked() {
        actions.push(UiAction::OpenPopup(Some(crate::state::Popup::Images)));
    }
    right -= BUTTON_GAP;

    right -= BUTTON;
    let mic_rect = Rect::from_min_size(egui::pos2(right, button_y), Vec2::splat(BUTTON));
    let recording = view.voice.state == VoiceState::Recording;
    let mic = icon_button(ui, mic_rect, Icon::Mic, recording, true, theme);
    if mic.clicked() {
        actions.push(UiAction::ToggleMode);
    }
    right -= BUTTON_GAP;

    right -= BUTTON;
    let submit_rect = Rect::from_min_size(egui::pos2(right, button_y), Vec2::splat(BUTTON));
    let can_send = !view.query.trim().is_empty() || view.chat.busy;
    let submit = if view.chat.busy {
        icon_button(ui, submit_rect, Icon::Stop, true, true, theme)
    } else {
        icon_button(ui, submit_rect, Icon::Send, false, can_send, theme)
    };
    if submit.clicked() {
        actions.push(if view.chat.busy {
            UiAction::CancelStream
        } else {
            UiAction::Submit
        });
    }

    // Image-count badge on the attach button.
    if !view.attachments.is_empty() {
        let badge = Rect::from_center_size(
            attach_rect.right_top() + Vec2::new(-4.0, 5.0),
            Vec2::splat(14.0),
        );
        ui.painter().circle_filled(badge.center(), 7.0, theme.accent);
        ui.painter().text(
            badge.center(),
            Align2::CENTER_CENTER,
            view.attachments.len().to_string(),
            FontId::proportional(8.0),
            theme.on_accent,
        );
    }

    // Input: starts after the settings button and ends at the toolbar.
    let input_left = settings_rect.right() + 8.0;
    let input_right = right - 8.0;
    let input_rect = Rect::from_min_max(
        egui::pos2(input_left, rect.top() + 8.0),
        egui::pos2(input_right, content_bottom),
    );

    let input = if recording {
        paint_voice_matrix(ui, input_rect, view, theme);
        None
    } else {
        let focused = ui.memory(|memory| memory.has_focus(Id::new("covenant-input")));
        let text_color = if theme.mode.is_dark() {
            Color32::from_rgb(0xF5, 0xF5, 0xF5)
        } else {
            Color32::from_rgb(0x17, 0x17, 0x17)
        };
        let editing = egui::TextEdit::multiline(&mut view.query)
            .id(Id::new("covenant-input"))
            .font(FontId::new(type_scale::INPUT, egui::FontFamily::Proportional))
            .text_color(text_color)
            .hint_text(
                egui::RichText::new(match view.surface {
                    Some(crate::state::Surface::Code) => "Ask Covenant Code to change something…",
                    Some(crate::state::Surface::Notes) => "Search notes…",
                    _ => "What can I help you with today?",
                })
                .color(theme.n500())
                .font(FontId::new(type_scale::INPUT, egui::FontFamily::Proportional)),
            )
            .frame(egui::Frame::NONE)
            .margin(Margin::ZERO)
            .desired_width(input_rect.width())
            .desired_rows(1)
            .lock_focus(true)
            .vertical_align(egui::Align::Center);
        let response = ui.put(input_rect.shrink2(Vec2::new(8.0, 0.0)), editing);
        if !focused && view.visible {
            response.request_focus();
        }
        // `Ctrl/Cmd+Enter` submits; plain Enter submits when not composing.
        let submitted = ui.input(|input| {
            input.key_pressed(egui::Key::Enter)
                && !input.modifiers.shift
                && !input.modifiers.alt
                && response.has_focus()
        });
        if submitted {
            while view.query.ends_with('\n') {
                view.query.pop();
            }
            actions.push(UiAction::Submit);
        }
        Some(response)
    };

    if let Some(input) = &input {
        if input.has_focus() {
            // caret color follows the accent.
            ui.style_mut().visuals.text_cursor.stroke.color = theme.accent;
        }
    }

    // Launcher and instruction popups are anchored above the bar.
    let anchor = rect.left_top() - Vec2::new(0.0, 8.0);
    if view.launcher.visible {
        draw_launcher(ui, anchor, view, theme, actions);
    } else if let Some(crate::state::Surface::Chat) = view.surface {
        if !view.query.trim().is_empty() && view.launcher.items.is_empty() {
            // No results panel when the query is a chat prompt.
        }
    }

    // Attachment chips above the bar (Electron shows them in a 280 px panel).
    if view.popup == Some(crate::state::Popup::Images) {
        draw_images(ui, anchor, view, theme, actions);
    }

    input
}

fn draw_launcher(
    ui: &mut Ui,
    anchor: egui::Pos2,
    view: &mut AppView,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
) {
    let rows = view.launcher.items.len().min(8);
    let footer = 22.0;
    let row_height = 48.0;
    let height = rows as f32 * row_height + footer + 8.0;
    let width = 750.0;
    let rect = Rect::from_min_size(egui::pos2(anchor.x, anchor.y - height), Vec2::new(width, height));
    ui.painter()
        .rect_filled(rect, radius::corner(radius::BAR), Color32::TRANSPARENT);
    glass_panel(ui.painter(), rect, radius::BAR, theme, true, true, 2);

    let mut row_rect = Rect::from_min_size(
        rect.left_top() + Vec2::new(4.0, 4.0),
        Vec2::new(rect.width() - 8.0, row_height),
    );
    for (index, item) in view.launcher.items.iter().take(8).enumerate() {
        let selected = index == view.launcher.selected;
        let response = ui.allocate_rect(row_rect, Sense::click());
        if response.hovered() {
            actions.push(UiAction::HoverLauncher(index));
        }
        if response.clicked() {
            actions.push(UiAction::RunLauncher(index));
        }
        if selected {
            ui.painter().rect_filled(
                row_rect.shrink2(Vec2::new(2.0, 1.0)),
                radius::corner(10.0),
                Color32::from_rgba_unmultiplied(255, 255, 255, 16),
            );
            ui.painter().rect_stroke(
                row_rect.shrink2(Vec2::new(2.0, 1.0)),
                radius::corner(10.0),
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 26)),
                StrokeKind::Inside,
            );
            let bar = Rect::from_min_size(
                row_rect.left_center() + Vec2::new(6.0, -9.0),
                Vec2::new(2.0, 18.0),
            );
            ui.painter()
                .rect_filled(bar, radius::corner(1.0), theme.accent);
        }
        let icon_rect = Rect::from_center_size(
            egui::pos2(row_rect.left() + 24.0, row_rect.center().y),
            Vec2::splat(20.0),
        );
        let color = if selected { theme.n100() } else { theme.n400() };
        let icon = match item.kind {
            covenant_core::launcher::LauncherItemKind::App => Icon::Sparkles,
            covenant_core::launcher::LauncherItemKind::Workflow => Icon::Workflow,
            covenant_core::launcher::LauncherItemKind::Task => Icon::Tasks,
            covenant_core::launcher::LauncherItemKind::Command => Icon::Terminal,
            covenant_core::launcher::LauncherItemKind::Ai => Icon::Sparkles,
        };
        covenant_ui::icons::paint_icon(ui.painter(), icon_rect, icon, color, 1.8);
        let text_x = row_rect.left() + 42.0;
        ui.painter().text(
            egui::pos2(text_x, row_rect.center().y - 8.0),
            Align2::LEFT_CENTER,
            &item.title,
            FontId::proportional(13.0),
            if selected { theme.n100() } else { theme.n200() },
        );
        if let Some(subtitle) = &item.subtitle {
            ui.painter().text(
                egui::pos2(text_x, row_rect.center().y + 9.0),
                Align2::LEFT_CENTER,
                subtitle,
                FontId::proportional(10.5),
                theme.n500(),
            );
        }
        row_rect = row_rect.translate(Vec2::new(0.0, row_height));
    }

    ui.painter().text(
        egui::pos2(rect.left() + 14.0, rect.bottom() - 12.0),
        Align2::LEFT_CENTER,
        "↑↓ navigate    ↵ open    esc close",
        FontId::proportional(10.0),
        theme.n500(),
    );
}

fn draw_images(
    ui: &mut Ui,
    anchor: egui::Pos2,
    view: &mut AppView,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
) {
    let count = view.attachments.len();
    let height = 48.0 + (count as f32) * 52.0;
    let rect = Rect::from_min_size(
        egui::pos2(anchor.x + 750.0 - 280.0, anchor.y - height),
        Vec2::new(280.0, height),
    );
    glass_panel(ui.painter(), rect, radius::BAR, theme, true, true, 2);
    ui.painter().text(
        rect.left_top() + Vec2::new(12.0, 14.0),
        Align2::LEFT_TOP,
        format!("ATTACHMENTS · {count}"),
        FontId::proportional(10.0),
        theme.n400(),
    );
    let mut row = Rect::from_min_size(
        rect.left_top() + Vec2::new(8.0, 32.0),
        Vec2::new(rect.width() - 16.0, 44.0),
    );
    for image in &view.attachments {
        ui.painter().rect_filled(row, radius::corner(8.0), theme.n900());
        ui.painter().text(
            row.left_center() + Vec2::new(8.0, -7.0),
            Align2::LEFT_CENTER,
            truncate(&image.file_name, 28),
            FontId::proportional(11.0),
            theme.n200(),
        );
        ui.painter().text(
            row.left_center() + Vec2::new(8.0, 8.0),
            Align2::LEFT_CENTER,
            &image.mime_type,
            FontId::proportional(9.5),
            theme.n500(),
        );
        let close = Rect::from_center_size(
            egui::pos2(row.right() - 18.0, row.center().y),
            Vec2::splat(24.0),
        );
        let response = ui.allocate_rect(close, Sense::click());
        covenant_ui::icons::paint_icon(
            ui.painter(),
            close,
            Icon::Close,
            if response.hovered() { theme.n100() } else { theme.n500() },
            2.0,
        );
        if response.clicked() {
            actions.push(UiAction::RemoveAttachment(image.id.clone()));
        }
        row = row.translate(Vec2::new(0.0, 52.0));
    }
}

fn paint_voice_matrix(ui: &mut Ui, rect: Rect, view: &AppView, theme: &UiTheme) {
    ui.painter().rect_filled(rect, radius::corner(12.0), Color32::from_black_alpha(60));
    let rows = 10usize;
    let pitch = 4.0f32;
    let cols = ((rect.width() / pitch).floor() as usize).max(2);
    let cell = (rect.height() / rows as f32).min(pitch);
    let offset_x = rect.center().x - cols as f32 * pitch / 2.0;
    let offset_y = rect.center().y - cell * rows as f32 / 2.0;
    let level = view.voice.level.clamp(0.0, 1.0);
    let time = ui.input(|input| input.time) as f32;
    for col in 0..cols {
        let x = col as f32 / (cols - 1).max(1) as f32;
        let wave = (x * 5.0 + time * 2.1).sin() * 0.6
            + (x * 11.0 - time * 3.3).sin() * 0.3
            + (x * 23.0 + time * 5.0).sin() * 0.15;
        let envelope = (std::f32::consts::PI * x).sin();
        let amplitude = (0.07 + level * 0.95) * envelope * 0.85;
        let center = wave * amplitude;
        for row in 0..rows {
            let y = (row as f32 + 0.5) / rows as f32 - 0.5;
            let distance = (y - center).abs();
            let energy = (-distance * distance / 0.113f32.powi(2)).exp()
                + (-distance * distance / 0.42f32.powi(2)).exp() * 0.28;
            let alpha = energy.clamp(0.06, 1.0);
            let color = if theme.mode.is_dark() {
                Color32::from_white_alpha((alpha * 255.0) as u8)
            } else {
                Color32::from_black_alpha((alpha * 255.0) as u8)
            };
            ui.painter().circle_filled(
                egui::pos2(
                    offset_x + col as f32 * pitch + pitch / 2.0,
                    offset_y + row as f32 * cell + cell / 2.0,
                ),
                (pitch.min(cell) * 0.3).max(0.8),
                color,
            );
        }
    }
    ui.ctx().request_repaint();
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
