//! Surface composition for the native shell.
//!
//! Everything here is a pure function of [`AppView`]: view code reads state,
//! paints with the design system and pushes [`UiAction`]s. No I/O, no locks.

pub mod chat;
pub mod command_bar;
pub mod settings;

pub use settings::settings_window_size;

use egui::{
    Align2, Color32, FontId, Id, Rect, Sense, Stroke, StrokeKind, Ui, Vec2,
};
use covenant_ui::components::{glass_panel, icon_button};
use covenant_ui::icons::Icon;
use covenant_ui::theme::{radius, spacing, type_scale, UiTheme};

use crate::state::{AppView, Mode, Popup, Surface, TaskView, UiAction};

pub const BAR_WIDTH: f32 = 750.0;
pub const BAR_HEIGHT: f32 = 70.0;
pub const BOTTOM_MARGIN: f32 = 20.0;
pub const COMMAND_BAR_GAP: f32 = 8.0;
pub const COMMAND_BAR_RESERVED: f32 = 78.0;
pub const CHAT_SCROLL_HEIGHT: f32 = 300.0;
pub const UPDATE_BANNER_HEIGHT: f32 = 0.0;

/// Paints every surface for one frame.
pub fn draw(
    app: &mut AppView,
    ui: &mut Ui,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
    enter: f32,
) {
    app.enter_progress = enter;
    let screen = ui.max_rect();
    app.work_area = (screen.width(), screen.height());

    if app.settings.is_some() {
        settings::draw(app, ui, theme, actions);
        draw_toast(app, ui.ctx(), theme, actions);
        return;
    }

    // Panels sit above the reserved bar footprint.
    if app.mode == Mode::Ai {
        match app.surface {
            Some(Surface::Chat) => chat::draw_panel(ui, app, theme, actions),
            Some(Surface::Notes) => draw_notes(ui, app, theme, actions),
            Some(Surface::Paste) => draw_paste(ui, app, theme, actions),
            Some(Surface::Code) => draw_code(ui, app, theme, actions),
            None => {}
        }
    } else {
        draw_terminal(ui, app, theme, actions);
    }

    if !app.is_full_surface() {
        // The bar is drawn last so it sits above the panel shadow.
        command_bar::draw(ui, app, theme, actions, enter);
        if let Some(popup) = app.popup {
            match popup {
                Popup::Tasks => draw_tasks_popup(ui, app, theme, actions),
                Popup::Workflow => draw_workflow_popup(ui, app, theme, actions),
                Popup::Settings => draw_settings_popup(ui, app, theme, actions),
                _ => {}
            }
        }
    }

    if app.onboarding {
        draw_onboarding(app, ui.ctx(), theme, actions);
    }
    draw_toast(app, ui.ctx(), theme, actions);
    if let Some(error) = app.error.clone() {
        draw_error_banner(app, ui.ctx(), theme, actions, &error);
    }
}

/// 140×140 fractal grain approximated with a deterministic dot lattice. The
/// audit caps the overlay at 0.22; at native resolution a sparse lattice reads
/// the same as the SVG turbulence tile without a per-pixel noise pass.
pub fn paint_texture(painter: &egui::Painter, rect: Rect, radius: f32, intensity: f32) {
    let opacity = (intensity / 100.0 * 0.22).clamp(0.0, 0.22);
    if opacity <= 0.0 {
        return;
    }
    let clip = painter.with_clip_rect(rect);
    let step = 7.0;
    let mut y = rect.top() + 3.0;
    let mut row = 0u32;
    while y < rect.bottom() {
        let mut x = rect.left() + if row % 2 == 0 { 3.0 } else { 6.5 };
        while x < rect.right() {
            let alpha = (opacity * 255.0 * 0.55) as u8;
            clip.circle_filled(egui::pos2(x, y), 0.6, Color32::from_white_alpha(alpha));
            x += step;
        }
        y += step;
        row += 1;
    }
    let _ = radius;
}

fn panel_rect(screen: Rect, app: &AppView, body_height: f32) -> Rect {
    let width = app.panel_width();
    let height = body_height + 80.0;
    let bottom = if app.is_full_surface() {
        screen.bottom() - BOTTOM_MARGIN
    } else {
        screen.bottom() - BOTTOM_MARGIN - COMMAND_BAR_RESERVED
    };
    Rect::from_min_size(
        egui::pos2(screen.center().x - width / 2.0, bottom - height),
        Vec2::new(width, height),
    )
}

