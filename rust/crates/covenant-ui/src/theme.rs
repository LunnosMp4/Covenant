//! Theme application: copies the palette produced by `covenant_core::theme`
//! into the `Theme` Slint global.
//!
//! The core is the single source of truth — the same arithmetic that drives
//! the Electron CSS variables drives these properties, so both apps render the
//! same colour for a given `themeGradient`.

use std::rc::Rc;

use covenant_core::theme::{
    build_series_palette, build_neutral_scale, get_theme_mode, get_theme_palette,
    GamificationColors, Rgb, Rgba,
};
use slint::{Color, ModelRc, VecModel};

use crate::{MainWindow, Theme};

/// Converts a core `Rgb` into a Slint colour.
pub fn rgb(value: Rgb) -> Color {
    Color::from_rgb_u8(value.r, value.g, value.b)
}

/// Converts a core `Rgba` (alpha in `0..=255`) into a Slint colour.
pub fn rgba(value: Rgba) -> Color {
    Color::from_argb_u8(value.a, value.rgb.r, value.rgb.g, value.rgb.b)
}

fn colors(values: impl IntoIterator<Item = Color>) -> ModelRc<Color> {
    let model: VecModel<Color> = VecModel::from(values.into_iter().collect::<Vec<_>>());
    ModelRc::from(Rc::new(model))
}

/// The semantic ramps are static in the CSS (`--success-*`, `--warning-*`,
/// `--danger-*`); light mode is the exact reversal of the dark array.
fn semantic_ramp(dark: [u32; 11], is_dark: bool) -> Vec<Color> {
    let mut out: Vec<Color> = dark
        .iter()
        .map(|packed| {
            Color::from_rgb_u8(
                ((packed >> 16) & 0xff) as u8,
                ((packed >> 8) & 0xff) as u8,
                (packed & 0xff) as u8,
            )
        })
        .collect();
    if !is_dark {
        out.reverse();
    }
    out
}

const DARK_SUCCESS: [u32; 11] = [
    0xecfdf5, 0xd1fae5, 0xa7f3d0, 0x6ee7b7, 0x34d399, 0x10b981, 0x059669, 0x047857, 0x065f46,
    0x064e3b, 0x022c22,
];
const DARK_WARNING: [u32; 11] = [
    0xfffbeb, 0xfef3c7, 0xfde68a, 0xfcd34d, 0xfbbf24, 0xf59e0b, 0xd97706, 0xb45309, 0x92400e,
    0x78350f, 0x451a03,
];
const DARK_DANGER: [u32; 11] = [
    0xfef2f2, 0xfee2e2, 0xfecaca, 0xfca5a5, 0xf87171, 0xef4444, 0xdc2626, 0xb91c1c, 0x991b1b,
    0x7f1d1d, 0x450a0a,
];

fn tier_colors(value: GamificationColors) -> Vec<Color> {
    vec![
        rgb(value.tier_trivial),
        rgb(value.tier_easy),
        rgb(value.tier_medium),
        rgb(value.tier_hard),
        rgb(value.tier_epic),
    ]
}

