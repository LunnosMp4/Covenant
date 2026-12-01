//! System font discovery and egui font installation.
//!
//! The Electron app relies on CSS stacks (`system-ui`, Segoe UI, Inter, …) and
//! on the user's terminal font. egui ships only Ubuntu-Light/Hack, so we
//! enumerate the OS with `fontdb` once at startup, pick the closest family for
//! the UI and mono/terminal stacks, and install the actual font bytes into
//! [`egui::FontDefinitions`] ahead of egui's built-ins.
//!
//! No font is fatal: every failure path falls back to egui's embedded fonts,
//! which keeps the window rendered (in a different typeface) instead of
//! panicking. Fractional sizes (10.5, 11.5, 12.5, 13 …) are preserved because
//! egui lays text out in points, not integer pixels.

use std::collections::BTreeSet;
use std::sync::Arc;

use egui::{FontData, FontDefinitions, FontFamily, FontId, TextStyle};

/// `--ui-font` stack (audit §2), most desirable first.
pub const UI_STACK: &[&str] = &[
    "Inter",
    "SF Pro Text",
    "Segoe UI",
    "Roboto",
    "Helvetica Neue",
    "Noto Sans",
    "DejaVu Sans",
];

/// Shared code/terminal stack, after the user's terminal family.
pub const MONO_STACK: &[&str] = &[
    "Cascadia Mono",
    "JetBrains Mono",
    "Fira Code",
    "SF Mono",
    "Menlo",
    "DejaVu Sans Mono",
];

/// egui's embedded proportional face (always present with `default_fonts`).
pub const FALLBACK_UI: &str = "Ubuntu-Light";
/// egui's embedded monospace face.
pub const FALLBACK_MONO: &str = "Hack";

/// Resolved font families plus the base body size.
#[derive(Clone, Debug, PartialEq)]
pub struct Fonts {
    /// Family actually used for `FontFamily::Proportional`.
    pub ui: String,
    /// Family actually used for `FontFamily::Monospace`.
    pub mono: String,
    /// Family used by the terminal surface (named family fallback chain).
    pub terminal: String,
    /// Base body size in points (14 px settings body, chat uses 13).
    pub base_size: f32,
}

impl Default for Fonts {
    fn default() -> Self {
        Self {
            ui: FALLBACK_UI.to_owned(),
            mono: FALLBACK_MONO.to_owned(),
            terminal: FALLBACK_MONO.to_owned(),
            base_size: 14.0,
        }
    }
}

impl Fonts {
    /// `FontId` for terminal/xterm text (13/1.2 in the audit).
    pub fn terminal_font(&self, size: f32) -> FontId {
        FontId::new(size, terminal_family())
    }

    /// `FontId` for code blocks (12 px mono).
    pub fn mono_font(&self, size: f32) -> FontId {
        FontId::new(size, FontFamily::Monospace)
    }
}

/// Named egui family reserved for the terminal glyph grid.
pub fn terminal_family() -> FontFamily {
    FontFamily::Name(Arc::from("covenant-terminal"))
}

/// Case/space-insensitive family key (`SF Pro Text` == `sfprotext`).
pub fn normalize_family(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_alphanumeric() {
            out.extend(ch.to_lowercase());
        }
    }
    out
}

/// Picks the first available family from a CSS stack.
///
/// Matching is case/space insensitive; when no exact name exists we accept a
/// prefix match (`Inter` → `Inter Display`) before giving up. Pure, so it is
/// unit-tested without a display.
pub fn pick_family(preferences: &[&str], available: &[String]) -> Option<String> {
    for preference in preferences {
        let wanted = normalize_family(preference);
        if wanted.is_empty() {
            continue;
        }
        if let Some(found) = available
            .iter()
            .find(|candidate| normalize_family(candidate) == wanted)
        {
            return Some(found.clone());
        }
        if wanted.len() >= 3 {
            if let Some(found) = available
                .iter()
                .find(|candidate| normalize_family(candidate).starts_with(&wanted))
            {
                return Some(found.clone());
            }
        }
    }
    None
}

/// Builds the preference list for mono text, user's terminal family first.
pub fn mono_preferences(terminal_family: Option<&str>) -> Vec<&str> {
    let mut preferences = Vec::with_capacity(MONO_STACK.len() + 1);
    if let Some(family) = terminal_family {
        if !family.trim().is_empty() {
            preferences.push(family);
        }
    }
    preferences.extend_from_slice(MONO_STACK);
    preferences
}

fn available_families(db: &fontdb::Database) -> Vec<String> {
    // BTreeSet keeps the result deterministic (important for tests and for
    // choosing the same fallback on every launch).
    let mut names = BTreeSet::new();
    for face in db.faces() {
        if face.style != fontdb::Style::Normal {
            continue;
        }
        if let Some((name, _)) = face.families.first() {
            if !name.is_empty() {
                names.insert(name.clone());
            }
        }
    }
    names.into_iter().collect()
}

fn load_face_bytes(db: &fontdb::Database, family: &str) -> Option<(Vec<u8>, u32)> {
    let query = fontdb::Query {
        families: &[fontdb::Family::Name(family)],
        weight: fontdb::Weight::NORMAL,
        stretch: fontdb::Stretch::Normal,
        style: fontdb::Style::Normal,
    };
    let id = db.query(&query)?;
    db.with_face_data(id, |data, face_index| (data.to_vec(), face_index))
}

fn insert_font(definitions: &mut FontDefinitions, key: &str, bytes: Vec<u8>, index: u32) {
    let mut data = FontData::from_owned(bytes);
    data.index = index;
    definitions
        .font_data
        .insert(key.to_owned(), Arc::new(data));
}