fn draw_code(ui: &mut Ui, app: &mut AppView, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let rect = panel_rect(ui.max_rect(), app, app.body_height());
    glass_panel(ui.painter(), rect, radius::BAR, theme, true, true, 2);
    ui.painter().text(
        rect.left_top() + Vec2::new(16.0, 16.0),
        Align2::LEFT_TOP,
        "Covenant Code",
        FontId::new(14.0, egui::FontFamily::Proportional),
        theme.n100(),
    );
    ui.painter().text(
        rect.left_top() + Vec2::new(16.0, 38.0),
        Align2::LEFT_TOP,
        "No project connected. Choose a folder to start a session.",
        FontId::new(12.0, egui::FontFamily::Proportional),
        theme.n400(),
    );
    let button = Rect::from_min_size(
        rect.left_top() + Vec2::new(16.0, 66.0),
        Vec2::new(140.0, 32.0),
    );
    let _ = icon_button(ui, button, Icon::Folder, false, true, theme);
    let close = Rect::from_center_size(
        egui::pos2(rect.right() - 20.0, rect.top() + 20.0),
        Vec2::splat(28.0),
    );
    if icon_button(ui, close, Icon::Close, false, true, theme).clicked() {
        actions.push(UiAction::SelectSurface(None));
    }
}

fn draw_terminal(ui: &mut Ui, app: &mut AppView, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let rect = panel_rect(ui.max_rect(), app, app.body_height());
    glass_panel(ui.painter(), rect, radius::BAR, theme, true, true, 2);
    let header = Rect::from_min_size(rect.left_top(), Vec2::new(rect.width(), 40.0));
    ui.painter().text(
        header.left_center() + Vec2::new(16.0, 0.0),
        Align2::LEFT_CENTER,
        &app.terminal.shell_label,
        FontId::proportional(11.0),
        theme.n500(),
    );
    let close = Rect::from_center_size(
        egui::pos2(rect.right() - 24.0, rect.top() + 20.0),
        Vec2::splat(28.0),
    );
    if icon_button(ui, close, Icon::Close, false, true, theme).clicked() {
        actions.push(UiAction::ToggleMode);
    }
    let body = Rect::from_min_max(
        egui::pos2(rect.left() + 8.0, rect.top() + 40.0),
        egui::pos2(rect.right() - 8.0, rect.bottom() - 8.0),
    );
    ui.painter()
        .rect_filled(body, radius::corner(12.0), Color32::from_black_alpha(160));
    let font = FontId::new(13.0, egui::FontFamily::Monospace);
    let line_height = 15.6;
    let mut y = body.top() + 8.0;
    let lines = app.terminal.lines.len();
    let visible = ((body.height() - 16.0) / line_height) as usize;
    let start = lines.saturating_sub(visible);
    for line in app.terminal.lines.iter().skip(start) {
        let mut x = body.left() + 8.0;
        for cell in &line.cells {
            if cell.text.is_empty() {
                continue;
            }
            let color = Color32::from_rgb(cell.fg[0], cell.fg[1], cell.fg[2]);
            let galley = ui.painter().layout_no_wrap(cell.text.clone(), font.clone(), color);
            let width = galley.size().x;
            ui.painter().galley(egui::pos2(x, y), galley, color);
            x += width;
        }
        y += line_height;
    }
    if app.terminal.running {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
    }
}

