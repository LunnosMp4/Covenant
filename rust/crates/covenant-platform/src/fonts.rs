//! Installed-font catalog.
//!
//! Ported from `src/main/fontManager.ts`. The Electron app shelled out to
//! PowerShell/`osascript`/`fc-list`; `fontdb` reads the platform font database
//! directly and also exposes the `monospaced` flag, which is what the terminal
//! picker actually needs.
//!
//! Enumeration can take a second on a cold font cache, so
//! [`FontCatalog::spawn_scan`] runs it on a worker thread. The catalog is a
//! plain value: no global cache, no singleton.

use std::collections::BTreeSet;
use std::thread::{self, JoinHandle};

/// Last-resort family understood by every CSS/text stack.
pub const GENERIC_MONOSPACE: &str = "monospace";
/// Fallback order when the requested family is not installed.
pub const TERMINAL_FALLBACK_FAMILIES: [&str; 2] = ["Cascadia Mono", "Consolas"];
/// Candidates preferred by [`FontCatalog::monospace_family`] before the generic
/// keyword, in the order the Electron app listed them.
pub const MONOSPACE_CANDIDATES: [&str; 7] = [
    "Cascadia Mono",
    "Consolas",
    "Menlo",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Courier New",
    "Ubuntu Mono",
];
/// Families offered when enumeration returns no monospaced face at all.
pub const FALLBACK_TERMINAL_FONTS: [&str; 7] = [
    "Cascadia Mono",
    "Consolas",
    "Courier New",
    "Lucida Console",
    "Menlo",
    "Monaco",
    "DejaVu Sans Mono",
];

/// Every generic family a font stack may ask for.
const GENERIC_FAMILIES: [&str; 7] = [
    "monospace",
    "sans-serif",
    "serif",
    "system-ui",
    "cursive",
    "fantasy",
    "ui-monospace",
];

/// Installed families plus the monospaced subset.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FontCatalog {
    families: Vec<String>,
    monospaced: Vec<String>,
}

impl FontCatalog {
    /// Enumerates the platform font database. Blocking.
    pub fn load_system() -> Self {
        let mut database = fontdb::Database::new();
        database.load_system_fonts();
        Self::from_database(&database)
    }

    /// Enumerates fonts on a worker thread.
    pub fn spawn_scan() -> std::io::Result<JoinHandle<Self>> {
        thread::Builder::new()
            .name("covenant-font-scan".to_string())
            .spawn(Self::load_system)
    }

    /// Builds a catalog from a loaded `fontdb` database (test seam).
    pub fn from_database(database: &fontdb::Database) -> Self {
        let mut families = BTreeSet::new();
        let mut monospaced = BTreeSet::new();
        for face in database.faces() {
            for (family, _language) in &face.families {
                let name = family.trim();
                if name.is_empty() {
                    continue;
                }
                families.insert(name.to_string());
                if face.monospaced {
                    monospaced.insert(name.to_string());
                }
            }
        }
        Self {
            families: families.into_iter().collect(),
            monospaced: monospaced.into_iter().collect(),
        }
    }

