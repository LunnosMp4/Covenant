//! Shared widget recipes from the Electron design system.
//!
//! Everything here is stateless: callers pass the [`UiTheme`] and egui owns the
//! per-widget animation state (keyed off `Response::id`). The numbers are the
//! audit's: 32×32 toolbar buttons, 36-high primary buttons, 48×28 toggles,
//! 20-high keycaps, radius 16 cards, 135° panel gradients, two-layer shadows.
//!
//! Interaction fidelity:
//! * toolbar buttons: hover `white/10` + `white/20` border, active accent
//!   soft/strong, press scale `.96` over 140 ms;
//! * primary: accent/on-accent, hover brightness 1.06, disabled opacity .5;
//! * everything focusable gets the shared 2 px `ui-fg/0.7` ring at offset 2.

use egui::{
    Color32, FontFamily, FontId, Margin, Mesh, Painter, Pos2, Rect, Response, RichText,
    Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
};
use std::hash::Hash;

use crate::icons::{paint_icon, Icon};
use crate::motion::{self, tokens};
use crate::theme::{self as tokens_theme, radius, spacing, type_scale, with_alpha, UiTheme};

// ---------------------------------------------------------------------------
// Panels
// ---------------------------------------------------------------------------

/// Paints a panel surface: optional shadow, 135° theme gradient, 1 px border.
///
/// `shadow_layers` is 0, 1 or 2 — the CSS tokens have two stacked layers
/// (`--surface-shadow` / `--modal-shadow`), approximated with expanding
/// rounded rectangles because egui has no blur pass.
pub fn glass_panel(
    painter: &Painter,
    rect: Rect,
    corner_radius: f32,
    theme: &UiTheme,
    gradient: bool,
    border: bool,
    shadow_layers: usize,
) {
    // Shadow first; the panel fill covers the inner half of the fake blur.
    for layer in theme.surface_shadow.layers.iter().take(shadow_layers.min(2)) {
        paint_shadow(painter, rect, corner_radius, *layer);
    }

    if gradient {
        paint_gradient_rect(
            painter,
            rect,
            corner_radius,
            theme.gradient_from,
            theme.gradient_to,
        );
    } else {
        painter.rect_filled(rect, radius::corner(corner_radius), theme.surface);
    }

    if border {
        painter.rect_stroke(
            rect,
            radius::corner(corner_radius),
            Stroke::new(1.0, theme.glass_border()),
            StrokeKind::Inside,
        );
    }
}

/// One CSS shadow layer rendered as a stack of expanding rounded rects.
fn paint_shadow(painter: &Painter, rect: Rect, corner_radius: f32, layer: tokens_theme::ShadowLayer) {
    const STEPS: usize = 14;
    let base_alpha = layer.color.a() as f32 / 255.0;
    if base_alpha <= 0.0 {
        return;
    }
    let offset = Vec2::new(0.0, layer.offset_y);
    let center = rect.translate(offset);
    for index in (0..STEPS).rev() {
        let t = index as f32 / (STEPS - 1) as f32; // 0 = core, 1 = outer edge
        let grow = layer.spread + layer.blur * 0.5 * t;
        // Quadratic falloff approximates a Gaussian; the accumulation of the
        // 14 steps lands near the CSS alpha at the panel edge.
        let alpha = base_alpha * (1.0 - t).powi(2) * 0.85;
        let color = with_alpha(layer.color, alpha);
        let expanded = center.expand(grow);
        painter.rect_filled(
            expanded,
            radius::corner((corner_radius + grow * 0.5).max(0.0)),
            color,
        );
    }
}

/// Fills `rect` with a 135° (`to bottom-right`) two-stop gradient.
///
/// A plain triangle mesh would square off the corners, so the mesh is a fan
/// over a tessellated rounded-rect outline; vertex colours follow the CSS
/// gradient axis, which keeps 8-bit banding away on long panels.
pub fn paint_gradient_rect(
    painter: &Painter,
    rect: Rect,
    corner_radius: f32,
    from: Color32,
    to: Color32,
) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let points = rounded_rect_points(rect, corner_radius);
    if points.len() < 3 {
        return;
    }
    let color_at = |pos: Pos2| {
        let tx = (pos.x - rect.left()) / rect.width();
        let ty = (pos.y - rect.top()) / rect.height();
        tokens_theme::lerp_color(from, to, (tx + ty) * 0.5)
    };

    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.center(), color_at(rect.center()));
    for point in &points {
        mesh.colored_vertex(*point, color_at(*point));
    }
    let count = points.len() as u32;
    for index in 0..count {
        mesh.add_triangle(0, 1 + index, 1 + (index + 1) % count);
    }
    painter.add(Shape::mesh(mesh));
}