fn draw_notes(ui: &mut Ui, app: &mut AppView, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let rect = panel_rect(ui.max_rect(), app, app.body_height());
    glass_panel(ui.painter(), rect, radius::BAR, theme, true, true, 2);
    let header = Rect::from_min_size(rect.left_top(), Vec2::new(rect.width(), 44.0));
    ui.painter().text(
        header.left_center() + Vec2::new(14.0, 0.0),
        Align2::LEFT_CENTER,
        format!("Notes · {}", app.notes.notes.len()),
        FontId::proportional(14.0),
        theme.n100(),
    );
    let mut x = rect.right() - 14.0;
    for (icon, action) in [
        (Icon::Close, UiAction::SelectSurface(None)),
        (Icon::Meeting, UiAction::StartMeeting),
        (Icon::Plus, UiAction::NewNote),
        (Icon::Check, UiAction::SaveNote),
    ] {
        x -= 32.0;
        let button = Rect::from_min_size(egui::pos2(x, header.top() + 6.0), Vec2::splat(32.0));
        if icon_button(ui, button, icon, false, true, theme).clicked() {
            actions.push(action);
        }
        x -= 4.0;
    }

    let body = Rect::from_min_max(
        egui::pos2(rect.left() + 8.0, rect.top() + 48.0),
        egui::pos2(rect.right() - 8.0, rect.bottom() - 8.0),
    );
    ui.painter()
        .rect_filled(body, radius::corner(12.0), Color32::from_black_alpha(90));
    let list_width = 290.0;
    let list_rect = Rect::from_min_size(body.left_top(), Vec2::new(list_width, body.height()));
    ui.painter().line_segment(
        [list_rect.right_top(), list_rect.right_bottom()],
        Stroke::new(1.0, Color32::from_white_alpha(12)),
    );
    let search = Rect::from_min_size(
        list_rect.left_top() + Vec2::new(10.0, 10.0),
        Vec2::new(list_width - 20.0, 30.0),
    );
    let mut query = app.notes.query.clone();
    let response = ui.put(
        search,
        egui::TextEdit::singleline(&mut query)
            .hint_text("Search notes…")
            .font(FontId::proportional(12.0))
            .text_color(theme.n200())
            .frame(egui::Frame::NONE),
    );
    if response.changed() {
        app.notes.query = query;
    }
    ui.painter()
        .rect_stroke(search, radius::corner(8.0), Stroke::new(1.0, theme.n800()), StrokeKind::Inside);

    let mut row = Rect::from_min_size(
        egui::pos2(list_rect.left() + 8.0, list_rect.top() + 50.0),
        Vec2::new(list_width - 16.0, 44.0),
    );
    let query = app.notes.query.to_lowercase();
    for note in app
        .notes
        .notes
        .iter()
        .filter(|note| query.is_empty() || note.title.to_lowercase().contains(&query))
    {
        if row.bottom() > list_rect.bottom() {
            break;
        }
        let selected = app.notes.selected.as_deref() == Some(note.id.as_str());
        let response = ui.allocate_rect(row, Sense::click());
        if response.clicked() {
            actions.push(UiAction::SelectNote(note.id.clone()));
        }
        if selected {
            ui.painter().rect_filled(
                row,
                radius::corner(8.0),
                Color32::from_rgba_unmultiplied(255, 255, 255, 16),
            );
        }
        let color = if selected { theme.n100() } else { theme.n300() };
        ui.painter().text(
            row.left_top() + Vec2::new(8.0, 7.0),
            Align2::LEFT_TOP,
            truncate(&note.title, 30),
            FontId::proportional(12.0),
            color,
        );
        ui.painter().text(
            row.left_bottom() + Vec2::new(8.0, -8.0),
            Align2::LEFT_BOTTOM,
            truncate(&note.preview, 34),
            FontId::proportional(10.0),
            theme.n500(),
        );
        row = row.translate(Vec2::new(0.0, 48.0));
    }

    let editor = Rect::from_min_max(
        egui::pos2(list_rect.right() + 16.0, body.top() + 12.0),
        egui::pos2(body.right() - 16.0, body.bottom() - 12.0),
    );
    ui.painter().text(
        editor.left_top(),
        Align2::LEFT_TOP,
        if app.notes.title.is_empty() {
            "Select or create a note"
        } else {
            &app.notes.title
        },
        FontId::new(20.0, egui::FontFamily::Proportional),
        theme.n100(),
    );
    let content = Rect::from_min_max(
        editor.left_top() + Vec2::new(0.0, 34.0),
        editor.right_bottom(),
    );
    let mut text = app.notes.content.clone();
    let response = ui.put(
        content,
        egui::TextEdit::multiline(&mut text)
            .font(FontId::new(13.0, egui::FontFamily::Proportional))
            .text_color(theme.n200())
            .frame(egui::Frame::NONE)
            .desired_width(content.width()),
    );
    if response.changed() {
        app.notes.content = text;
        app.notes.dirty = true;
    }
}

