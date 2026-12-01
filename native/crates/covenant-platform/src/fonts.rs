//! System font enumeration and the terminal-font fallback chain.
//!
//! Ported from `src/main/fontManager.ts` (`docs/rust-port/01-main-ipc-audit.md`
//! §1.2, `get-terminal-fonts`). Electron shells out to PowerShell / osascript /
//! `fc-list`; the native port uses [`fontdb`], which reads the same system font
//! directories in-process and works without a display server.
//!
//! The settings UI stores a **single** family (see
//! `covenant_core::config::extract_terminal_font_family`), so the helpers below
//! separate the user's CSS stack from the concrete installed family used by the
//! renderer.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use covenant_core::config::DEFAULT_TERMINAL_FONT;

/// Primary family from a CSS stack, with quotes stripped.
fn extract_terminal_font_family(stack: &str) -> String {
    stack
        .split(',')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches(|ch| ch == '\'' || ch == '"')
        .trim()
        .to_string()
}

/// Fonts offered when enumeration finds no terminal-suitable family.
pub const FALLBACK_TERMINAL_FONTS: [&str; 7] = [
    "Cascadia Mono",
    "Consolas",
    "Courier New",
    "Lucida Console",
    "Menlo",
    "Monaco",
    "DejaVu Sans Mono",
];

/// Generic CSS families that are not real installed fonts.
pub const GENERIC_FAMILIES: [&str; 6] = [
    "monospace",
    "sans-serif",
    "serif",
    "cursive",
    "fantasy",
    "system-ui",
];

static TERMINAL_FONT_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"\bmono\b",
        r"\bcode\b",
        r"\bconsole\b",
        r"\bcascadia\b",
        r"\bcaskaydia\b",
        r"\bconsolas\b",
        r"\bcourier new\b",
        r"\blucida console\b",
        r"\bsegoe ui mono\b",
        r"\bmeslo\b",
        r"\bhack\b",
        r"\bjetbrains\b",
        r"\bfira code\b",
        r"\bsource code\b",
        r"\bibm plex mono\b",
        r"\bubuntu mono\b",
        r"\binconsolata\b",
        r"\banonymous pro\b",
        r"\bvictor mono\b",
        r"\biosevka\b",
        r"\bmonoid\b",
        r"\brecursive mono\b",
        r"\broboto mono\b",
        r"\bnoto sans mono\b",
        r"\bdroid sans mono\b",
        r"\bdeja vu sans mono\b",
        r"\bliberation mono\b",
        r"\bshare tech mono\b",
        r"\boperator mono\b",
        r"\bpragmata\b",
        r"\bcommit mono\b",
        r"\bsauce code\b",
        r"\bremix mono\b",
        r"\bspacemono\b",
        r"\berkeley mono\b",
        r"\boffice code\b",
        r"\btamzen\b",
        r"\bgohu\b",
        r"\bm\+ ?1m\b",
        r"\bnerd font\b",
        r"\bmenlo\b",
        r"\bmonaco\b",
    ]
    .iter()
    .filter_map(|source| Regex::new(source).ok())
    .collect()
});

/// `normalizeFontName`: `CamelCase` → `Camel Case`, `_`/`-` → spaces,
/// collapsed whitespace. Quotes are removed by [`font_stack_families`].
pub fn normalize_font_name(font_name: &str) -> String {
    // Port of `normalizeFontName`: split camel case and unify `_`/`-` runs.
    let mut split = String::with_capacity(font_name.len() + 4);
    let mut previous: Option<char> = None;
    for character in font_name.trim().chars() {
        if let Some(previous) = previous {
            if previous.is_ascii_lowercase() && character.is_ascii_uppercase() {
                split.push(' ');
            }
        }
        split.push(character);
        previous = Some(character);
    }
    let unified: String = split
        .chars()
        .map(|character| {
            if character == '_' || character == '-' {
                ' '
            } else {
                character
            }
        })
        .collect();
    unified.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// CSS family names are kept as written: only surrounding whitespace and runs
/// of spaces are normalised. `JetBrains Mono` must not become `Jet Brains Mono`.
fn clean_font_family(font_name: &str) -> String {
    font_name
        .trim()
        .trim_matches(|character| character == '\'' || character == '"')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// `isTerminalFont`: only families that look monospaced / code-oriented.
pub fn is_terminal_font(font_name: &str) -> bool {
    let normalized = normalize_font_name(font_name).to_lowercase();
    TERMINAL_FONT_PATTERNS
        .iter()
        .any(|pattern| pattern.is_match(&normalized))
}

/// `toFontList`: one normalized family per line, blanks dropped.
pub fn font_list_from_lines(output: &str) -> Vec<String> {
    output
        .lines()
        .map(normalize_font_name)
        .filter(|name| !name.is_empty())
        .collect()
}

fn sort_and_dedupe(mut fonts: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    fonts.retain(|font| {
        let key = font.to_lowercase();
        !key.is_empty() && seen.insert(key)
    });
    fonts.sort_by(|left, right| {
        left.to_lowercase()
            .cmp(&right.to_lowercase())
            .then_with(|| left.cmp(right))
    });
    fonts
}

/// Every family exposed by a font database, normalized and sorted.
pub fn font_families_from_db(database: &fontdb::Database) -> Vec<String> {
    let mut families = Vec::new();
    for face in database.faces() {
        for (family, _language) in &face.families {
            families.push(normalize_font_name(family));
        }
    }
    sort_and_dedupe(families)
}

/// Enumerates the host's installed font families.
///
/// Best effort: a machine with no readable font directories returns an empty
/// list instead of failing, and callers fall back to
/// [`FALLBACK_TERMINAL_FONTS`].
pub fn system_font_families() -> Vec<String> {
    let mut database = fontdb::Database::new();
    database.load_system_fonts();
    font_families_from_db(&database)
}

/// Terminal-suitable subset, or the documented fallback list when empty.
pub fn terminal_fonts_from(families: &[String]) -> Vec<String> {
    let suitable: Vec<String> = families
        .iter()
        .map(|family| clean_font_family(family))
        .filter(|family| is_terminal_font(family))
        .collect();
    let suitable = sort_and_dedupe(suitable);
    if suitable.is_empty() {
        return sort_and_dedupe(
            FALLBACK_TERMINAL_FONTS
                .iter()
                .map(|font| (*font).to_string())
                .collect(),
        );
    }
    suitable
}

/// True when `family` is installed (case-insensitive, normalized).
pub fn validate_font_family(families: &[String], family: &str) -> bool {
    let wanted = normalize_font_name(family).to_lowercase();
    !wanted.is_empty()
        && families
            .iter()
            .any(|candidate| normalize_font_name(candidate).to_lowercase() == wanted)
}

fn installed_name<'a>(families: &'a [String], family: &str) -> Option<&'a str> {
    let wanted = normalize_font_name(family).to_lowercase();
    families
        .iter()
        .find(|candidate| normalize_font_name(candidate).to_lowercase() == wanted)
        .map(String::as_str)
}