fn rounded_rect_points(rect: Rect, corner_radius: f32) -> Vec<Pos2> {
    const PER_CORNER: usize = 6;
    let r = corner_radius
        .max(0.0)
        .min(rect.width() * 0.5)
        .min(rect.height() * 0.5);
    if r < 0.5 {
        return vec![
            rect.left_top(),
            rect.right_top(),
            rect.right_bottom(),
            rect.left_bottom(),
        ];
    }
    let corners = [
        (rect.left() + r, rect.top() + r, 180.0_f32, 270.0_f32),
        (rect.right() - r, rect.top() + r, 270.0, 360.0),
        (rect.right() - r, rect.bottom() - r, 0.0, 90.0),
        (rect.left() + r, rect.bottom() - r, 90.0, 180.0),
    ];
    let mut points = Vec::with_capacity(4 * (PER_CORNER + 1));
    for (cx, cy, start, end) in corners {
        for step in 0..=PER_CORNER {
            let angle = (start + (end - start) * step as f32 / PER_CORNER as f32).to_radians();
            points.push(Pos2::new(cx + r * angle.cos(), cy + r * angle.sin()));
        }
    }
    points
}

// ---------------------------------------------------------------------------
// Buttons
// ---------------------------------------------------------------------------

/// 32×32 toolbar button (audit §3.2 / checklist 6–8).
pub fn icon_button(
    ui: &mut Ui,
    rect: Rect,
    icon: Icon,
    active: bool,
    enabled: bool,
    theme: &UiTheme,
) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let response = ui.allocate_rect(rect, sense);

    let hover_t = ui.ctx().animate_bool_with_time(
        response.id.with("cv-hover"),
        enabled && response.hovered(),
        tokens::PRESS,
    );
    let press_t = ui.ctx().animate_bool_with_time(
        response.id.with("cv-press"),
        enabled && response.is_pointer_button_down_on(),
        tokens::PRESS,
    );
    // 0.96 active scale, per `.pressable:active`.
    let scale = 1.0 - 0.04 * press_t;
    let painted = Rect::from_center_size(rect.center(), rect.size() * scale);

    let mut fill = if active {
        theme.accent_soft
    } else if hover_t > 0.0 {
        theme.hover_fill().gamma_multiply(hover_t)
    } else {
        Color32::TRANSPARENT
    };
    if active && hover_t > 0.0 {
        fill = tokens_theme::over(fill, with_alpha(theme.accent, 0.06 * hover_t));
    }
    if fill.a() > 0 {
        ui.painter()
            .rect_filled(painted, radius::corner(radius::BUTTON), fill);
    }

    let border = if active {
        Some(theme.accent_strong)
    } else if hover_t > 0.0 {
        Some(theme.hover_border().gamma_multiply(hover_t))
    } else {
        None
    };
    if let Some(color) = border {
        ui.painter().rect_stroke(
            painted,
            radius::corner(radius::BUTTON),
            Stroke::new(1.0, color),
            StrokeKind::Inside,
        );
    }

    let icon_color = if !enabled {
        theme.text_disabled()
    } else if active {
        theme.accent
    } else if hover_t > 0.5 {
        theme.n200()
    } else {
        theme.text_muted()
    };
    let side = icon.size().min(22.0).min(painted.width());
    let icon_rect = Rect::from_center_size(painted.center(), Vec2::splat(side));
    paint_icon(
        ui.painter(),
        icon_rect,
        icon,
        icon_color,
        icon.stroke(),
    );

    if response.has_focus() {
        focus_ring(ui.painter(), painted, theme);
    }
    response
}