    /// Builds a catalog from explicit family names (tests, portable installs).
    pub fn from_families<I, S>(families: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let families: Vec<String> = families
            .into_iter()
            .map(|family| family.as_ref().trim().replace('"', ""))
            .filter(|family| !family.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Self {
            families,
            monospaced: Vec::new(),
        }
    }

    /// Every installed family, sorted case-sensitively (stable cache order).
    pub fn families(&self) -> &[String] {
        &self.families
    }

    /// Installed families whose face reports `monospaced`.
    pub fn monospaced_families(&self) -> &[String] {
        &self.monospaced
    }

    /// Whether a family is installed, case-insensitively.
    pub fn contains(&self, family: &str) -> bool {
        self.canonical(family).is_some()
    }

    /// Returns the installed spelling of `family`, or `None`.
    pub fn canonical(&self, family: &str) -> Option<&str> {
        let wanted = family.trim().trim_matches('"').trim();
        if wanted.is_empty() {
            return None;
        }
        self.families
            .iter()
            .find(|installed| installed.eq_ignore_ascii_case(wanted))
            .map(String::as_str)
    }

    /// Resolves the first family of a CSS-like stack to an installed family.
    ///
    /// `"Cascadia Mono, Consolas, \"Courier New\", monospace"` asks for
    /// Cascadia Mono; if it is missing the catalog falls back to Cascadia Mono
    /// → Consolas → the best installed monospace → `monospace`.
    pub fn resolve(&self, requested: &str) -> String {
        let first = requested.split(',').next().unwrap_or("").trim();
        let first = first.trim_matches('"').trim();
        if first.is_empty() {
            return self.monospace_family();
        }
        let generic = first.to_ascii_lowercase();
        if GENERIC_FAMILIES.contains(&generic.as_str()) {
            return generic;
        }
        if let Some(installed) = self.canonical(first) {
            return installed.to_string();
        }
        for candidate in TERMINAL_FALLBACK_FAMILIES {
            if let Some(installed) = self.canonical(candidate) {
                return installed.to_string();
            }
        }
        self.monospace_family()
    }

    /// Best installed monospace family, or the generic keyword.
    pub fn monospace_family(&self) -> String {
        for candidate in MONOSPACE_CANDIDATES {
            if let Some(installed) = self.canonical(candidate) {
                return installed.to_string();
            }
        }
        if let Some(first) = self.monospaced.first() {
            return first.clone();
        }
        // `from_families` has no monospaced flags; accept a name that is
        // obviously a monospace face so settings still show a real font.
        if let Some(candidate) = self.families.iter().find(|family| looks_monospaced(family)) {
            return candidate.clone();
        }
        GENERIC_MONOSPACE.to_string()
    }

    /// Terminal-appropriate fonts, sorted; falls back to the documented list
    /// when the platform reports none.
    pub fn terminal_families(&self) -> Vec<String> {
        let mut fonts: Vec<String> = if self.monospaced.is_empty() {
            self.families
                .iter()
                .filter(|family| looks_monospaced(family))
                .cloned()
                .collect()
        } else {
            self.monospaced.clone()
        };
        fonts.sort_by_key(|family| family.to_ascii_lowercase());
        fonts.dedup_by(|left, right| left.as_str().eq_ignore_ascii_case(right.as_str()));
        if fonts.is_empty() {
            FALLBACK_TERMINAL_FONTS
                .iter()
                .map(|family| (*family).to_string())
                .collect()
        } else {
            fonts
        }
    }
}

fn looks_monospaced(family: &str) -> bool {
    let lower = family.to_ascii_lowercase();
    [
        "mono",
        "code",
        "console",
        "cascadia",
        "caskaydia",
        "consolas",
        "courier",
        "menlo",
        "monaco",
        "hack",
        "jetbrains",
        "fira",
        "iosevka",
        "inconsolata",
        "victor",
        "meslo",
        "ubuntu mono",
        "noto sans mono",
        "dejavu sans mono",
        "liberation mono",
        "source code",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_catalog_still_resolves_to_generic_monospace() {
        let catalog = FontCatalog::from_families(Vec::<String>::new());
        assert!(catalog.families().is_empty());
        assert_eq!(catalog.resolve(""), GENERIC_MONOSPACE);
        assert_eq!(catalog.resolve("Nope Sans"), GENERIC_MONOSPACE);
        assert_eq!(catalog.monospace_family(), GENERIC_MONOSPACE);
        assert_eq!(
            catalog.terminal_families().len(),
            FALLBACK_TERMINAL_FONTS.len()
        );
    }

    #[test]
    fn requested_family_is_validated_case_insensitively() {
        let catalog = FontCatalog::from_families(["Cascadia Mono", "Consolas", "Arial"]);
        assert_eq!(catalog.resolve("Cascadia Mono"), "Cascadia Mono");
        assert_eq!(catalog.resolve("consolas"), "Consolas");
        assert_eq!(catalog.resolve("  \"Consolas\" , monospace"), "Consolas");
        assert_eq!(catalog.resolve("Arial"), "Arial");
        assert!(catalog.contains("cascadia mono"));
        assert!(!catalog.contains("Comic Sans MS"));
    }

    #[test]
    fn missing_family_falls_back_cascadia_then_consolas_then_generic() {
        let with_cascadia = FontCatalog::from_families(["Cascadia Mono", "Consolas"]);
        assert_eq!(with_cascadia.resolve("Missing Font"), "Cascadia Mono");

        let with_consolas = FontCatalog::from_families(["Consolas"]);
        assert_eq!(with_consolas.resolve("Missing Font"), "Consolas");
        assert_eq!(with_consolas.monospace_family(), "Consolas");

        let empty = FontCatalog::from_families(Vec::<String>::new());
        assert_eq!(empty.resolve("Missing Font"), GENERIC_MONOSPACE);
    }

    #[test]
    fn generic_stacks_pass_through() {
        let catalog = FontCatalog::from_families(["Arial"]);
        assert_eq!(catalog.resolve("monospace"), "monospace");
        assert_eq!(catalog.resolve("Sans-Serif"), "sans-serif");
        assert_eq!(catalog.resolve("system-ui, sans-serif"), "system-ui");
    }

    #[test]
    fn terminal_families_filter_ui_fonts_and_fall_back() {
        let catalog = FontCatalog::from_families(["Arial", "JetBrains Mono", "Consolas"]);
        let terminals = catalog.terminal_families();
        assert!(terminals.iter().any(|family| family == "JetBrains Mono"));
        assert!(terminals.iter().any(|family| family == "Consolas"));
        assert!(!terminals.iter().any(|family| family == "Arial"));

        let empty = FontCatalog::from_families(Vec::<String>::new());
        assert_eq!(
            empty.terminal_families().first().map(String::as_str),
            Some("Cascadia Mono")
        );
    }

    #[test]
    fn system_enumeration_is_tolerant() {
        // CI containers can legitimately have no fonts; the contract is only
        // that resolution never returns an empty string.
        let catalog = FontCatalog::load_system();
        assert!(!catalog.resolve("Cascadia Mono, Consolas").is_empty());
        assert!(!catalog.monospace_family().is_empty());
        let terminals = catalog.terminal_families();
        assert!(!terminals.is_empty());
        assert!(terminals.iter().all(|family| !family.is_empty()));
    }
}