fn prepend(definitions: &mut FontDefinitions, family: FontFamily, key: &str) {
    let list = definitions.families.entry(family).or_default();
    list.retain(|existing| existing.as_str() != key);
    list.insert(0, key.to_owned());
}

/// Installs the best system fonts into `ctx`, using the default terminal
/// family. Returns what was selected; safe to call before the first frame.
pub fn install(ctx: &egui::Context) -> Fonts {
    install_with(ctx, None)
}

/// Installs system fonts, preferring `terminal_family` for mono/terminal text.
pub fn install_with(ctx: &egui::Context, terminal_preference: Option<&str>) -> Fonts {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let available = available_families(&db);

    let ui_choice = pick_family(UI_STACK, &available);
    let mono_choice = pick_family(&mono_preferences(terminal_preference), &available);

    let mut fonts = Fonts::default();
    let mut mono_installed = false;

    let mut definitions = FontDefinitions::default();
    if let Some(family) = ui_choice.clone() {
        if let Some((bytes, index)) = load_face_bytes(&db, &family) {
            insert_font(&mut definitions, "covenant-ui", bytes, index);
            prepend(&mut definitions, FontFamily::Proportional, "covenant-ui");
            fonts.ui = family;
        }
    }
    if let Some(family) = mono_choice.clone() {
        if let Some((bytes, index)) = load_face_bytes(&db, &family) {
            insert_font(&mut definitions, "covenant-mono", bytes, index);
            prepend(&mut definitions, FontFamily::Monospace, "covenant-mono");
            fonts.mono = family.clone();
            fonts.terminal = family;
            mono_installed = true;
        }
    }

    // Dedicated terminal family so callers can pick the terminal face without
    // changing code-block rendering. It keeps the mono chain as fallback.
    let mono_chain = definitions
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();
    let mut terminal_chain = Vec::with_capacity(mono_chain.len() + 1);
    if mono_installed {
        terminal_chain.push("covenant-mono".to_owned());
    }
    for family in mono_chain {
        if !terminal_chain.contains(&family) {
            terminal_chain.push(family);
        }
    }
    definitions
        .families
        .insert(terminal_family(), terminal_chain);

    ctx.set_fonts(definitions);

    // Fractional point sizes from the audit: 10.5 captions, 11.5 surfaces,
    // 13 chat, 12 code. egui accepts f32 sizes, so no rounding here on purpose.
    ctx.all_styles_mut(|style| {
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(10.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Body,
            FontId::new(13.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(13.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(12.0, FontFamily::Monospace),
        );
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(16.0, FontFamily::Proportional),
        );
    });

    fonts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn picks_the_first_available_stack_entry() {
        let available = owned(&["DejaVu Sans", "Segoe UI", "Roboto Mono"]);
        assert_eq!(
            pick_family(UI_STACK, &available).as_deref(),
            Some("Segoe UI")
        );
        let available = owned(&["DejaVu Sans"]);
        assert_eq!(
            pick_family(UI_STACK, &available).as_deref(),
            Some("DejaVu Sans")
        );
    }

    #[test]
    fn matching_ignores_case_spaces_and_hyphens() {
        let available = owned(&["inter display", "segoe-ui", "FIRA CODE"]);
        assert_eq!(
            pick_family(&["Inter", "Segoe UI"], &available).as_deref(),
            Some("inter display")
        );
        assert_eq!(
            pick_family(&["Segoe UI"], &available).as_deref(),
            Some("segoe-ui")
        );
        assert_eq!(
            pick_family(&["Fira Code"], &available).as_deref(),
            Some("FIRA CODE")
        );
    }

    #[test]
    fn missing_fonts_return_none_without_panicking() {
        let available = owned(&["Comic Sans MS"]);
        assert_eq!(pick_family(UI_STACK, &available), None);
        assert_eq!(pick_family(MONO_STACK, &[]), None);
        assert_eq!(pick_family(&[], &available), None);
        assert_eq!(pick_family(&["   "], &available), None);
    }

    #[test]
    fn terminal_family_comes_before_the_mono_stack() {
        let preferences = mono_preferences(Some("Iosevka Term"));
        assert_eq!(preferences.first().copied(), Some("Iosevka Term"));
        assert_eq!(preferences.get(1).copied(), Some("Cascadia Mono"));
        let available = owned(&["Iosevka Term", "DejaVu Sans Mono"]);
        assert_eq!(
            pick_family(&preferences, &available).as_deref(),
            Some("Iosevka Term")
        );
        // Empty terminal values fall back to the shared stack.
        let preferences = mono_preferences(Some("  "));
        assert_eq!(preferences.first().copied(), Some("Cascadia Mono"));
    }

    #[test]
    fn stacks_cover_the_audit_contract() {
        for family in [
            "Inter",
            "SF Pro Text",
            "Segoe UI",
            "Roboto",
            "Helvetica Neue",
            "Noto Sans",
            "DejaVu Sans",
        ] {
            assert!(UI_STACK.contains(&family), "missing UI family {family}");
        }
        for family in [
            "Cascadia Mono",
            "JetBrains Mono",
            "Fira Code",
            "SF Mono",
            "Menlo",
            "DejaVu Sans Mono",
        ] {
            assert!(MONO_STACK.contains(&family), "missing mono family {family}");
        }
        assert_eq!(normalize_family("SF Pro Text"), "sfprotext");
        assert_eq!(normalize_family("SFMono-Regular"), "sfmonoregular");
        let fonts = Fonts::default();
        assert_eq!(fonts.base_size, 14.0);
        assert_eq!(fonts.terminal_font(13.0).size, 13.0);
    }
}