/// 36-high primary action (`btn-primary`): accent fill, on-accent text,
/// brightness 1.06 on hover, opacity .5 when disabled.
pub fn primary_button(ui: &mut Ui, theme: &UiTheme, text: &str, enabled: bool) -> Response {
    let font = FontId::new(type_scale::BODY, FontFamily::Proportional);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), theme.on_accent);
    let size = Vec2::new(galley.size().x + spacing::LG * 2.0, 36.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);

    let hover_t = ui.ctx().animate_bool_with_time(
        response.id.with("cv-hover"),
        enabled && response.hovered(),
        tokens::PRESS,
    );
    let press_t = ui.ctx().animate_bool_with_time(
        response.id.with("cv-press"),
        enabled && response.is_pointer_button_down_on(),
        tokens::PRESS,
    );
    let scale = 1.0 - 0.04 * press_t;
    let painted = Rect::from_center_size(rect.center(), rect.size() * scale);

    let base = tokens_theme::brightness(theme.accent, 1.0 + 0.06 * hover_t);
    let fill = if enabled {
        base
    } else {
        with_alpha(base, 0.5)
    };
    ui.painter()
        .rect_filled(painted, radius::corner(radius::INPUT), fill);
    ui.painter().rect_stroke(
        painted,
        radius::corner(radius::INPUT),
        Stroke::new(
            1.0,
            if enabled {
                theme.accent_strong
            } else {
                theme.accent_strong.gamma_multiply(0.5)
            },
        ),
        StrokeKind::Inside,
    );

    let text_color = if enabled {
        theme.on_accent
    } else {
        with_alpha(theme.on_accent, 0.5)
    };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, text_color);
    let pos = painted.center() - galley.size() * 0.5;
    ui.painter().galley(pos, galley, text_color);

    if response.has_focus() {
        focus_ring(ui.painter(), painted, theme);
    }
    response
}

// ---------------------------------------------------------------------------
// Controls
// ---------------------------------------------------------------------------

/// Settings switch: 48×28 track, 24 knob, 2 → 22 px travel, 200 ms.
///
/// `theme` is explicit (unlike the CSS component) because the checked state
/// uses the active accent; the unchecked state is `neutral-700/800/400`.
pub fn toggle(ui: &mut Ui, theme: &UiTheme, checked: &mut bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(48.0, 28.0), Sense::click());
    if response.clicked() {
        *checked = !*checked;
    }
    let enabled = ui.is_enabled();
    let t = ui.ctx().animate_bool_with_time(
        response.id.with("cv-toggle"),
        *checked,
        tokens::TOGGLE,
    );

    let (track_fill, track_border) = if *checked {
        (theme.accent_soft, theme.accent_strong)
    } else {
        (theme.n800(), theme.n700())
    };
    let track_fill = track_fill.gamma_multiply(if enabled { 1.0 } else { 0.4 });
    let track_border = track_border.gamma_multiply(if enabled { 1.0 } else { 0.4 });

    ui.painter().rect_filled(
        rect,
        tokens_theme::pill_radius(rect.height()),
        track_fill,
    );
    ui.painter().rect_stroke(
        rect,
        tokens_theme::pill_radius(rect.height()),
        Stroke::new(1.0, track_border),
        StrokeKind::Inside,
    );

    let knob_x = rect.left() + 2.0 + 20.0 * t + 12.0;
    let center = Pos2::new(knob_x, rect.center().y);
    // Tailwind `shadow-sm`: a soft drop under the knob.
    ui.painter().circle_filled(
        center + Vec2::new(0.0, 1.0),
        12.0,
        Color32::from_rgba_unmultiplied(0, 0, 0, 32),
    );
    let knob = if *checked {
        theme.accent
    } else {
        theme.n400()
    };
    ui.painter().circle_filled(
        center,
        12.0,
        knob.gamma_multiply(if enabled { 1.0 } else { 0.4 }),
    );

    if response.has_focus() {
        focus_ring(ui.painter(), rect, theme);
    }
    response
}