fn draw_paste(ui: &mut Ui, app: &mut AppView, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let rect = panel_rect(ui.max_rect(), app, app.body_height());
    glass_panel(ui.painter(), rect, radius::BAR, theme, true, true, 2);
    ui.painter().text(
        rect.left_top() + Vec2::new(14.0, 22.0),
        Align2::LEFT_CENTER,
        format!("Clipboard · {} items", app.paste.items.len()),
        FontId::proportional(14.0),
        theme.n100(),
    );
    let close = Rect::from_center_size(
        egui::pos2(rect.right() - 24.0, rect.top() + 20.0),
        Vec2::splat(32.0),
    );
    if icon_button(ui, close, Icon::Close, false, true, theme).clicked() {
        actions.push(UiAction::SelectSurface(None));
    }
    let body = Rect::from_min_max(
        egui::pos2(rect.left() + 8.0, rect.top() + 44.0),
        egui::pos2(rect.right() - 8.0, rect.bottom() - 8.0),
    );
    ui.painter()
        .rect_filled(body, radius::corner(12.0), Color32::from_black_alpha(90));
    let list_rect = Rect::from_min_size(body.left_top(), Vec2::new(320.0, body.height()));
    ui.painter().line_segment(
        [list_rect.right_top(), list_rect.right_bottom()],
        Stroke::new(1.0, Color32::from_white_alpha(12)),
    );
    if !app.paste.enabled {
        ui.painter().text(
            body.center(),
            Align2::CENTER_CENTER,
            "Clipboard history is disabled in Settings → Clipboard.",
            FontId::proportional(13.0),
            theme.n500(),
        );
        return;
    }
    let mut row = Rect::from_min_size(
        list_rect.left_top() + Vec2::new(8.0, 10.0),
        Vec2::new(320.0 - 16.0, 46.0),
    );
    for item in &app.paste.items {
        if row.bottom() > list_rect.bottom() {
            break;
        }
        let selected = app.paste.selected.as_deref() == Some(item.id.as_str());
        let response = ui.allocate_rect(row, Sense::click());
        if response.clicked() {
            actions.push(UiAction::SelectPaste(item.id.clone()));
        }
        if selected {
            ui.painter().rect_filled(
                row,
                radius::corner(8.0),
                Color32::from_rgba_unmultiplied(255, 255, 255, 16),
            );
        }
        let tile = Rect::from_min_size(row.left_top() + Vec2::new(6.0, 7.0), Vec2::splat(32.0));
        ui.painter().rect_filled(tile, radius::corner(6.0), theme.n800());
        covenant_ui::icons::paint_icon(ui.painter(), tile.shrink(9.0), Icon::Clipboard, theme.n300(), 1.8);
        ui.painter().text(
            row.left_top() + Vec2::new(46.0, 8.0),
            Align2::LEFT_TOP,
            truncate(&item.preview, 36),
            FontId::proportional(11.0),
            theme.n200(),
        );
        ui.painter().text(
            row.left_bottom() + Vec2::new(46.0, -8.0),
            Align2::LEFT_BOTTOM,
            format!("{:?}", item.kind).to_lowercase(),
            FontId::proportional(9.5),
            theme.n500(),
        );
        row = row.translate(Vec2::new(0.0, 50.0));
    }

    if let Some(selected) = &app.paste.selected {
        if let Some(item) = app.paste.items.iter().find(|item| &item.id == selected) {
            let detail = Rect::from_min_max(
                egui::pos2(list_rect.right() + 20.0, body.top() + 16.0),
                egui::pos2(body.right() - 20.0, body.bottom() - 16.0),
            );
            ui.painter().text(
                detail.left_top(),
                Align2::LEFT_TOP,
                truncate(&item.preview, 80),
                FontId::proportional(14.0),
                theme.n100(),
            );
            if let Some(text) = &app.paste.detail_text {
                ui.painter().text(
                    detail.left_top() + Vec2::new(0.0, 30.0),
                    Align2::LEFT_TOP,
                    truncate(text, 600),
                    FontId::new(13.0, egui::FontFamily::Monospace),
                    theme.n300(),
                );
            }
            let copy = Rect::from_min_size(
                detail.left_bottom() - Vec2::new(0.0, 32.0),
                Vec2::new(110.0, 32.0),
            );
            let response = ui.allocate_rect(copy, Sense::click());
            ui.painter()
                .rect_filled(copy, radius::corner(8.0), theme.accent);
            ui.painter().text(
                copy.center(),
                Align2::CENTER_CENTER,
                "Copy",
                FontId::proportional(12.0),
                theme.on_accent,
            );
            if response.clicked() {
                actions.push(UiAction::CopyPaste(item.id.clone()));
            }
        }
    }
}