/// CSS font stack → concrete families (quotes stripped, generics removed).
pub fn font_stack_families(stack: &str) -> Vec<String> {
    let mut families = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for character in stack.chars() {
        match quote {
            Some(active) if character == active => quote = None,
            Some(_) => current.push(character),
            None if character == '\'' || character == '"' => quote = Some(character),
            None if character == ',' => {
                let family = clean_font_family(&current);
                if !family.is_empty() {
                    families.push(family);
                }
                current.clear();
            }
            None => current.push(character),
        }
    }
    let family = clean_font_family(&current);
    if !family.is_empty() {
        families.push(family);
    }
    families
        .into_iter()
        .filter(|family| !is_generic_family(family.as_str()))
        .collect()
}

/// True for `monospace`, `sans-serif`, … (case-insensitive).
pub fn is_generic_family(family: &str) -> bool {
    let family = family.trim().to_lowercase();
    GENERIC_FAMILIES.contains(&family.as_str())
}

fn push_unique_font(chain: &mut Vec<String>, family: &str) {
    let display = clean_font_family(family);
    if display.is_empty() {
        return;
    }
    if !chain
        .iter()
        .any(|existing| existing.to_lowercase() == display.to_lowercase())
    {
        chain.push(display);
    }
}

/// Ordered candidates for the terminal font, most preferred first.
///
/// The user's stored stack wins when its primary family is installed; otherwise
/// the platform fallback list is filtered against the installed families. The
/// return value is never empty.
pub fn terminal_font_chain(preferred: Option<&str>, installed: &[String]) -> Vec<String> {
    let mut chain: Vec<String> = Vec::new();

    if let Some(preferred) = preferred {
        let primary = extract_terminal_font_family(preferred);
        if !primary.is_empty() && validate_font_family(installed, &primary) {
            if let Some(canonical) = installed_name(installed, &primary) {
                push_unique_font(&mut chain, canonical);
            }
        }
    }
    for fallback in FALLBACK_TERMINAL_FONTS {
        if validate_font_family(installed, fallback) {
            if let Some(canonical) = installed_name(installed, fallback) {
                push_unique_font(&mut chain, canonical);
            }
        }
    }
    if chain.is_empty() {
        if let Some(first) = terminal_fonts_from(installed).first() {
            push_unique_font(&mut chain, first);
        }
    }
    if chain.is_empty() {
        push_unique_font(&mut chain, FALLBACK_TERMINAL_FONTS[0]);
    }
    chain
}

/// Picks the concrete terminal family to hand to the renderer.
pub fn pick_terminal_font(preferred: Option<&str>, installed: &[String]) -> String {
    terminal_font_chain(preferred, installed)
        .into_iter()
        .next()
        .unwrap_or_else(|| "Cascadia Mono".to_string())
}

/// CSS stack for the renderer: concrete families followed by `monospace`.
pub fn terminal_font_stack(preferred: Option<&str>, installed: &[String]) -> String {
    let chain = terminal_font_chain(preferred, installed);
    let quoted: Vec<String> = chain
        .iter()
        .map(|family| {
            if family.contains(' ') {
                format!("\"{family}\"")
            } else {
                family.to_string()
            }
        })
        .collect();
    format!("{}, monospace", quoted.join(", "))
}