/// Keycap: 20 px min height, radius 5, `white/6` fill, `white/15` border,
/// 10 px medium text, inset bottom highlight (`Kbd.tsx`).
pub fn kbd(ui: &mut Ui, text: &str) -> Response {
    let font = FontId::new(type_scale::KBD, FontFamily::Proportional);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), Color32::PLACEHOLDER);
    let size = Vec2::new((galley.size().x + 12.0).max(20.0), 20.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());

    ui.painter().rect_filled(
        rect,
        radius::corner(radius::KBD),
        Color32::from_rgba_unmultiplied(255, 255, 255, 15),
    );
    ui.painter().rect_stroke(
        rect,
        radius::corner(radius::KBD),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 38)),
        StrokeKind::Inside,
    );
    // `inset 0 -1px 0 rgba(255,255,255,.06)`.
    ui.painter().line_segment(
        [
            Pos2::new(rect.left() + 4.0, rect.bottom() - 1.5),
            Pos2::new(rect.right() - 4.0, rect.bottom() - 1.5),
        ],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 15)),
    );

    // Kbd.tsx hard-codes `text-neutral-300` in both modes.
    let color = Color32::from_rgb(212, 212, 212);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let pos = rect.center() - galley.size() * 0.5;
    ui.painter().galley(pos, galley, color);
    response
}

/// 2 px `ui-fg/0.7` ring, offset 2 px, on the shared 8 px corner radius.
pub fn focus_ring(painter: &Painter, rect: Rect, theme: &UiTheme) {
    focus_ring_with_radius(painter, rect, radius::BUTTON, theme);
}

/// Focus ring for controls with a non-default radius (cards, inputs).
pub fn focus_ring_with_radius(
    painter: &Painter,
    rect: Rect,
    corner_radius: f32,
    theme: &UiTheme,
) {
    painter.rect_stroke(
        rect.expand(2.0),
        radius::corner(corner_radius + 2.0),
        Stroke::new(2.0, theme.focus_color()),
        StrokeKind::Outside,
    );
}

/// Press/hover scale helper for custom-drawn controls.
///
/// Returns the animated scale to apply around the control centre; the caller
/// keeps control of layout. 140 ms `EASE_OUT` feel via `animate_bool_with_time`.
pub fn pressable(
    ui: &Ui,
    _rect: Rect,
    response: &Response,
    scale_target: f32,
) -> f32 {
    let pressed = ui.is_enabled() && response.is_pointer_button_down_on();
    let t = ui
        .ctx()
        .animate_bool_with_time(response.id.with("cv-pressable"), pressed, tokens::PRESS);
    let eased = motion::ease_out(t);
    1.0 + (scale_target - 1.0) * eased
}

// ---------------------------------------------------------------------------
// Settings card & input
// ---------------------------------------------------------------------------