fn draw_tasks_popup(ui: &mut Ui, app: &mut AppView, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let screen = ui.max_rect();
    let bar = command_bar::bar_rect(screen, command_bar::bar_height(&app.query));
    let width = 360.0;
    let height = 330.0;
    let rect = Rect::from_min_size(
        egui::pos2(bar.left().max(12.0), bar.top() - 12.0 - height),
        Vec2::new(width, height),
    );
    glass_panel(ui.painter(), rect, radius::BAR, theme, true, true, 2);
    draw_tasks_content(ui, rect.shrink(12.0), &mut app.tasks, theme, actions);
}

fn draw_tasks_content(
    ui: &mut Ui,
    rect: Rect,
    tasks: &mut TaskView,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
) {
    ui.painter().text(
        rect.left_top(),
        Align2::LEFT_TOP,
        "TASKS",
        FontId::proportional(10.0),
        theme.n500(),
    );
    ui.painter().text(
        rect.right_top(),
        Align2::RIGHT_TOP,
        format!(
            "Lv {} · {} XP · {} day streak",
            tasks.gamification.current_level,
            tasks.gamification.current_xp,
            tasks.gamification.streak_days
        ),
        FontId::proportional(10.0),
        theme.n500(),
    );
    let current = tasks.gamification.current_xp as f32;
    let progress = (current / (current + 100.0).max(1.0)).clamp(0.0, 1.0);
    let track = Rect::from_min_size(
        rect.left_top() + Vec2::new(0.0, 18.0),
        Vec2::new(rect.width(), 3.0),
    );
    ui.painter().rect_filled(track, radius::corner(2.0), theme.n800());
    ui.painter().rect_filled(
        Rect::from_min_size(track.left_top(), Vec2::new(track.width() * progress, 3.0)),
        radius::corner(2.0),
        theme.accent,
    );

    let input = Rect::from_min_size(
        rect.left_top() + Vec2::new(0.0, 30.0),
        Vec2::new(rect.width(), 34.0),
    );
    let mut text = tasks.input.clone();
    let response = ui.put(
        input,
        egui::TextEdit::singleline(&mut text)
            .hint_text("Add a task…")
            .font(FontId::proportional(12.0))
            .text_color(theme.n100())
            .frame(egui::Frame::NONE),
    );
    if response.changed() {
        tasks.input = text;
    }
    ui.painter().rect_stroke(
        input,
        radius::corner(8.0),
        Stroke::new(1.0, theme.n700()),
        StrokeKind::Inside,
    );
    if response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
        let value = tasks.input.trim().to_string();
        if !value.is_empty() {
            actions.push(UiAction::AddTask(value));
            tasks.input.clear();
        }
    }

    let mut row = Rect::from_min_size(
        rect.left_top() + Vec2::new(0.0, 72.0),
        Vec2::new(rect.width(), 40.0),
    );
    for task in &tasks.tasks {
        if row.bottom() > rect.bottom() - 12.0 {
            break;
        }
        let response = ui.allocate_rect(row, Sense::click());
        if response.clicked() {
            actions.push(UiAction::ToggleTask(task.id.clone()));
        }
        let check = Rect::from_center_size(
            egui::pos2(row.left() + 12.0, row.center().y),
            Vec2::splat(20.0),
        );
        ui.painter().rect_stroke(
            check,
            radius::corner(6.0),
            Stroke::new(1.0, if task.done { theme.accent } else { theme.n600() }),
            StrokeKind::Inside,
        );
        if task.done {
            ui.painter().rect_filled(check.shrink(2.0), radius::corner(5.0), theme.accent);
            covenant_ui::icons::paint_icon(ui.painter(), check.shrink(5.0), Icon::Check, theme.on_accent, 2.4);
        }
        let color = if task.done { theme.n600() } else { theme.n100() };
        ui.painter().text(
            egui::pos2(row.left() + 30.0, row.center().y - 6.0),
            Align2::LEFT_CENTER,
            truncate(&task.title, 38),
            FontId::proportional(12.0),
            color,
        );
        let meta = match (task.tier, task.xp_reward) {
            (Some(tier), Some(xp)) => format!("{} · {} XP", crate::state::tier_label(tier), xp),
            (Some(tier), None) => crate::state::tier_label(tier).to_string(),
            _ => "evaluating…".into(),
        };
        ui.painter().text(
            egui::pos2(row.left() + 30.0, row.center().y + 9.0),
            Align2::LEFT_CENTER,
            meta,
            FontId::proportional(9.5),
            theme.n500(),
        );
        row = row.translate(Vec2::new(0.0, 44.0));
    }
    if tasks.tasks.is_empty() {
        ui.painter().text(
            egui::pos2(rect.center().x, rect.top() + 110.0),
            Align2::CENTER_CENTER,
            "No tasks yet. Add one above.",
            FontId::proportional(12.0),
            theme.n500(),
        );
    }
}

