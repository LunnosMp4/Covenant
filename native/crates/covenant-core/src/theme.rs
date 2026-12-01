//! Theme system, ported one-to-one from `src/shared/theme/theme.ts`.
//!
//! The Electron app derives two things from a single persisted value
//! (`themeGradient`, a Tailwind gradient class such as
//! `from-[#1B1C1F] to-[#161719]`):
//!
//! 1. a semantic palette (accent, chat bubbles, scrollbars, meta text);
//! 2. an eleven-step neutral ramp (`--n-50` … `--n-950`) tinted by the theme.
//!
//! Both are reproduced here with the exact same arithmetic so the native
//! renderer paints the same colours, including custom user gradients.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    pub fn is_dark(self) -> bool {
        matches!(self, ThemeMode::Dark)
    }
}

/// An 8-bit sRGB colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Parses `#rgb` or `#rrggbb`. Returns `None` for anything else, matching
    /// the JavaScript helper which assumes a valid hex string.
    pub fn parse_hex(input: &str) -> Option<Self> {
        let cleaned = input.trim().trim_start_matches('#');
        let expanded = match cleaned.len() {
            3 => {
                let mut out = String::with_capacity(6);
                for ch in cleaned.chars() {
                    out.push(ch);
                    out.push(ch);
                }
                out
            }
            6 => cleaned.to_string(),
            _ => return None,
        };
        let value = u32::from_str_radix(&expanded, 16).ok()?;
        Some(Self {
            r: ((value >> 16) & 0xff) as u8,
            g: ((value >> 8) & 0xff) as u8,
            b: (value & 0xff) as u8,
        })
    }

    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// `#AARRGGBB`, the literal format accepted by Slint for translucent
    /// colours (Slint reads alpha first, unlike CSS).
    pub fn to_slint_hex(self, alpha: u8) -> String {
        format!("#{:02x}{:02x}{:02x}{:02x}", alpha, self.r, self.g, self.b)
    }

    pub fn to_triplet(self) -> String {
        format!("{} {} {}", self.r, self.g, self.b)
    }

    pub fn blend(self, tint: Rgb, amount: f64) -> Rgb {
        Rgb {
            r: clamp_byte(self.r as f64 + (tint.r as f64 - self.r as f64) * amount),
            g: clamp_byte(self.g as f64 + (tint.g as f64 - self.g as f64) * amount),
            b: clamp_byte(self.b as f64 + (tint.b as f64 - self.b as f64) * amount),
        }
    }

    pub fn relative_luminance(self) -> f64 {
        fn channel(value: u8) -> f64 {
            let normalized = value as f64 / 255.0;
            if normalized <= 0.039_28 {
                normalized / 12.92
            } else {
                ((normalized + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }

    pub fn average_luma(self) -> f64 {
        (0.299 * self.r as f64 + 0.587 * self.g as f64 + 0.114 * self.b as f64) / 255.0
    }

    pub fn hsl(self) -> (f64, f64, f64) {
        rgb_to_hsl(self.r as f64, self.g as f64, self.b as f64)
    }
}

impl fmt::Display for Rgb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_hex())
    }
}

