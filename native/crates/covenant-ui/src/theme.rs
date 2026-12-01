//! egui-facing theme layer.
//!
//! This module is intentionally a *view* over [`covenant_core::theme`]: every
//! colour that depends on the user's gradient is read from core (so the native
//! port cannot drift from the Electron app), while the static CSS ramps that
//! core does not expose as `Color32` are mirrored here.
//!
//! Source of truth for the static values: `src/renderer/src/assets/index.css`
//! (dark/light blocks) and `docs/rust-port/03-design-system-audit.md` §1.
//!
//! Fidelity notes:
//! * the neutral ramp is *reversed* in light mode — `n50` is the strongest ink
//!   in both modes, which is why the renderer stores roles, never hex values;
//! * semantic ramps are the exact reversal of the dark arrays (§1.5);
//! * `--ui-surface*` and `--ui-positive/negative` are static tokens, not
//!   derived from the accent.

use covenant_core::theme::{
    build_neutral_scale, build_series_palette, get_theme_mode, get_theme_neutral_tint,
    get_theme_palette, normalize_theme_gradient, parse_custom_gradient, theme_options,
    GradientPreview, Rgb, Rgba, ThemeMode, ThemePalette, NEUTRAL_SHADES,
};
use egui::{Color32, CornerRadius, FontFamily, FontId};

// ---------------------------------------------------------------------------
// Static ramps (index 0 = shade 50, index 10 = shade 950), dark ordering.
// ---------------------------------------------------------------------------

/// `--success-*`, Tailwind emerald.
const DARK_SUCCESS: [u32; 11] = [
    0xECFDF5, 0xD1FAE5, 0xA7F3D0, 0x6EE7B7, 0x34D399, 0x10B981, 0x059669, 0x047857, 0x065F46,
    0x064E3B, 0x022C22,
];

/// `--warning-*`, Tailwind amber.
const DARK_WARNING: [u32; 11] = [
    0xFFFBEB, 0xFEF3C7, 0xFDE68A, 0xFCD34D, 0xFBBF24, 0xF59E0B, 0xD97706, 0xB45309, 0x92400E,
    0x78350F, 0x451A03,
];

/// `--danger-*`, Tailwind red.
const DARK_DANGER: [u32; 11] = [
    0xFEF2F2, 0xFEE2E2, 0xFECACA, 0xFCA5A5, 0xF87171, 0xEF4444, 0xDC2626, 0xB91C1C, 0x991B1B,
    0x7F1D1D, 0x450A0A,
];

// ---------------------------------------------------------------------------
// Shadow tokens
// ---------------------------------------------------------------------------

/// One shadow layer from the CSS `box-shadow` lists.
///
/// egui has no Gaussian blur, so [`crate::components::glass_panel`] fakes the
/// blur by stacking expanding rounded rectangles. `blur` is the CSS blur
/// radius, `spread` the (usually negative) spread, and `color` carries the
/// final alpha.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowLayer {
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color32,
}

impl ShadowLayer {
    pub const fn new(offset_y: f32, blur: f32, spread: f32, color: Color32) -> Self {
        Self {
            offset_y,
            blur,
            spread,
            color,
        }
    }
}

/// A two-layer CSS shadow (`--surface-shadow` / `--modal-shadow`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowSpec {
    pub layers: [ShadowLayer; 2],
}

impl ShadowSpec {
    pub const fn new(layers: [ShadowLayer; 2]) -> Self {
        Self { layers }
    }
}

// ---------------------------------------------------------------------------
// Design constants (§1.8 / §2 / §3)
// ---------------------------------------------------------------------------

/// `--ui-space-*` in points.
pub mod spacing {
    pub const XXS: f32 = 2.0;
    pub const XS: f32 = 4.0;
    pub const SM: f32 = 8.0;
    pub const MD: f32 = 12.0;
    pub const LG: f32 = 16.0;
    pub const XL: f32 = 24.0;
}

/// Radii used by the app, in points. egui's [`egui::CornerRadius`] is integer
/// based, hence [`corner`] for the conversion (pill radii are clamped).
pub mod radius {
    pub const SM: f32 = 6.0;
    pub const MD: f32 = 10.0;
    pub const BUTTON: f32 = 8.0;
    pub const INPUT: f32 = 12.0;
    pub const LG: f32 = 14.0;
    pub const CARD: f32 = 16.0;
    pub const BAR: f32 = 16.0;
    pub const KBD: f32 = 5.0;
    pub const PILL: f32 = 999.0;