/// Applies the palette derived from `theme_gradient` to the running window.
///
/// `texture_intensity` is the persisted 0..100 slider value; it maps to the
/// overlay opacity `intensity / 100 * 0.22` like `applyThemeToDocument`.
pub fn apply_theme(ui: &MainWindow, theme_gradient: Option<&str>, texture_intensity: f64) {
    let theme = ui.global::<Theme>();
    let palette = get_theme_palette(theme_gradient);
    let mode = get_theme_mode(theme_gradient);
    let is_dark = mode.is_dark();

    theme.set_dark(is_dark);
    theme.set_fg(if is_dark {
        Color::from_rgb_u8(255, 255, 255)
    } else {
        Color::from_rgb_u8(17, 17, 17)
    });

    let gradient = covenant_core::theme::get_theme_option(theme_gradient).gradient;
    let preview = covenant_core::theme::parse_custom_gradient(theme_gradient);
    let (from, to) = match preview {
        Some(preview) => (rgb(preview.from), rgb(preview.to)),
        None => (rgb(palette.accent), rgb(palette.accent)),
    };
    let _ = gradient;
    theme.set_window_gradient(slint::Brush::LinearGradient(slint::LinearGradientBrush::new(
        slint::Brush::SolidColor(from),
        slint::Brush::SolidColor(to),
    )));

    theme.set_surface(rgb(Rgb::new(
        if is_dark { 0x1b } else { 0xff },
        if is_dark { 0x1c } else { 0xff },
        if is_dark { 0x1f } else { 0xff },
    )));
    theme.set_surface_strong(rgb(Rgb::new(
        if is_dark { 0x23 } else { 0xf4 },
        if is_dark { 0x24 } else { 0xf4 },
        if is_dark { 0x28 } else { 0xf2 },
    )));

    theme.set_accent(rgb(palette.accent));
    theme.set_accent_soft(rgba(palette.accent_soft));
    theme.set_accent_strong(rgba(palette.accent_strong));
    theme.set_on_accent(rgb(palette.on_accent));

    theme.set_user_text(rgb(palette.user_text));
    theme.set_user_bg(rgba(palette.user_bg));
    theme.set_user_border(rgba(palette.user_border));
    theme.set_assistant_text(rgb(palette.assistant_text));
    theme.set_assistant_bg(rgba(palette.assistant_bg));
    theme.set_assistant_border(rgba(palette.assistant_border));
    theme.set_meta_text(rgb(palette.meta_text));
    theme.set_scroll_thumb(rgba(palette.scrollbar_thumb));
    theme.set_scroll_thumb_hover(rgba(palette.scrollbar_thumb_hover));

    theme.set_positive(rgb(Rgb::new(
        if is_dark { 0x7f } else { 0x2f },
        if is_dark { 0xb0 } else { 0x7d },
        if is_dark { 0x8c } else { 0x4f },
    )));
    theme.set_negative(rgb(Rgb::new(
        if is_dark { 0xd0 } else { 0xa6 },
        if is_dark { 0x8a } else { 0x3d },
        if is_dark { 0x7d } else { 0x52 },
    )));

    theme.set_card(if is_dark {
        Color::from_argb_u8(9, 255, 255, 255)
    } else {
        Color::from_argb_u8(9, 0, 0, 0)
    });
    theme.set_card_strong(if is_dark {
        Color::from_argb_u8(18, 255, 255, 255)
    } else {
        Color::from_argb_u8(18, 0, 0, 0)
    });
    theme.set_hairline(if is_dark {
        Color::from_argb_u8(26, 255, 255, 255)
    } else {
        Color::from_argb_u8(26, 23, 23, 23)
    });
    theme.set_hairline_strong(if is_dark {
        Color::from_argb_u8(51, 255, 255, 255)
    } else {
        Color::from_argb_u8(51, 23, 23, 23)
    });

    theme.set_neutral(colors(
        build_neutral_scale(mode, covenant_core::theme::get_theme_neutral_tint(theme_gradient))
            .into_iter()
            .map(|(_, value)| rgb(value)),
    ));
    theme.set_success(colors(semantic_ramp(DARK_SUCCESS, is_dark)));
    theme.set_warning(colors(semantic_ramp(DARK_WARNING, is_dark)));
    theme.set_danger(colors(semantic_ramp(DARK_DANGER, is_dark)));
    theme.set_series(colors(
        build_series_palette(palette.accent, mode)
            .into_iter()
            .map(rgb),
    ));
    theme.set_tier(colors(tier_colors(palette.gamification)));

    theme.set_texture_opacity((texture_intensity.clamp(0.0, 100.0) / 100.0 * 0.22) as f32);
}

/// Applies `chart`/`code` colours that only depend on the mode.
pub fn apply_code_theme(ui: &MainWindow, theme_gradient: Option<&str>) {
    let theme = ui.global::<Theme>();
    let is_dark = get_theme_mode(theme_gradient).is_dark();
    let (fg, comment, punct, tag, function, number, keyword, string, operator, property) = if is_dark {
        (
            0xd4d4d4, 0x8b949e, 0xc9ccd1, 0xe58e8e, 0x8fb4e0, 0xe0b080, 0xc792ea, 0xa6d189,
            0xc9ccd1, 0xe0b080,
        )
    } else {
        (
            0x24292f, 0x6e7781, 0x4b5563, 0xb42318, 0x1d4ed8, 0x9a3412, 0x6d28d9, 0x047857,
            0x374151, 0x9a3412,
        )
    };
    let hex = |packed: u32| Color::from_rgb_u8((packed >> 16) as u8, (packed >> 8) as u8, packed as u8);
    theme.set_code_fg(hex(fg));
    theme.set_code_comment(hex(comment));
    theme.set_code_punctuation(hex(punct));
    theme.set_code_tag(hex(tag));
    theme.set_code_function(hex(function));
    theme.set_code_number(hex(number));
    theme.set_code_keyword(hex(keyword));
    theme.set_code_string(hex(string));
    theme.set_code_operator(hex(operator));
    theme.set_code_property(hex(property));
}