fn draw_workflow_popup(ui: &mut Ui, app: &mut AppView, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let screen = ui.max_rect();
    let bar = command_bar::bar_rect(screen, command_bar::bar_height(&app.query));
    let width = 460.0;
    let height = 260.0;
    let rect = Rect::from_min_size(
        egui::pos2(bar.left().max(12.0), bar.top() - 12.0 - height),
        Vec2::new(width, height),
    );
    glass_panel(ui.painter(), rect, radius::BAR, theme, true, true, 2);
    ui.painter().text(
        rect.left_top() + Vec2::new(12.0, 12.0),
        Align2::LEFT_TOP,
        "WORKFLOWS",
        FontId::proportional(10.0),
        theme.n500(),
    );
    ui.painter().text(
        rect.left_top() + Vec2::new(12.0, 44.0),
        Align2::LEFT_TOP,
        "Workflow execution is not wired in this build.",
        FontId::proportional(12.0),
        theme.n400(),
    );
    let close = Rect::from_center_size(
        egui::pos2(rect.right() - 20.0, rect.top() + 20.0),
        Vec2::splat(24.0),
    );
    if icon_button(ui, close, Icon::Close, false, true, theme).clicked() {
        actions.push(UiAction::OpenPopup(None));
    }
}

fn draw_settings_popup(ui: &mut Ui, app: &mut AppView, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let screen = ui.max_rect();
    let bar = command_bar::bar_rect(screen, command_bar::bar_height(&app.query));
    let width = 320.0;
    let height = 220.0;
    let rect = Rect::from_min_size(
        egui::pos2((bar.left() - width - 12.0).max(12.0), bar.bottom() - height),
        Vec2::new(width, height),
    );
    glass_panel(ui.painter(), rect, radius::BAR, theme, true, true, 2);
    let mut y = rect.top() + 12.0;
    for (label, icon, action) in [
        ("Open Settings", Icon::Settings, UiAction::OpenSettings(None)),
        ("Appearance", Icon::Palette, UiAction::OpenSettings(Some(crate::state::SettingsTab::Appearance))),
        ("Shortcuts", Icon::Keyboard, UiAction::OpenSettings(Some(crate::state::SettingsTab::Shortcuts))),
        ("Providers & Keys", Icon::Key, UiAction::OpenSettings(Some(crate::state::SettingsTab::Providers))),
    ] {
        let row = Rect::from_min_size(
            egui::pos2(rect.left() + 8.0, y),
            Vec2::new(rect.width() - 16.0, 40.0),
        );
        let response = ui.allocate_rect(row, Sense::click());
        if response.hovered() {
            ui.painter().rect_filled(row, radius::corner(8.0), theme.n800());
        }
        covenant_ui::icons::paint_icon(
            ui.painter(),
            Rect::from_center_size(egui::pos2(row.left() + 20.0, row.center().y), Vec2::splat(16.0)),
            icon,
            theme.n300(),
            1.7,
        );
        ui.painter().text(
            egui::pos2(row.left() + 38.0, row.center().y),
            Align2::LEFT_CENTER,
            label,
            FontId::proportional(12.0),
            theme.n200(),
        );
        if response.clicked() {
            actions.push(action);
        }
        y += 44.0;
    }
}