    /// Converts a CSS radius into egui's integer corner radius.
    pub fn corner(radius: f32) -> egui::CornerRadius {
        let clamped = radius.clamp(0.0, 255.0);
        egui::CornerRadius::same(clamped.round() as u8)
    }
}

/// `--ui-font-size-*` plus the Tailwind sizes the chat/settings UI uses.
pub mod type_scale {
    /// Uppercase labels, Kbd.
    pub const KBD: f32 = 10.0;
    /// `--ui-font-size-xs` (surface captions).
    pub const XS: f32 = 10.5;
    /// `--ui-font-size-sm`.
    pub const SM: f32 = 11.5;
    /// Chat bubbles / reasoning body (13/1.625).
    pub const CHAT: f32 = 13.0;
    /// `--ui-font-size-md`.
    pub const MD: f32 = 13.0;
    /// `--ui-font-size-lg`, metric values.
    pub const LG: f32 = 15.0;
    /// Settings body text.
    pub const BODY: f32 = 14.0;
    /// Markdown h2 / card title.
    pub const TITLE: f32 = 16.0;
    /// Command bar input.
    pub const INPUT: f32 = 18.0;
    /// Settings page title (24/600, −.02em).
    pub const PAGE_TITLE: f32 = 24.0;
}

/// Font weights used by the CSS (egui has no variable-weight font axis, so
/// these document the intended weight for callers that pick a face).
pub mod weight {
    pub const REGULAR: u16 = 400;
    pub const MEDIUM: u16 = 500;
    pub const SEMIBOLD: u16 = 600;
}

/// `chat` bubble font: 13 px proportional.
pub fn chat_font() -> FontId {
    FontId::new(type_scale::CHAT, FontFamily::Proportional)
}

/// Code / diff font: 12 px monospace.
pub fn code_font() -> FontId {
    FontId::new(12.0, FontFamily::Monospace)
}

/// Meta text, badges and uppercase labels: 11 px.
pub fn small_label() -> FontId {
    FontId::new(11.0, FontFamily::Proportional)
}

// ---------------------------------------------------------------------------
// Colour helpers
// ---------------------------------------------------------------------------

/// Converts a core [`Rgb`] to an opaque egui colour.
pub fn rgb(color: Rgb) -> Color32 {
    Color32::from_rgb(color.r, color.g, color.b)
}

/// Converts a core [`Rgba`] (straight alpha) to egui's premultiplied storage.
pub fn rgba(color: Rgba) -> Color32 {
    Color32::from_rgba_unmultiplied(color.rgb.r, color.rgb.g, color.rgb.b, color.a)
}