/// The app's documented default family (`Cascadia Mono`).
pub fn default_terminal_font() -> String {
    extract_terminal_font_family(DEFAULT_TERMINAL_FONT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed() -> Vec<String> {
        vec![
            "Arial".to_string(),
            "Cascadia Mono".to_string(),
            "Consolas".to_string(),
            "Fira Code".to_string(),
            "Helvetica".to_string(),
            "JetBrains Mono".to_string(),
            "Menlo".to_string(),
        ]
    }

    #[test]
    fn font_names_are_normalized_like_the_renderer() {
        assert_eq!(normalize_font_name("  JetBrainsMono  "), "Jet Brains Mono");
        assert_eq!(normalize_font_name("Foo_Bar-Baz"), "Foo Bar Baz");
        assert_eq!(normalize_font_name("Fira   Code"), "Fira Code");
        assert_eq!(normalize_font_name(""), "");
    }

    #[test]
    fn terminal_font_detection_matches_the_curated_patterns() {
        for name in [
            "Cascadia Mono",
            "Fira Code",
            "DejaVu Sans Mono",
            "Menlo",
            "JetBrainsMono",
            "IBM Plex Mono",
            "Hack",
            "M+ 1m",
        ] {
            assert!(is_terminal_font(name), "{name} should be terminal");
        }
        for name in ["Arial", "Helvetica", "Times New Roman", "Calibri", "Segoe UI"] {
            assert!(!is_terminal_font(name), "{name} should not be terminal");
        }
    }

    #[test]
    fn font_lists_are_normalized_and_blank_lines_dropped() {
        assert_eq!(
            font_list_from_lines("JetBrainsMono\n\nfoo_bar\n  \n"),
            vec![
                "Jet Brains Mono".to_string(),
                "foo bar".to_string()
            ]
        );
    }

    #[test]
    fn terminal_fonts_filter_and_fall_back() {
        let fonts = terminal_fonts_from(&installed());
        assert!(fonts.contains(&"Fira Code".to_string()));
        assert!(!fonts.contains(&"Arial".to_string()));
        assert_eq!(
            fonts,
            vec![
                "Cascadia Mono".to_string(),
                "Consolas".to_string(),
                "Fira Code".to_string(),
                "JetBrains Mono".to_string(),
                "Menlo".to_string(),
            ]
        );

        let fallback = terminal_fonts_from(&["Arial".to_string()]);
        assert!(fallback.contains(&"Cascadia Mono".to_string()));
        assert_eq!(fallback.len(), FALLBACK_TERMINAL_FONTS.len());
    }

    #[test]
    fn preferred_font_is_used_only_when_installed() {
        let fonts = installed();
        assert_eq!(
            pick_terminal_font(Some("Fira Code, monospace"), &fonts),
            "Fira Code"
        );
        assert_eq!(
            pick_terminal_font(Some("'JetBrains Mono'"), &fonts),
            "JetBrains Mono"
        );
        // Not installed -> fallback chain starts with Cascadia Mono.
        assert_eq!(
            pick_terminal_font(Some("Iosevka"), &fonts),
            "Cascadia Mono"
        );
        assert_eq!(pick_terminal_font(None, &fonts), "Cascadia Mono");
    }

    #[test]
    fn fallback_chain_filter_matches_available_fonts() {
        let limited = vec!["Menlo".to_string(), "Consolas".to_string()];
        assert_eq!(
            terminal_font_chain(Some("Iosevka"), &limited),
            vec!["Consolas".to_string(), "Menlo".to_string()]
        );
        let empty: Vec<String> = Vec::new();
        let chain = terminal_font_chain(None, &empty);
        assert_eq!(chain, vec!["Cascadia Mono".to_string()]);
        assert!(!terminal_font_stack(None, &empty).is_empty());
    }

    #[test]
    fn validate_font_family_is_case_insensitive() {
        assert!(validate_font_family(&installed(), "fira code"));
        assert!(validate_font_family(&installed(), "FIRA CODE"));
        assert!(!validate_font_family(&installed(), "Iosevka"));
        assert!(!validate_font_family(&installed(), ""));
    }

    #[test]
    fn css_stacks_are_split_quote_aware() {
        assert_eq!(
            font_stack_families("'JetBrains Mono', \"Fira Code\", monospace"),
            vec!["JetBrains Mono".to_string(), "Fira Code".to_string()]
        );
        assert_eq!(
            font_stack_families("Cascadia Mono,Consolas"),
            vec!["Cascadia Mono".to_string(), "Consolas".to_string()]
        );
        assert!(is_generic_family("MONOSPACE"));
        assert!(!is_generic_family("Fira Code"));
    }

    #[test]
    fn database_families_are_empty_but_safe_when_no_fonts_are_loaded() {
        let database = fontdb::Database::new();
        assert!(font_families_from_db(&database).is_empty());
        // Never panics, even on a machine with no fonts.
        let _ = system_font_families();
        assert_eq!(default_terminal_font(), "Cascadia Mono");
    }
}