fn draw_onboarding(app: &mut AppView, ctx: &egui::Context, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let screen = ctx.content_rect();
    let rect = Rect::from_center_size(screen.center(), Vec2::new(420.0, 320.0));
    egui::Area::new(Id::new("onboarding"))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.min)
        .show(ctx, |ui| {
            glass_panel(ui.painter(), rect, radius::CARD, theme, false, true, 2);
            ui.painter().text(
                egui::pos2(rect.center().x, rect.top() + 28.0),
                Align2::CENTER_CENTER,
                "Welcome to Covenant",
                FontId::new(18.0, egui::FontFamily::Proportional),
                theme.n100(),
            );
            ui.painter().text(
                egui::pos2(rect.center().x, rect.top() + 58.0),
                Align2::CENTER_CENTER,
                "Paste an OpenAI or OpenCode API key to start.",
                FontId::proportional(12.0),
                theme.n400(),
            );
            let mut key = String::new();
            let field = Rect::from_min_size(
                egui::pos2(rect.left() + 24.0, rect.top() + 90.0),
                Vec2::new(rect.width() - 48.0, 38.0),
            );
            let response = ui.put(
                field,
                egui::TextEdit::singleline(&mut key)
                    .password(true)
                    .hint_text("sk-…")
                    .font(FontId::proportional(14.0))
                    .text_color(theme.n100())
                    .frame(egui::Frame::NONE),
            );
            ui.painter().rect_stroke(
                field,
                radius::corner(12.0),
                Stroke::new(1.0, theme.n700()),
                StrokeKind::Inside,
            );
            let button = Rect::from_min_size(
                egui::pos2(rect.left() + 24.0, rect.top() + 146.0),
                Vec2::new(rect.width() - 48.0, 38.0),
            );
            let clicked = ui.allocate_rect(button, Sense::click()).clicked();
            ui.painter().rect_filled(button, radius::corner(12.0), theme.accent);
            ui.painter().text(
                button.center(),
                Align2::CENTER_CENTER,
                "Save key",
                FontId::proportional(14.0),
                theme.on_accent,
            );
            if clicked || response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if !key.trim().is_empty() {
                    actions.push(UiAction::OnboardingDone(key.trim().to_string()));
                }
            }
            ui.painter().text(
                egui::pos2(rect.center().x, rect.bottom() - 26.0),
                Align2::CENTER_CENTER,
                "Alt+Space toggles the bar · Alt+V clipboard · Alt+N notes",
                FontId::proportional(10.0),
                theme.n500(),
            );
        });
}

fn draw_toast(app: &mut AppView, ctx: &egui::Context, theme: &UiTheme, actions: &mut Vec<UiAction>) {
    let Some(toast) = app.toast.clone() else {
        return;
    };
    let screen = ctx.content_rect();
    let anchor = egui::pos2(screen.center().x, screen.bottom() - BOTTOM_MARGIN - 4.0);
    let width = (toast.text.chars().count() as f32 * 6.4 + 28.0).clamp(120.0, 520.0);
    let rect = Rect::from_min_size(
        egui::pos2(anchor.x - width / 2.0, anchor.y - 26.0),
        Vec2::new(width, 24.0),
    );
    egui::Area::new(Id::new("toast"))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.min)
        .show(ctx, |ui| {
            ui.painter()
                .rect_filled(rect, radius::corner(12.0), theme.n950());
            ui.painter().rect_stroke(
                rect,
                radius::corner(12.0),
                Stroke::new(1.0, if toast.error { theme.danger[5] } else { theme.accent_strong }),
                StrokeKind::Inside,
            );
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                &toast.text,
                FontId::proportional(11.0),
                if toast.error { theme.danger[3] } else { theme.n100() },
            );
        });
    if crate::state::now_ms() - toast.shown_at > 2800 {
        actions.push(UiAction::DismissToast);
    } else {
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
    }
}

fn draw_error_banner(
    app: &mut AppView,
    ctx: &egui::Context,
    theme: &UiTheme,
    actions: &mut Vec<UiAction>,
    error: &str,
) {
    let screen = ctx.content_rect();
    let rect = Rect::from_min_size(
        egui::pos2(screen.center().x - 375.0, screen.bottom() - BOTTOM_MARGIN - COMMAND_BAR_RESERVED - 44.0),
        Vec2::new(750.0, 36.0),
    );
    egui::Area::new(Id::new("error-banner"))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.min)
        .show(ctx, |ui| {
            ui.painter().rect_filled(rect, radius::corner(12.0), theme.n950());
            ui.painter().rect_stroke(
                rect,
                radius::corner(12.0),
                Stroke::new(1.0, theme.danger[6]),
                StrokeKind::Inside,
            );
            ui.painter().text(
                rect.left_center() + Vec2::new(12.0, 0.0),
                Align2::LEFT_CENTER,
                truncate(error, 96),
                FontId::proportional(11.0),
                theme.danger[3],
            );
            let close = Rect::from_center_size(rect.right_center() - Vec2::new(16.0, 0.0), Vec2::splat(24.0));
            if icon_button(ui, close, Icon::Close, false, true, theme).clicked() {
                actions.push(UiAction::DismissError);
            }
        });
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