/// Replaces the alpha channel of a colour, keeping its *straight* RGB.
///
/// `Color32` stores premultiplied components, so reading `.r()` directly from a
/// translucent colour would darken it; `to_srgba_unmultiplied` recovers the CSS
/// colour first. This is what makes `with_alpha(white/10, …)` stay white
/// instead of turning grey.
pub fn with_alpha(color: Color32, alpha: f32) -> Color32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    let [r, g, b, _] = color.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// CSS `color-mix` style source-over compositing (`over` painted on `base`).
///
/// Both inputs are straight-alpha colours; the result is straight-alpha too,
/// which is what egui's `from_rgba_unmultiplied` expects.
pub fn over(base: Color32, overlay: Color32) -> Color32 {
    let [or, og, ob, oa] = overlay.to_srgba_unmultiplied();
    let [br, bg, bb, ba] = base.to_srgba_unmultiplied();
    let oa = oa as f32 / 255.0;
    let ba = ba as f32 / 255.0;
    let out_a = oa + ba * (1.0 - oa);
    if out_a <= f32::EPSILON {
        return Color32::TRANSPARENT;
    }
    let mix = |o: u8, b: u8| -> u8 {
        let value = (o as f32 * oa + b as f32 * ba * (1.0 - oa)) / out_a;
        value.round().clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(
        mix(or, br),
        mix(og, bg),
        mix(ob, bb),
        (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

/// Straight-alpha colour interpolation (CSS `lerp`).
pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let [ar, ag, ab, aa] = a.to_srgba_unmultiplied();
    let [br, bg, bb, ba] = b.to_srgba_unmultiplied();
    let mix = |x: u8, y: u8| -> u8 {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(mix(ar, br), mix(ag, bg), mix(ab, bb), mix(aa, ba))
}

/// Multiplies RGB channels (`filter: brightness()`), preserving alpha.
pub fn brightness(color: Color32, factor: f32) -> Color32 {
    let scale = factor.max(0.0);
    let [r, g, b, a] = color.to_srgba_unmultiplied();
    let c = |v: u8| -> u8 { (v as f32 * scale).round().clamp(0.0, 255.0) as u8 };
    Color32::from_rgba_unmultiplied(c(r), c(g), c(b), a)
}

fn from_hex(hex: u32) -> Color32 {
    Color32::from_rgb(
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
    )
}

fn semantic_ramp(dark: [u32; 11], mode: ThemeMode) -> [Color32; 11] {
    let mut out = [Color32::BLACK; 11];
    for (slot, hex) in out.iter_mut().zip(dark) {
        *slot = from_hex(hex);
    }
    if !mode.is_dark() {
        // Light mode is the exact reversal of the dark ramp (audit §1.5).
        out.reverse();
    }
    out
}

fn shadows(mode: ThemeMode) -> (ShadowSpec, ShadowSpec) {
    if mode.is_dark() {
        (
            ShadowSpec::new([
                ShadowLayer::new(12.0, 32.0, -12.0, Color32::from_black_alpha(140)),
                ShadowLayer::new(2.0, 6.0, 0.0, Color32::from_black_alpha(71)),
            ]),
            ShadowSpec::new([
                ShadowLayer::new(24.0, 64.0, -16.0, Color32::from_black_alpha(166)),
                ShadowLayer::new(4.0, 12.0, 0.0, Color32::from_black_alpha(89)),
            ]),
        )
    } else {
        // Light shadows are warm (35,30,25) and much softer.
        (
            ShadowSpec::new([
                ShadowLayer::new(
                    12.0,
                    32.0,
                    -14.0,
                    Color32::from_rgba_unmultiplied(35, 30, 25, 46),
                ),
                ShadowLayer::new(
                    2.0,
                    6.0,
                    0.0,
                    Color32::from_rgba_unmultiplied(35, 30, 25, 15),
                ),
            ]),
            ShadowSpec::new([
                ShadowLayer::new(
                    24.0,
                    64.0,
                    -18.0,
                    Color32::from_rgba_unmultiplied(35, 30, 25, 56),
                ),
                ShadowLayer::new(
                    4.0,
                    12.0,
                    0.0,
                    Color32::from_rgba_unmultiplied(35, 30, 25, 20),
                ),
            ]),
        )
    }
}

// ---------------------------------------------------------------------------
// UiTheme
// ---------------------------------------------------------------------------

/// The complete renderer-facing theme.
///
/// Every field is in points/`Color32`; no CSS strings leak into the UI crate.
/// Build it once per config change and pass `&UiTheme` to widgets.
#[derive(Clone, Debug)]
pub struct UiTheme {
    pub mode: ThemeMode,

    // -- derived identity (covenant-core) --
    pub gradient_from: Color32,
    pub gradient_to: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub accent_strong: Color32,
    pub on_accent: Color32,
    pub user_text: Color32,
    pub user_bg: Color32,
    pub user_border: Color32,
    pub assistant_text: Color32,
    pub assistant_bg: Color32,
    pub assistant_border: Color32,
    pub meta_text: Color32,
    pub scrollbar_thumb: Color32,
    pub scrollbar_thumb_hover: Color32,
    pub series: [Color32; 6],
    pub neutral: [Color32; 11],

    // -- static CSS variables --
    pub fg: Color32,
    pub on_danger: Color32,
    pub success: [Color32; 11],
    pub warning: [Color32; 11],
    pub danger: [Color32; 11],

    // -- derived `--ui-*` surfaces --
    pub surface: Color32,
    pub surface_strong: Color32,
    pub positive: Color32,
    pub negative: Color32,
    pub grid: Color32,
    pub axis: Color32,

    // -- shadows --
    pub surface_shadow: ShadowSpec,
    pub modal_shadow: ShadowSpec,
}

impl UiTheme {
    /// Builds the theme for a stored `themeGradient` (Tailwind class or custom
    /// `from-[#…] to-[#…]`). Unknown values normalize to Graphite.
    pub fn from_gradient(theme_gradient: Option<&str>) -> Self {
        let normalized = normalize_theme_gradient(theme_gradient);
        let mode = get_theme_mode(Some(&normalized));
        let palette: ThemePalette = get_theme_palette(Some(&normalized));
        let neutral_tint = get_theme_neutral_tint(Some(&normalized));

        let preview: GradientPreview = theme_options()
            .iter()
            .find(|option| option.gradient_class == normalized.as_str())
            .map(|option| option.preview)
            .or_else(|| parse_custom_gradient(&normalized))
            .unwrap_or(GradientPreview {
                from: Rgb::new(0x1B, 0x1C, 0x1F),
                to: Rgb::new(0x16, 0x17, 0x19),
            });

        let mut neutral = [Color32::BLACK; 11];
        for (slot, (_, color)) in neutral
            .iter_mut()
            .zip(build_neutral_scale(mode, neutral_tint))
        {
            *slot = rgb(color);
        }

        let mut series = [Color32::BLACK; 6];
        for (slot, color) in series
            .iter_mut()
            .zip(build_series_palette(palette.accent, mode))
        {
            *slot = rgb(color);
        }

        let (surface_shadow, modal_shadow) = shadows(mode);
        let dark = mode.is_dark();

        Self {
            mode,
            gradient_from: rgb(preview.from),
            gradient_to: rgb(preview.to),
            accent: rgb(palette.accent),
            accent_soft: rgba(palette.accent_soft),
            accent_strong: rgba(palette.accent_strong),
            on_accent: rgb(palette.on_accent),
            user_text: rgb(palette.user_text),
            user_bg: rgba(palette.user_bg),
            user_border: rgba(palette.user_border),
            assistant_text: rgb(palette.assistant_text),
            assistant_bg: rgba(palette.assistant_bg),
            assistant_border: rgba(palette.assistant_border),
            meta_text: rgb(palette.meta_text),
            scrollbar_thumb: rgba(palette.scrollbar_thumb),
            scrollbar_thumb_hover: rgba(palette.scrollbar_thumb_hover),
            series,
            neutral,
            fg: if dark {
                Color32::from_rgb(255, 255, 255)
            } else {
                Color32::from_rgb(17, 17, 17)
            },
            on_danger: Color32::WHITE,
            success: semantic_ramp(DARK_SUCCESS, mode),
            warning: semantic_ramp(DARK_WARNING, mode),
            danger: semantic_ramp(DARK_DANGER, mode),
            surface: if dark {
                Color32::from_rgb(0x1B, 0x1C, 0x1F)
            } else {
                Color32::WHITE
            },
            surface_strong: if dark {
                Color32::from_rgb(0x23, 0x24, 0x28)
            } else {
                Color32::from_rgb(0xF4, 0xF4, 0xF2)
            },
            positive: if dark {
                Color32::from_rgb(0x7F, 0xB0, 0x8C)
            } else {
                Color32::from_rgb(0x2F, 0x7D, 0x4F)
            },
            negative: if dark {
                Color32::from_rgb(0xD0, 0x8A, 0x7D)
            } else {
                Color32::from_rgb(0xA6, 0x3D, 0x52)
            },
            grid: Color32::from_rgba_unmultiplied(
                if dark { 255 } else { 0 },
                if dark { 255 } else { 0 },
                if dark { 255 } else { 0 },
                20,
            ),
            axis: rgb(palette.meta_text),
            surface_shadow,
            modal_shadow,
        }
    }

    /// Graphite.
    pub fn default_theme() -> Self {
        Self::from_gradient(None)
    }

    pub fn is_dark(&self) -> bool {
        self.mode.is_dark()
    }

    /// Resolves a Tailwind shade (`50` … `950`) to its themed neutral.
    pub fn neutral(&self, shade: u16) -> Color32 {
        for (index, candidate) in NEUTRAL_SHADES.iter().enumerate() {
            if *candidate == shade {
                return self.neutral[index];
            }
        }
        self.neutral[5]
    }

    /// Resolves a semantic shade (`50` … `950`).
    pub fn success(&self, shade: u16) -> Color32 {
        shade_of(&self.success, shade)
    }

    pub fn warning(&self, shade: u16) -> Color32 {
        shade_of(&self.warning, shade)
    }

    pub fn danger(&self, shade: u16) -> Color32 {
        shade_of(&self.danger, shade)
    }

    /// 1-based series lookup (`--ui-series-1` … `6`).
    pub fn series(&self, index: usize) -> Color32 {
        self.series[index.clamp(1, 6) - 1]
    }

    pub fn n50(&self) -> Color32 {
        self.neutral[0]
    }
    pub fn n100(&self) -> Color32 {
        self.neutral[1]
    }
    pub fn n200(&self) -> Color32 {
        self.neutral[2]
    }
    pub fn n300(&self) -> Color32 {
        self.neutral[3]
    }
    pub fn n400(&self) -> Color32 {
        self.neutral[4]
    }
    pub fn n500(&self) -> Color32 {
        self.neutral[5]
    }
    pub fn n600(&self) -> Color32 {
        self.neutral[6]
    }
    pub fn n700(&self) -> Color32 {
        self.neutral[7]
    }
    pub fn n800(&self) -> Color32 {
        self.neutral[8]
    }
    pub fn n900(&self) -> Color32 {
        self.neutral[9]
    }
    pub fn n950(&self) -> Color32 {
        self.neutral[10]
    }

    // Role aliases used by the shared widget recipes.

    /// Primary text/icon colour (`neutral-100`).
    pub fn text(&self) -> Color32 {
        self.n100()
    }

    /// Secondary text/icons (`neutral-400`).
    pub fn text_muted(&self) -> Color32 {
        self.n400()
    }

    /// Disabled text (`neutral-600`).
    pub fn text_disabled(&self) -> Color32 {
        self.n600()
    }

    /// Hairline border (`neutral-800`).
    pub fn border(&self) -> Color32 {
        self.n800()
    }

    /// `border-white/10`, the panel outline in both modes (§3.2, checklist 3).
    pub fn glass_border(&self) -> Color32 {
        Color32::from_rgba_unmultiplied(255, 255, 255, 26)
    }

    /// `bg-white/10` hover fill for toolbar buttons (literal white per audit
    /// checklist 8, including light mode).
    pub fn hover_fill(&self) -> Color32 {
        Color32::from_rgba_unmultiplied(255, 255, 255, 26)
    }

    /// `border-white/20` hover outline.
    pub fn hover_border(&self) -> Color32 {
        Color32::from_rgba_unmultiplied(255, 255, 255, 51)
    }

    /// Focus language: `outline: 2px solid rgb(var(--ui-fg) / .7)`.
    pub fn focus_color(&self) -> Color32 {
        with_alpha(self.fg, 0.7)
    }

    /// `--ui-fg/0.08`, the soft press fill.
    pub fn soft_press_fill(&self) -> Color32 {
        with_alpha(self.fg, 0.08)
    }

    /// The panel fill for a modal backdrop (`black/60`).
    pub fn backdrop(&self) -> Color32 {
        Color32::from_rgba_unmultiplied(0, 0, 0, 153)
    }
}

fn shade_of(ramp: &[Color32; 11], shade: u16) -> Color32 {
    for (index, candidate) in NEUTRAL_SHADES.iter().enumerate() {
        if *candidate == shade {
            return ramp[index];
        }
    }
    ramp[5]
}

impl Default for UiTheme {
    fn default() -> Self {
        Self::default_theme()
    }
}

/// Convenience: a pill corner radius that keeps egui's `u8` constraint.
pub fn pill_radius(height: f32) -> CornerRadius {
    radius::corner(height * 0.5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::theme::{
        build_neutral_scale, build_palette_from_gradient, build_series_palette, get_theme_mode,
        get_theme_neutral_tint, get_theme_palette, theme_options,
    };

    fn assert_close(actual: Color32, expected: Color32) {
        assert_eq!(
            (actual.r(), actual.g(), actual.b(), actual.a()),
            (expected.r(), expected.g(), expected.b(), expected.a()),
            "colour mismatch: {actual:?} != {expected:?}"
        );
    }

    #[test]
    fn every_preset_matches_core_exactly() {
        // Covers Graphite, Slate and the green preset (called Moss in core;
        // "Verdant" in the product copy) plus all light palettes.
        for option in theme_options() {
            let theme = UiTheme::from_gradient(Some(option.gradient_class));
            assert_eq!(theme.mode, option.mode, "{}", option.id);
            assert_close(theme.accent, rgb(option.palette.accent));
            assert_close(theme.accent_soft, rgba(option.palette.accent_soft));
            assert_close(theme.accent_strong, rgba(option.palette.accent_strong));
            assert_close(theme.on_accent, rgb(option.palette.on_accent));
            assert_close(theme.user_text, rgb(option.palette.user_text));
            assert_close(theme.user_bg, rgba(option.palette.user_bg));
            assert_close(theme.user_border, rgba(option.palette.user_border));
            assert_close(theme.assistant_text, rgb(option.palette.assistant_text));
            assert_close(theme.assistant_bg, rgba(option.palette.assistant_bg));
            assert_close(
                theme.assistant_border,
                rgba(option.palette.assistant_border),
            );
            assert_close(theme.meta_text, rgb(option.palette.meta_text));
            assert_close(theme.gradient_from, rgb(option.preview.from));
            assert_close(theme.gradient_to, rgb(option.preview.to));

            let neutral = build_neutral_scale(option.mode, option.neutral_tint);
            for (index, (_, color)) in neutral.iter().enumerate() {
                assert_close(theme.neutral[index], rgb(*color));
            }
            let series = build_series_palette(option.palette.accent, option.mode);
            for (index, color) in series.iter().enumerate() {
                assert_close(theme.series[index], rgb(*color));
            }
        }
    }

    #[test]
    fn graphite_and_slate_tokens_are_exact() {
        let graphite = UiTheme::from_gradient(Some("from-[#1B1C1F] to-[#161719]"));
        assert_close(graphite.accent, Color32::from_rgb(0xE6, 0xE6, 0xE3));
        assert_close(graphite.n50(), Color32::from_rgb(0xFA, 0xFA, 0xFA));
        assert_close(graphite.n950(), Color32::from_rgb(0x0A, 0x0A, 0x0A));
        assert_close(graphite.meta_text, Color32::from_rgb(0x9A, 0x9A, 0x98));
        assert_close(graphite.surface, Color32::from_rgb(0x1B, 0x1C, 0x1F));
        assert_close(graphite.fg, Color32::WHITE);
        assert_close(graphite.success[0], Color32::from_rgb(0xEC, 0xFD, 0xF5));

        let slate = UiTheme::from_gradient(Some("from-[#1A1F25] to-[#15181C]"));
        assert_close(slate.accent, Color32::from_rgb(0x83, 0xA9, 0xDC));
        assert_close(slate.meta_text, Color32::from_rgb(0x98, 0xA2, 0xAC));
        // Slate tints the neutral ramp: neutral-500 stays a cool grey.
        assert!(slate.n500().b() > slate.n500().r());
        assert_close(
            slate.scrollbar_thumb,
            Color32::from_rgba_unmultiplied(255, 255, 255, 41),
        );
        assert_close(
            slate.scrollbar_thumb_hover,
            Color32::from_rgba_unmultiplied(255, 255, 255, 66),
        );
    }

    #[test]
    fn custom_verdant_gradient_uses_core_math() {
        let gradient = "from-[#0E1A12] to-[#08110C]";
        let theme = UiTheme::from_gradient(Some(gradient));
        let palette = get_theme_palette(Some(gradient));
        assert_eq!(theme.mode, get_theme_mode(Some(gradient)));
        assert_close(theme.accent, rgb(palette.accent));
        // Parse through core and rebuild the exact expected neutral ramp.
        let parsed = parse_custom_gradient(gradient).unwrap_or(GradientPreview {
            from: Rgb::new(0, 0, 0),
            to: Rgb::new(0, 0, 0),
        });
        let expected = build_palette_from_gradient(parsed.from, parsed.to);
        assert_close(theme.accent, rgb(expected.accent));
        let neutral = build_neutral_scale(
            get_theme_mode(Some(gradient)),
            get_theme_neutral_tint(Some(gradient)),
        );
        for (index, (_, color)) in neutral.iter().enumerate() {
            assert_close(theme.neutral[index], rgb(*color));
        }
        // A verdant accent reads green.
        assert!(theme.accent.g() > theme.accent.r());
    }

    #[test]
    fn light_palette_inverts_neutrals_and_semantics() {
        let light = UiTheme::from_gradient(Some("from-[#FEFEFD] to-[#F6F6F3]"));
        assert!(!light.is_dark());
        assert_close(light.fg, Color32::from_rgb(17, 17, 17));
        assert_close(light.accent, Color32::from_rgb(0x1F, 0x1F, 0x1F));
        let expected_neutral = build_neutral_scale(
            get_theme_mode(Some("from-[#FEFEFD] to-[#F6F6F3]")),
            get_theme_neutral_tint(Some("from-[#FEFEFD] to-[#F6F6F3]")),
        );
        for (index, (_, color)) in expected_neutral.iter().enumerate() {
            assert_close(
                light.neutral[index],
                Color32::from_rgb(color.r, color.g, color.b),
            );
        }
        assert_close(light.surface, Color32::WHITE);
        assert_close(light.surface_strong, Color32::from_rgb(0xF4, 0xF4, 0xF2));
        // Semantic ramps are the dark arrays reversed (shade 50 gets the
        // darkest ink, shade 950 the lightest wash).
        assert_close(light.success[0], Color32::from_rgb(0x02, 0x2C, 0x22));
        assert_close(light.success[1], Color32::from_rgb(0x06, 0x4E, 0x3B));
        assert_close(light.success[10], Color32::from_rgb(0xEC, 0xFD, 0xF5));
        assert_close(light.danger[0], Color32::from_rgb(0x45, 0x0A, 0x0A));
        assert_close(light.danger[10], Color32::from_rgb(0xFE, 0xF2, 0xF2));
        // Light shadows are warm, not black.
        assert!(light.surface_shadow.layers[0].color.b() < 30);
        // Text roles track the inverted ramp.
        assert_close(light.text(), light.n100());
        assert_close(light.text_muted(), light.n400());
    }

    #[test]
    fn helpers_composite_like_css() {
        let red = Color32::from_rgb(255, 0, 0);
        let blue = Color32::from_rgb(0, 0, 255);
        let half_blue = Color32::from_rgba_unmultiplied(0, 0, 255, 128);
        let mixed = over(red, half_blue);
        assert!(mixed.r() > 100 && mixed.r() < 160, "{mixed:?}");
        assert!(mixed.b() > 100, "{mixed:?}");
        assert_eq!(mixed.a(), 255);

        let transparent = over(red, Color32::TRANSPARENT);
        assert_eq!(transparent, red);

        let mid = lerp_color(red, blue, 0.5);
        assert_eq!(mid.r(), 128);
        assert_eq!(mid.b(), 128);

        let dim = with_alpha(red, 0.25);
        let [dr, dg, db, da] = dim.to_srgba_unmultiplied();
        assert_eq!(da, 64);
        assert_eq!((dr, dg, db), (255, 0, 0));

        let bright = brightness(Color32::from_rgb(100, 100, 100), 1.06);
        assert_eq!(bright.r(), 106);
    }

    #[test]
    fn neutral_lookup_falls_back_to_mid() {
        let theme = UiTheme::default();
        assert_eq!(theme.neutral(700), theme.n700());
        assert_eq!(theme.neutral(123), theme.n500());
        assert_eq!(theme.success(999), theme.success[5]);
        assert_eq!(theme.series(1), theme.series[0]);
        assert_eq!(theme.series(99), theme.series[5]);
    }

    #[test]
    fn radius_and_fonts_follow_the_audit() {
        assert_eq!(radius::corner(radius::CARD).nw, 16);
        assert_eq!(radius::corner(radius::PILL).nw, 255);
        assert_eq!(chat_font().size, 13.0);
        assert_eq!(code_font().size, 12.0);
        assert_eq!(small_label().size, 11.0);
        assert_eq!(spacing::MD, 12.0);
    }
}