/// Settings section card: radius 16, `neutral-800` border, `neutral-900/70`
/// fill, 20 px padding, 16/600 title, 14 description, 16 px content gap.
pub fn section_card<R>(
    ui: &mut Ui,
    theme: &UiTheme,
    title: &str,
    description: &str,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> R {
    let frame = egui::Frame::new()
        .fill(with_alpha(theme.n900(), 0.70))
        .stroke(Stroke::new(1.0, theme.n800()))
        .corner_radius(radius::corner(radius::CARD))
        .inner_margin(Margin::same(20));

    frame
        .show(ui, |ui| {
            ui.label(
                RichText::new(title)
                    .font(FontId::new(type_scale::TITLE, FontFamily::Proportional))
                    .color(theme.n100())
                    .strong(),
            );
            ui.add_space(spacing::XS);
            ui.label(
                RichText::new(description)
                    .font(FontId::new(type_scale::BODY, FontFamily::Proportional))
                    .color(theme.n400()),
            );
            ui.add_space(spacing::LG);
            add_contents(ui)
        })
        .inner
}

/// Themed single-line input: radius 12, `neutral-700` border, `neutral-950`
/// fill, 12×10 padding, 14 px text, focus ring. `TextEdit` stays native so
/// IME, selection and clipboard keep working.
pub fn text_input(
    ui: &mut Ui,
    theme: &UiTheme,
    id_salt: impl Hash + std::fmt::Debug,
    text: &mut String,
    hint: &str,
) -> Response {
    let id = ui.make_persistent_id(id_salt);
    let focused = ui.memory(|memory| memory.has_focus(id));
    let border = if focused { theme.n600() } else { theme.n700() };
    let width = (ui.available_width() - 24.0).max(80.0);
    let font = FontId::new(type_scale::BODY, FontFamily::Proportional);

    let frame = egui::Frame::new()
        .fill(theme.n950())
        .stroke(Stroke::new(1.0, border))
        .corner_radius(radius::corner(radius::INPUT))
        .inner_margin(Margin::symmetric(12, 10));

    let inner = frame.show(ui, |ui| {
        ui.add(
            egui::TextEdit::singleline(text)
                .id(id)
                .font(font)
                .text_color(theme.n100())
                // Plain `&str` keeps the hint on egui's native `WidgetText`
                // path (RichText atoms are only accepted by newer builders).
                .hint_text(hint.to_owned())
                .frame(egui::Frame::NONE)
                .desired_width(width),
        )
    });
    let response = inner.inner;

    if focused {
        // Ring is drawn after the frame so it is never covered; it sits
        // outside the 1 px border, matching `outline-offset: 2px`.
        focus_ring_with_radius(ui.painter(), inner.response.rect, radius::INPUT, theme);
    }
    response
}

// ---------------------------------------------------------------------------
// Scrollbars
// ---------------------------------------------------------------------------

/// Scrollbar geometry from the audit: 8 px, radius 4, 150 ms fade, thumb
/// `--chat-scroll-thumb` (white/16 dark, black/16 light).
///
/// egui 0.37 derives the handle colour from the active `Visuals`; call
/// [`apply_scrollbar_colors`] with the same theme to install the exact tokens.
pub fn scrollbar_style() -> egui::style::ScrollStyle {
    let mut style = egui::style::ScrollStyle::solid();
    style.bar_width = 8.0;
    style.handle_min_length = 24.0;
    style.bar_inner_margin = 2.0;
    style.bar_outer_margin = 0.0;
    style.content_margin = Margin::ZERO;
    style
}

/// Writes the theme's scrollbar thumb colours into `style.visuals`.
pub fn apply_scrollbar_colors(style: &mut egui::Style, theme: &UiTheme) {
    style.visuals.widgets.inactive.bg_fill = theme.scrollbar_thumb;
    style.visuals.widgets.hovered.bg_fill = theme.scrollbar_thumb_hover;
    style.visuals.widgets.active.bg_fill = theme.scrollbar_thumb_hover;
    style.visuals.widgets.inactive.weak_bg_fill = theme.scrollbar_thumb;
    style.visuals.widgets.hovered.weak_bg_fill = theme.scrollbar_thumb_hover;
    style.visuals.widgets.active.weak_bg_fill = theme.scrollbar_thumb_hover;
}

/// Applies the full focus language to egui's default visuals (callers can
/// still override individual widgets afterwards).
pub fn apply_focus_color(style: &mut egui::Style, theme: &UiTheme) {
    style.visuals.selection.bg_fill = theme.accent_soft;
    style.visuals.selection.stroke = Stroke::new(1.0, theme.accent);
    style.visuals.widgets.hovered.fg_stroke.color = theme.n200();
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, RawInput};

    #[test]
    fn gallery_paints_without_panicking() {
        let theme = UiTheme::default();
        let ctx = Context::default();
        let mut flag = false;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                Vec2::new(900.0, 700.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    let rect = Rect::from_min_size(Pos2::new(16.0, 16.0), Vec2::new(400.0, 96.0));
                    glass_panel(ui.painter(), rect, radius::BAR, &theme, true, true, 2);
                    let _ = icon_button(
                        ui,
                        Rect::from_min_size(Pos2::new(16.0, 130.0), Vec2::splat(32.0)),
                        Icon::Send,
                        false,
                        true,
                        &theme,
                    );
                    let _ = primary_button(ui, &theme, "Send", true);
                    let _ = toggle(ui, &theme, &mut flag);
                    let _ = kbd(ui, "⌘K");
                    let _ = section_card(ui, &theme, "Appearance", "Theme and language", |ui| {
                        let mut text = String::from("hello");
                        let _ = text_input(ui, &theme, "demo", &mut text, "Type…");
                    });
                    focus_ring(ui.painter(), rect, &theme);
                    let _ = scrollbar_style();
                });
        });
        output.textures_delta.clear();
        assert!(!output.shapes.is_empty());
        assert!(!flag);
    }
}