/// A colour with an 8-bit alpha channel, mirroring the `rgba(r, g, b, a)` CSS
/// strings in the palette table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgba {
    pub rgb: Rgb,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            rgb: Rgb::new(r, g, b),
            a,
        }
    }

    /// Parses `rgba(r, g, b, a)` where `a` is in `0.0..=1.0`, exactly like the
    /// CSS source values.
    pub fn parse_css(input: &str) -> Option<Self> {
        let body = input.trim().strip_prefix("rgba(")?.strip_suffix(')')?;
        let mut parts = body.split(',');
        let r = parts.next()?.trim().parse::<u8>().ok()?;
        let g = parts.next()?.trim().parse::<u8>().ok()?;
        let b = parts.next()?.trim().parse::<u8>().ok()?;
        let a = parts.next()?.trim().parse::<f64>().ok()?;
        Some(Self::new(
            r,
            g,
            b,
            (a.clamp(0.0, 1.0) * 255.0).round() as u8,
        ))
    }

    pub fn to_css(self) -> String {
        format!(
            "rgba({}, {}, {}, {})",
            self.rgb.r,
            self.rgb.g,
            self.rgb.b,
            (self.a as f64 / 255.0 * 1000.0).round() / 1000.0
        )
    }

    pub fn to_slint_hex(self) -> String {
        self.rgb.to_slint_hex(self.a)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamificationColors {
    pub tier_trivial: Rgb,
    pub tier_easy: Rgb,
    pub tier_medium: Rgb,
    pub tier_hard: Rgb,
    pub tier_epic: Rgb,
    pub level: Rgb,
    pub streak: Rgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePalette {
    pub accent: Rgb,
    pub accent_soft: Rgba,
    pub accent_strong: Rgba,
    pub on_accent: Rgb,
    pub user_text: Rgb,
    pub user_bg: Rgba,
    pub user_border: Rgba,
    pub assistant_text: Rgb,
    pub assistant_bg: Rgba,
    pub assistant_border: Rgba,
    pub scrollbar_thumb: Rgba,
    pub scrollbar_thumb_hover: Rgba,
    pub meta_text: Rgb,
    pub gamification: GamificationColors,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GradientPreview {
    pub from: Rgb,
    pub to: Rgb,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NeutralTint {
    pub hex: Rgb,
    pub strength: f64,
}

#[derive(Debug, Clone)]
pub struct ThemeOption {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub mode: ThemeMode,
    pub gradient_class: &'static str,
    pub preview: GradientPreview,
    pub palette: ThemePalette,
    pub neutral_tint: NeutralTint,
}

fn rgb(hex: &'static str) -> Rgb {
    // All palette literals are valid; a compile-time table should never contain
    // a malformed colour. The fallback keeps the function total without panics.
    match Rgb::parse_hex(hex) {
        Some(value) => value,
        None => Rgb::new(0, 0, 0),
    }
}

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Rgba {
    Rgba::new(r, g, b, a)
}

const DARK_TIERS: (Rgb, Rgb, Rgb, Rgb, Rgb) = (
    Rgb::new(0x9C, 0xA3, 0xAF),
    Rgb::new(0x8F, 0xB4, 0xDC),
    Rgb::new(0xD9, 0xB3, 0x6C),
    Rgb::new(0xD9, 0x8A, 0x63),
    Rgb::new(0xD8, 0x7C, 0x8A),
);

const LIGHT_TIERS: (Rgb, Rgb, Rgb, Rgb, Rgb) = (
    Rgb::new(0x6B, 0x72, 0x80),
    Rgb::new(0x4A, 0x7F, 0xAF),
    Rgb::new(0x9A, 0x6B, 0x1F),
    Rgb::new(0xA8, 0x52, 0x34),
    Rgb::new(0xA6, 0x3D, 0x52),
);

pub const DARK_NEUTRAL_RAMP: [u32; 11] = [
    0xFAFAFA, 0xF5F5F5, 0xE5E5E5, 0xD4D4D4, 0xA3A3A3, 0x737373, 0x525252, 0x404040, 0x262626,
    0x171717, 0x0A0A0A,
];

pub const LIGHT_NEUTRAL_RAMP: [u32; 11] = [
    0x0A0A0A, 0x171717, 0x262626, 0x404040, 0x525252, 0x737373, 0xA3A3A3, 0xD4D4D4, 0xE5E5E5,
    0xF5F5F5, 0xFAFAFA,
];

pub const NEUTRAL_SHADES: [u16; 11] = [50, 100, 200, 300, 400, 500, 600, 700, 800, 900, 950];

fn build_gamification(mode: ThemeMode, accent: Rgb) -> GamificationColors {
    let (trivial, easy, medium, hard, epic) = if mode.is_dark() {
        DARK_TIERS
    } else {
        LIGHT_TIERS
    };
    GamificationColors {
        tier_trivial: trivial,
        tier_easy: easy,
        tier_medium: medium,
        tier_hard: hard,
        tier_epic: epic,
        level: accent,
        streak: accent,
    }
}

fn palette(
    mode: ThemeMode,
    accent: &'static str,
    accent_soft: Rgba,
    accent_strong: Rgba,
    on_accent: &'static str,
    user_text: &'static str,
    user_bg: Rgba,
    user_border: Rgba,
    assistant_text: &'static str,
    assistant_bg: Rgba,
    assistant_border: Rgba,
    scrollbar_thumb: Rgba,
    scrollbar_thumb_hover: Rgba,
    meta_text: &'static str,
) -> ThemePalette {
    let accent = rgb(accent);
    ThemePalette {
        accent,
        accent_soft,
        accent_strong,
        on_accent: rgb(on_accent),
        user_text: rgb(user_text),
        user_bg,
        user_border,
        assistant_text: rgb(assistant_text),
        assistant_bg,
        assistant_border,
        scrollbar_thumb,
        scrollbar_thumb_hover,
        meta_text: rgb(meta_text),
        gamification: build_gamification(mode, accent),
    }
}

macro_rules! tint {
    ($hex:literal, $strength:expr) => {
        NeutralTint {
            hex: rgb($hex),
            strength: $strength,
        }
    };
}

/// The eight shipped presets, in the exact order the Settings picker uses.
pub fn theme_options() -> &'static [ThemeOption] {
    use std::sync::OnceLock;
    static OPTIONS: OnceLock<Vec<ThemeOption>> = OnceLock::new();
    OPTIONS.get_or_init(|| {
        vec![
            ThemeOption {
                id: "dark-graphite",
                label: "Graphite",
                description: "Neutral charcoal with a silver accent",
                mode: ThemeMode::Dark,
                gradient_class: "from-[#1B1C1F] to-[#161719]",
                preview: GradientPreview {
                    from: rgb("#1B1C1F"),
                    to: rgb("#161719"),
                },
                palette: palette(
                    ThemeMode::Dark,
                    "#E6E6E3",
                    rgba(230, 230, 227, 31),
                    rgba(230, 230, 227, 66),
                    "#151515",
                    "#F6F6F4",
                    rgba(255, 255, 255, 18),
                    rgba(255, 255, 255, 26),
                    "#F1F1EF",
                    rgba(255, 255, 255, 9),
                    rgba(255, 255, 255, 20),
                    rgba(255, 255, 255, 41),
                    rgba(255, 255, 255, 66),
                    "#9A9A98",
                ),
                neutral_tint: tint!("#808080", 0.0),
            },
            ThemeOption {
                id: "dark-slate",
                label: "Slate",
                description: "Cool grey-blue with a dusty blue accent",
                mode: ThemeMode::Dark,
                gradient_class: "from-[#1A1F25] to-[#15181C]",
                preview: GradientPreview {
                    from: rgb("#1A1F25"),
                    to: rgb("#15181C"),
                },
                palette: palette(
                    ThemeMode::Dark,
                    "#83A9DC",
                    rgba(131, 169, 220, 36),
                    rgba(131, 169, 220, 77),
                    "#0B1118",
                    "#F3F7FB",
                    rgba(255, 255, 255, 18),
                    rgba(160, 190, 225, 36),
                    "#EEF2F7",
                    rgba(255, 255, 255, 9),
                    rgba(150, 180, 215, 31),
                    rgba(255, 255, 255, 41),
                    rgba(255, 255, 255, 66),
                    "#98A2AC",
                ),
                neutral_tint: tint!("#4A7FB5", 0.04),
            },
            ThemeOption {
                id: "dark-clay",
                label: "Clay",
                description: "Warm charcoal with a terracotta accent",
                mode: ThemeMode::Dark,
                gradient_class: "from-[#201C19] to-[#1A1816]",
                preview: GradientPreview {
                    from: rgb("#201C19"),
                    to: rgb("#1A1816"),
                },
                palette: palette(
                    ThemeMode::Dark,
                    "#D97757",
                    rgba(217, 119, 87, 41),
                    rgba(217, 119, 87, 82),
                    "#1A0E0A",
                    "#FAF3ED",
                    rgba(255, 244, 236, 18),
                    rgba(230, 195, 175, 36),
                    "#F5EFEA",
                    rgba(255, 255, 255, 10),
                    rgba(220, 185, 165, 31),
                    rgba(255, 255, 255, 41),
                    rgba(255, 255, 255, 66),
                    "#A39A92",
                ),
                neutral_tint: tint!("#B0633F", 0.04),
            },
            ThemeOption {
                id: "dark-moss",
                label: "Moss",
                description: "Deep green-grey with a sage accent",
                mode: ThemeMode::Dark,
                gradient_class: "from-[#1B211C] to-[#161A17]",
                preview: GradientPreview {
                    from: rgb("#1B211C"),
                    to: rgb("#161A17"),
                },
                palette: palette(
                    ThemeMode::Dark,
                    "#91B096",
                    rgba(145, 176, 150, 36),
                    rgba(145, 176, 150, 77),
                    "#101710",
                    "#F4F8F4",
                    rgba(255, 255, 255, 18),
                    rgba(185, 210, 188, 36),
                    "#EFF4EF",
                    rgba(255, 255, 255, 9),
                    rgba(170, 200, 175, 31),
                    rgba(255, 255, 255, 41),
                    rgba(255, 255, 255, 66),
                    "#99A39A",
                ),
                neutral_tint: tint!("#5C8064", 0.04),
            },
            ThemeOption {
                id: "light-porcelain",
                label: "Porcelain",
                description: "Crisp off-white with an ink accent",
                mode: ThemeMode::Light,
                gradient_class: "from-[#FEFEFD] to-[#F6F6F3]",
                preview: GradientPreview {
                    from: rgb("#FEFEFD"),
                    to: rgb("#F6F6F3"),
                },
                palette: palette(
                    ThemeMode::Light,
                    "#1F1F1F",
                    rgba(31, 31, 31, 15),
                    rgba(31, 31, 31, 41),
                    "#FFFFFF",
                    "#1C1C1A",
                    rgba(0, 0, 0, 11),
                    rgba(0, 0, 0, 19),
                    "#262624",
                    rgba(255, 255, 255, 140),
                    rgba(0, 0, 0, 15),
                    rgba(0, 0, 0, 41),
                    rgba(0, 0, 0, 66),
                    "#6B6B68",
                ),
                neutral_tint: tint!("#8A7A68", 0.035),
            },
            ThemeOption {
                id: "light-mist",
                label: "Mist",
                description: "Cool off-white with a dusty blue accent",
                mode: ThemeMode::Light,
                gradient_class: "from-[#FBFCFD] to-[#EFF3F8]",
                preview: GradientPreview {
                    from: rgb("#FBFCFD"),
                    to: rgb("#EFF3F8"),
                },
                palette: palette(
                    ThemeMode::Light,
                    "#3D6E9E",
                    rgba(61, 110, 158, 26),
                    rgba(61, 110, 158, 61),
                    "#FFFFFF",
                    "#1B2735",
                    rgba(20, 40, 60, 13),
                    rgba(35, 65, 95, 26),
                    "#24303C",
                    rgba(255, 255, 255, 148),
                    rgba(35, 60, 85, 20),
                    rgba(0, 0, 0, 41),
                    rgba(0, 0, 0, 66),
                    "#66707A",
                ),
                neutral_tint: tint!("#4A7FB5", 0.035),
            },
            ThemeOption {
                id: "light-linen",
                label: "Linen",
                description: "Warm ivory with a terracotta accent",
                mode: ThemeMode::Light,
                gradient_class: "from-[#FCF9F3] to-[#F4EDE2]",
                preview: GradientPreview {
                    from: rgb("#FCF9F3"),
                    to: rgb("#F4EDE2"),
                },
                palette: palette(
                    ThemeMode::Light,
                    "#AA5233",
                    rgba(170, 82, 51, 26),
                    rgba(170, 82, 51, 61),
                    "#FFFFFF",
                    "#2B211A",
                    rgba(80, 50, 30, 13),
                    rgba(95, 65, 40, 26),
                    "#2E2620",
                    rgba(255, 255, 255, 148),
                    rgba(90, 60, 40, 20),
                    rgba(0, 0, 0, 41),
                    rgba(0, 0, 0, 66),
                    "#746A5F",
                ),
                neutral_tint: tint!("#B08262", 0.035),
            },
            ThemeOption {
                id: "light-sage",
                label: "Sage",
                description: "Soft green-white with a sage accent",
                mode: ThemeMode::Light,
                gradient_class: "from-[#F7FAF5] to-[#EBF1E8]",
                preview: GradientPreview {
                    from: rgb("#F7FAF5"),
                    to: rgb("#EBF1E8"),
                },
                palette: palette(
                    ThemeMode::Light,
                    "#4F7359",
                    rgba(79, 115, 89, 26),
                    rgba(79, 115, 89, 61),
                    "#FFFFFF",
                    "#202B23",
                    rgba(40, 70, 50, 13),
                    rgba(50, 85, 60, 26),
                    "#26312A",
                    rgba(255, 255, 255, 148),
                    rgba(50, 80, 60, 20),
                    rgba(0, 0, 0, 41),
                    rgba(0, 0, 0, 66),
                    "#667066",
                ),
                neutral_tint: tint!("#5C8064", 0.035),
            },
        ]
    })
}

pub const DEFAULT_THEME_GRADIENT: &str = "from-[#1B1C1F] to-[#161719]";

const LEGACY_THEME_GRADIENTS: [(&str, &str); 12] = [
    (
        "from-neutral-900/95 to-[#1c0f03]",
        "from-[#1B1C1F] to-[#161719]",
    ),
    (
        "from-neutral-900 to-[#18332e]",
        "from-[#1B211C] to-[#161A17]",
    ),
    (
        "from-[#fdfdfd] to-[#badaff]",
        "from-[#FBFCFD] to-[#EFF3F8]",
    ),
    (
        "from-[#fcf7e8] to-[#cfb28f]",
        "from-[#FCF9F3] to-[#F4EDE2]",
    ),
    (
        "from-[rgb(27_28_31_/_0.96)] to-[rgb(22_23_25_/_0.94)]",
        "from-[#1B1C1F] to-[#161719]",
    ),
    (
        "from-[rgb(26_31_37_/_0.96)] to-[rgb(21_24_28_/_0.94)]",
        "from-[#1A1F25] to-[#15181C]",
    ),
    (
        "from-[rgb(32_28_25_/_0.96)] to-[rgb(26_24_22_/_0.94)]",
        "from-[#201C19] to-[#1A1816]",
    ),
    (
        "from-[rgb(27_33_28_/_0.96)] to-[rgb(22_26_23_/_0.94)]",
        "from-[#1B211C] to-[#161A17]",
    ),
    (
        "from-[rgb(254_254_253_/_0.96)] to-[rgb(246_246_243_/_0.94)]",
        "from-[#FEFEFD] to-[#F6F6F3]",
    ),
    (
        "from-[rgb(251_252_253_/_0.96)] to-[rgb(239_243_248_/_0.94)]",
        "from-[#FBFCFD] to-[#EFF3F8]",
    ),
    (
        "from-[rgb(252_249_243_/_0.96)] to-[rgb(244_237_226_/_0.94)]",
        "from-[#FCF9F3] to-[#F4EDE2]",
    ),
    (
        "from-[rgb(247_250_245_/_0.96)] to-[rgb(235_241_232_/_0.94)]",
        "from-[#F7FAF5] to-[#EBF1E8]",
    ),
];

/// Parses a custom gradient of the form `from-[#RRGGBB] to-[#RRGGBB]`.
pub fn parse_custom_gradient(theme_gradient: &str) -> Option<GradientPreview> {
    let trimmed = theme_gradient.trim();
    let rest = trimmed.strip_prefix("from-[#")?;
    let (from_hex, rest) = rest.split_once(']')?;
    let rest = rest.strip_prefix(" to-[#")?;
    let to_hex = rest.strip_suffix(']')?;
    let from = Rgb::parse_hex(from_hex)?;
    let to = Rgb::parse_hex(to_hex)?;
    Some(GradientPreview { from, to })
}

pub fn is_custom_gradient(theme_gradient: Option<&str>) -> bool {
    let Some(raw) = theme_gradient else {
        return false;
    };
    let trimmed = raw.trim();
    let known = theme_options()
        .iter()
        .any(|option| option.gradient_class == trimmed);
    !known && parse_custom_gradient(trimmed).is_some()
}

/// Migrates legacy gradients, then falls back to the default for anything the
/// picker would not accept. Mirrors `normalizeThemeGradient`.
pub fn normalize_theme_gradient(theme_gradient: Option<&str>) -> String {
    let Some(raw) = theme_gradient else {
        return DEFAULT_THEME_GRADIENT.to_string();
    };
    let trimmed = raw.trim();
    if let Some((_, migrated)) = LEGACY_THEME_GRADIENTS.iter().find(|(old, _)| *old == trimmed) {
        return (*migrated).to_string();
    }
    let known = theme_options()
        .iter()
        .any(|option| option.gradient_class == trimmed);
    if known || parse_custom_gradient(trimmed).is_some() {
        return trimmed.to_string();
    }
    DEFAULT_THEME_GRADIENT.to_string()
}

fn rgb_to_hsl(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let rn = r / 255.0;
    let gn = g / 255.0;
    let bn = b / 255.0;
    let max = rn.max(gn).max(bn);
    let min = rn.min(gn).min(bn);
    let l = (max + min) / 2.0;
    let delta = max - min;
    if delta == 0.0 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        delta / (2.0 - max - min)
    } else {
        delta / (max + min)
    };
    let h = if max == rn {
        ((gn - bn) / delta) % 6.0
    } else if max == gn {
        (bn - rn) / delta + 2.0
    } else {
        (rn - gn) / delta + 4.0
    };
    ((h * 60.0 + 360.0) % 360.0, s, l)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> Rgb {
    let hue = ((h % 360.0) + 360.0) % 360.0;
    let saturation = s.clamp(0.0, 1.0);
    let lightness = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let x = c * (1.0 - ((hue / 60.0) % 2.0 - 1.0).abs());
    let m = lightness - c / 2.0;
    let (r1, g1, b1) = if hue < 60.0 {
        (c, x, 0.0)
    } else if hue < 120.0 {
        (x, c, 0.0)
    } else if hue < 180.0 {
        (0.0, c, x)
    } else if hue < 240.0 {
        (0.0, x, c)
    } else if hue < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    Rgb {
        r: clamp_byte((r1 + m) * 255.0),
        g: clamp_byte((g1 + m) * 255.0),
        b: clamp_byte((b1 + m) * 255.0),
    }
}

fn clamp_byte(value: f64) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

pub fn get_contrast_ratio(foreground: Rgb, background: Rgb) -> f64 {
    let first = foreground.relative_luminance();
    let second = background.relative_luminance();
    let (lighter, darker) = if first >= second {
        (first, second)
    } else {
        (second, first)
    };
    (lighter + 0.05) / (darker + 0.05)
}

/// Categorical chart palette derived from the accent, exactly as
/// `buildSeriesPalette` does (neutral themes get a muted hue spread).
pub fn build_series_palette(accent: Rgb, mode: ThemeMode) -> [Rgb; 6] {
    let (h, s, l) = accent.hsl();
    let dark = mode.is_dark();
    let lightness = if dark {
        l.clamp(0.6, 0.82)
    } else {
        l.clamp(0.34, 0.58)
    };
    let delta = if dark { 1.0 } else { -1.0 };
    if s < 0.14 {
        let neutral_hues = [212.0_f64, 24.0, 148.0, 268.0, 42.0, 190.0];
        let saturation = if dark { 0.2 } else { 0.3 };
        let mut out = [Rgb::new(0, 0, 0); 6];
        for (index, hue) in neutral_hues.iter().enumerate() {
            out[index] =
                hsl_to_rgb(*hue, saturation, lightness + delta * (index as f64 % 3.0) * 0.07);
        }
        return out;
    }
    [
        hsl_to_rgb(h, s.min(1.0), lightness),
        hsl_to_rgb(h + 28.0, (s * 0.92).min(1.0), lightness + delta * 0.09),
        hsl_to_rgb(h - 26.0, (s * 0.94).min(1.0), lightness - delta * 0.08),
        hsl_to_rgb(h + 52.0, (s * 0.68).min(1.0), lightness + delta * 0.15),
        hsl_to_rgb(h - 48.0, (s * 0.72).min(1.0), lightness + delta * 0.16),
        hsl_to_rgb(h + 12.0, (s * 0.52).min(1.0), lightness - delta * 0.14),
    ]
}

fn mode_from_colors(from: Rgb, to: Rgb) -> ThemeMode {
    if (from.average_luma() + to.average_luma()) / 2.0 >= 0.5 {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    }
}

fn derive_accent_color(from: Rgb, to: Rgb) -> Rgb {
    let mid = (
        (from.r as f64 + to.r as f64) / 2.0,
        (from.g as f64 + to.g as f64) / 2.0,
        (from.b as f64 + to.b as f64) / 2.0,
    );
    let luma = 0.299 * mid.0 + 0.587 * mid.1 + 0.114 * mid.2;
    let max = mid.0.max(mid.1).max(mid.2);
    if luma < 90.0 && max > 0.0 {
        let scale = 255.0 / max;
        return Rgb {
            r: clamp_byte(mid.0 * scale),
            g: clamp_byte(mid.1 * scale),
            b: clamp_byte(mid.2 * scale),
        };
    }
    Rgb {
        r: clamp_byte(mid.0),
        g: clamp_byte(mid.1),
        b: clamp_byte(mid.2),
    }
}

fn ensure_accent_contrast(accent: Rgb, surface: Rgb, mode: ThemeMode) -> Rgb {
    if get_contrast_ratio(accent, surface) >= 4.5 {
        return accent;
    }
    let target = if mode.is_dark() {
        Rgb::new(255, 255, 255)
    } else {
        Rgb::new(0, 0, 0)
    };
    for step in 1..=20 {
        let amount = step as f64 / 20.0;
        let candidate = Rgb {
            r: clamp_byte(accent.r as f64 + (target.r as f64 - accent.r as f64) * amount),
            g: clamp_byte(accent.g as f64 + (target.g as f64 - accent.g as f64) * amount),
            b: clamp_byte(accent.b as f64 + (target.b as f64 - accent.b as f64) * amount),
        };
        if get_contrast_ratio(candidate, surface) >= 4.5 {
            return candidate;
        }
    }
    target
}

/// Derives a full palette from a user-picked gradient, matching
/// `buildPaletteFromGradient`.
pub fn build_palette_from_gradient(from: Rgb, to: Rgb) -> ThemePalette {
    let mode = mode_from_colors(from, to);
    let lighter_surface = if from.average_luma() >= to.average_luma() {
        from
    } else {
        to
    };
    let derived = derive_accent_color(from, to);
    let accent = if mode.is_dark() {
        derived
    } else {
        ensure_accent_contrast(derived, lighter_surface, mode)
    };
    let dark = mode.is_dark();
    let rgba = |alpha: u8| Rgba::new(accent.r, accent.g, accent.b, alpha);
    ThemePalette {
        accent,
        accent_soft: rgba(if dark { 41 } else { 26 }),
        accent_strong: rgba(if dark { 92 } else { 66 }),
        on_accent: if dark {
            Rgb::new(0x11, 0x11, 0x11)
        } else {
            Rgb::new(0xFF, 0xFF, 0xFF)
        },
        user_text: if dark {
            Rgb::new(0xF4, 0xF4, 0xF2)
        } else {
            Rgb::new(0x1C, 0x1C, 0x1A)
        },
        user_bg: if dark {
            rgba(18)
        } else {
            Rgba::new(0, 0, 0, 11)
        },
        user_border: if dark {
            Rgba::new(255, 255, 255, 26)
        } else {
            Rgba::new(0, 0, 0, 19)
        },
        assistant_text: if dark {
            Rgb::new(0xF1, 0xF1, 0xEF)
        } else {
            Rgb::new(0x26, 0x26, 0x24)
        },
        assistant_bg: if dark {
            Rgba::new(255, 255, 255, 9)
        } else {
            Rgba::new(255, 255, 255, 140)
        },
        assistant_border: if dark {
            Rgba::new(255, 255, 255, 20)
        } else {
            Rgba::new(0, 0, 0, 15)
        },
        scrollbar_thumb: if dark {
            Rgba::new(255, 255, 255, 41)
        } else {
            Rgba::new(0, 0, 0, 41)
        },
        scrollbar_thumb_hover: if dark {
            Rgba::new(255, 255, 255, 66)
        } else {
            Rgba::new(0, 0, 0, 66)
        },
        meta_text: if dark {
            Rgb::new(0x9A, 0x9A, 0x98)
        } else {
            Rgb::new(0x6B, 0x6B, 0x68)
        },
        gamification: build_gamification(mode, accent),
    }
}

pub fn get_theme_option(theme_gradient: Option<&str>) -> &'static ThemeOption {
    let normalized = normalize_theme_gradient(theme_gradient);
    if let Some(found) = theme_options()
        .iter()
        .find(|option| option.gradient_class == normalized)
    {
        return found;
    }
    &theme_options()[0]
}

pub fn get_theme_palette(theme_gradient: Option<&str>) -> ThemePalette {
    let normalized = normalize_theme_gradient(theme_gradient);
    if let Some(found) = theme_options()
        .iter()
        .find(|option| option.gradient_class == normalized)
    {
        return found.palette;
    }
    if let Some(colors) = parse_custom_gradient(&normalized) {
        return build_palette_from_gradient(colors.from, colors.to);
    }
    theme_options()[0].palette
}

pub fn get_theme_mode(theme_gradient: Option<&str>) -> ThemeMode {
    let normalized = normalize_theme_gradient(theme_gradient);
    if let Some(found) = theme_options()
        .iter()
        .find(|option| option.gradient_class == normalized)
    {
        return found.mode;
    }
    if let Some(colors) = parse_custom_gradient(&normalized) {
        return mode_from_colors(colors.from, colors.to);
    }
    theme_options()[0].mode
}

pub fn get_theme_neutral_tint(theme_gradient: Option<&str>) -> NeutralTint {
    let normalized = normalize_theme_gradient(theme_gradient);
    if let Some(found) = theme_options()
        .iter()
        .find(|option| option.gradient_class == normalized)
    {
        return found.neutral_tint;
    }
    if let Some(colors) = parse_custom_gradient(&normalized) {
        return NeutralTint {
            hex: derive_accent_color(colors.from, colors.to),
            strength: if get_theme_mode(Some(&normalized)).is_dark() {
                0.04
            } else {
                0.035
            },
        };
    }
    theme_options()[0].neutral_tint
}

/// Eleven neutral shades keyed by Tailwind name (`"50"` … `"950"`).
pub fn build_neutral_scale(mode: ThemeMode, tint: NeutralTint) -> Vec<(u16, Rgb)> {
    let ramp = if mode.is_dark() {
        DARK_NEUTRAL_RAMP
    } else {
        LIGHT_NEUTRAL_RAMP
    };
    NEUTRAL_SHADES
        .iter()
        .enumerate()
        .map(|(index, shade)| {
            let base = Rgb {
                r: ((ramp[index] >> 16) & 0xff) as u8,
                g: ((ramp[index] >> 8) & 0xff) as u8,
                b: (ramp[index] & 0xff) as u8,
            };
            (*shade, base.blend(tint.hex, tint.strength))
        })
        .collect()
}

/// The complete CSS-variable set the Electron app installs on `:root`.
/// Returned in a `BTreeMap` so tests and the UI both get deterministic order.
pub fn get_theme_css_vars(theme_gradient: Option<&str>) -> BTreeMap<String, String> {
    let normalized = normalize_theme_gradient(theme_gradient);
    let palette = get_theme_palette(Some(&normalized));
    let mode = get_theme_mode(Some(&normalized));
    let neutral = build_neutral_scale(mode, get_theme_neutral_tint(Some(&normalized)));

    let mut vars = BTreeMap::new();
    vars.insert("--chat-accent".into(), palette.accent.to_hex());
    vars.insert("--chat-accent-soft".into(), palette.accent_soft.to_css());
    vars.insert("--chat-accent-strong".into(), palette.accent_strong.to_css());
    vars.insert("--chat-on-accent".into(), palette.on_accent.to_hex());
    vars.insert("--chat-user-text".into(), palette.user_text.to_hex());
    vars.insert("--chat-user-bg".into(), palette.user_bg.to_css());
    vars.insert("--chat-user-border".into(), palette.user_border.to_css());
    vars.insert(
        "--chat-assistant-text".into(),
        palette.assistant_text.to_hex(),
    );
    vars.insert(
        "--chat-assistant-bg".into(),
        palette.assistant_bg.to_css(),
    );
    vars.insert(
        "--chat-assistant-border".into(),
        palette.assistant_border.to_css(),
    );
    vars.insert(
        "--chat-scroll-thumb".into(),
        palette.scrollbar_thumb.to_css(),
    );
    vars.insert(
        "--chat-scroll-thumb-hover".into(),
        palette.scrollbar_thumb_hover.to_css(),
    );
    vars.insert("--chat-meta-text".into(), palette.meta_text.to_hex());

    for (shade, color) in neutral {
        vars.insert(format!("--n-{shade}"), color.to_triplet());
    }

    for (index, color) in build_series_palette(palette.accent, mode)
        .iter()
        .enumerate()
    {
        vars.insert(format!("--ui-series-{}", index + 1), color.to_hex());
    }

    vars.insert(
        "--ui-grid".into(),
        if mode.is_dark() {
            "rgba(255, 255, 255, 0.08)".into()
        } else {
            "rgba(0, 0, 0, 0.08)".into()
        },
    );
    vars.insert("--ui-axis".into(), palette.meta_text.to_hex());
    vars.insert(
        "--ui-surface".into(),
        if mode.is_dark() { "#1B1C1F" } else { "#FFFFFF" }.into(),
    );
    vars.insert(
        "--ui-surface-strong".into(),
        if mode.is_dark() { "#232428" } else { "#F4F4F2" }.into(),
    );
    vars.insert(
        "--ui-positive".into(),
        if mode.is_dark() { "#7FB08C" } else { "#2F7D4F" }.into(),
    );
    vars.insert(
        "--ui-negative".into(),
        if mode.is_dark() { "#D08A7D" } else { "#A63D52" }.into(),
    );

    for (key, value) in [
        ("--ui-space-2xs", "2px"),
        ("--ui-space-xs", "4px"),
        ("--ui-space-sm", "8px"),
        ("--ui-space-md", "12px"),
        ("--ui-space-lg", "16px"),
        ("--ui-space-xl", "24px"),
        ("--ui-radius-sm", "6px"),
        ("--ui-radius-md", "10px"),
        ("--ui-radius-lg", "14px"),
        ("--ui-radius-pill", "999px"),
        ("--ui-font-size-xs", "10.5px"),
        ("--ui-font-size-sm", "11.5px"),
        ("--ui-font-size-md", "13px"),
        ("--ui-font-size-lg", "15px"),
        ("--ui-weight-regular", "400"),
        ("--ui-weight-medium", "500"),
        ("--ui-weight-semibold", "600"),
        ("--ui-leading-tight", "1.25"),
        ("--ui-leading-normal", "1.5"),
    ] {
        vars.insert(key.into(), value.into());
    }

    vars
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ships_eight_presets_in_picker_order() {
        let options = theme_options();
        assert_eq!(options.len(), 8);
        let ids: Vec<_> = options.iter().map(|option| option.id).collect();
        assert_eq!(
            ids,
            vec![
                "dark-graphite",
                "dark-slate",
                "dark-clay",
                "dark-moss",
                "light-porcelain",
                "light-mist",
                "light-linen",
                "light-sage",
            ]
        );
    }

    #[test]
    fn default_gradient_is_graphite() {
        assert_eq!(normalize_theme_gradient(None), DEFAULT_THEME_GRADIENT);
        assert_eq!(get_theme_mode(None), ThemeMode::Dark);
        assert_eq!(get_theme_palette(None).accent, Rgb::new(0xE6, 0xE6, 0xE3));
    }

    #[test]
    fn legacy_gradients_migrate() {
        assert_eq!(
            normalize_theme_gradient(Some("from-neutral-900 to-[#18332e]")),
            "from-[#1B211C] to-[#161A17]"
        );
        assert_eq!(get_theme_mode(Some("from-[#fdfdfd] to-[#badaff]")), ThemeMode::Light);
    }

    #[test]
    fn unknown_gradients_fall_back_to_default() {
        assert_eq!(
            normalize_theme_gradient(Some("from-red-500 to-blue-500")),
            DEFAULT_THEME_GRADIENT
        );
    }

    #[test]
    fn custom_gradients_are_preserved_and_parsed() {
        let gradient = "from-[#101820] to-[#0a0d12]";
        assert!(is_custom_gradient(Some(gradient)));
        assert_eq!(normalize_theme_gradient(Some(gradient)), gradient);
        let parsed = parse_custom_gradient(gradient).expect("valid gradient");
        assert_eq!(parsed.from, Rgb::new(0x10, 0x18, 0x20));
        assert_eq!(parsed.to, Rgb::new(0x0A, 0x0D, 0x12));
        assert_eq!(get_theme_mode(Some(gradient)), ThemeMode::Dark);
        // Custom dark palettes keep a readable accent.
        assert!(get_contrast_ratio(
            get_theme_palette(Some(gradient)).accent,
            Rgb::new(0x10, 0x18, 0x20)
        ) > 1.5);
    }

    #[test]
    fn light_custom_gradient_enforces_contrast() {
        let gradient = "from-[#F5F5F5] to-[#E8E8E8]";
        let palette = get_theme_palette(Some(gradient));
        assert!(get_contrast_ratio(palette.accent, Rgb::new(0xF5, 0xF5, 0xF5)) >= 4.5);
    }

    #[test]
    fn neutral_scales_are_tinted_and_reversed_per_mode() {
        let dark = build_neutral_scale(ThemeMode::Dark, get_theme_neutral_tint(None));
        let light = build_neutral_scale(ThemeMode::Light, get_theme_neutral_tint(None));
        assert_eq!(dark.len(), 11);
        assert_eq!(dark[0].0, 50);
        assert_eq!(dark[0].1, Rgb::new(0xFA, 0xFA, 0xFA));
        assert_eq!(dark[10].1, Rgb::new(0x0A, 0x0A, 0x0A));
        // Light mode reverses the ramp so 50 is the strongest ink.
        assert_eq!(light[0].1, Rgb::new(0x0A, 0x0A, 0x0A));
        assert_eq!(light[10].1, Rgb::new(0xFA, 0xFA, 0xFA));
    }

    #[test]
    fn neutral_tint_is_applied_to_mid_shades() {
        let tint = NeutralTint {
            hex: Rgb::new(0x4A, 0x7F, 0xB5),
            strength: 0.04,
        };
        let scale = build_neutral_scale(ThemeMode::Dark, tint);
        let mid = scale.iter().find(|(shade, _)| *shade == 500).unwrap().1;
        // #737373 blended 4% toward #4A7FB5 => a slightly cooler grey.
        assert!(mid.b > mid.r);
        assert!(mid.b - mid.r <= 6);
    }

    #[test]
    fn series_palette_has_six_distinct_colours() {
        for option in theme_options() {
            let series = build_series_palette(option.palette.accent, option.mode);
            for window in series.windows(2) {
                assert_ne!(window[0], window[1]);
            }
        }
        let neutral = build_series_palette(Rgb::new(0xE6, 0xE6, 0xE3), ThemeMode::Dark);
        assert_ne!(neutral[0], neutral[1]);
    }

    #[test]
    fn css_vars_cover_the_full_contract() {
        let vars = get_theme_css_vars(Some("from-[#1A1F25] to-[#15181C]"));
        assert_eq!(vars["--chat-accent"], "#83a9dc");
        assert_eq!(vars["--chat-on-accent"], "#0b1118");
        assert_eq!(vars["--chat-meta-text"], "#98a2ac");
        assert_eq!(vars["--ui-surface"], "#1B1C1F");
        assert_eq!(vars["--ui-radius-lg"], "14px");
        for index in 1..=6 {
            assert!(vars.contains_key(&format!("--ui-series-{index}")));
        }
        for shade in NEUTRAL_SHADES {
            assert!(vars.contains_key(&format!("--n-{shade}")));
        }
        assert_eq!(vars.len(), 13 + 11 + 6 + 6 + 19);
    }

    #[test]
    fn contrast_ratio_matches_wcag_reference() {
        let white = Rgb::new(255, 255, 255);
        let black = Rgb::new(0, 0, 0);
        assert!((get_contrast_ratio(black, white) - 21.0).abs() < 0.001);
        assert!((get_contrast_ratio(white, white) - 1.0).abs() < 0.001);
    }

    #[test]
    fn rgba_round_trips_css() {
        let color = Rgba::parse_css("rgba(131, 169, 220, 0.14)").unwrap();
        assert_eq!(color.rgb, Rgb::new(131, 169, 220));
        assert_eq!(color.a, 36);
        assert_eq!(color.to_slint_hex(), "#2483a9dc");
    }

    #[test]
    fn short_hex_expands() {
        assert_eq!(Rgb::parse_hex("#abc"), Some(Rgb::new(0xAA, 0xBB, 0xCC)));
        assert_eq!(Rgb::parse_hex("abc"), Some(Rgb::new(0xAA, 0xBB, 0xCC)));
        assert_eq!(Rgb::parse_hex("#abcd"), None);
    }
}
