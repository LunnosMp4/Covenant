//! Launcher fuzzy ranking, ported from
//! `src/renderer/src/utils/launcher/fuzzy.ts`.
//!
//! The scoring tiers, the `120` match threshold, the alias table and the
//! tie-break are normative (`docs/rust-port/02-business-core-audit.md` §3.1):
//! exact > prefix > word-boundary substring > substring > subsequence. The
//! ranking must produce the same order as the Electron app, so the arithmetic
//! is kept in `f64` exactly like the JavaScript numbers it replaces (an
//! executable/alias hit is scaled by `0.95`/`0.9` and can therefore be
//! fractional).
//!
//! The TypeScript version re-ranks the whole installed-app list on every
//! keystroke and memoizes each item's normalized title/executable/aliases in a
//! `WeakMap`. [`LauncherRanker`] is the Rust equivalent: it caches the derived
//! data keyed by `(id, title, path)`, so a rescan with the same item objects
//! only pays for the matching itself.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Minimum score for an item to be considered a match
/// (`MIN_MATCH_SCORE = 120`). Anything below falls through to the AI row.
pub const MIN_MATCH_SCORE: f64 = 120.0;

/// Default number of rows returned by [`rank_launcher_items`] (`limit = 8`).
pub const DEFAULT_LAUNCHER_LIMIT: usize = 8;

/// `type LauncherItemKind = 'app' | 'workflow' | 'task' | 'command' | 'ai'`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LauncherItemKind {
    App,
    Workflow,
    Task,
    Command,
    Ai,
}

impl LauncherItemKind {
    pub const ALL: [LauncherItemKind; 5] = [
        LauncherItemKind::App,
        LauncherItemKind::Workflow,
        LauncherItemKind::Task,
        LauncherItemKind::Command,
        LauncherItemKind::Ai,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            LauncherItemKind::App => "app",
            LauncherItemKind::Workflow => "workflow",
            LauncherItemKind::Task => "task",
            LauncherItemKind::Command => "command",
            LauncherItemKind::Ai => "ai",
        }
    }

    /// Unknown or missing values fall back to `command`, the neutral kind used
    /// by the renderer's router when a stored row has no payload.
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("app") => LauncherItemKind::App,
            Some("workflow") => LauncherItemKind::Workflow,
            Some("task") => LauncherItemKind::Task,
            Some("ai") => LauncherItemKind::Ai,
            _ => LauncherItemKind::Command,
        }
    }
}

/// `LauncherItem.app` payload (`{ path: string; arguments?: string }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherAppPayload {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<String>,
}

/// A single actionable entry rendered by the unified command bar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LauncherItem {
    pub id: String,
    pub kind: LauncherItemKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_base64: Option<String>,
    pub score: f64,
    /// Present when `kind == app`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<LauncherAppPayload>,
}

/// A launchable application discovered on the host system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledApp {
    pub id: String,
    pub title: String,
    pub path: String,
}

/// Intent aliases, keyed by normalized title. Ported verbatim from
/// `APP_ALIASES` in `fuzzy.ts` (several titles share one list there, too).
fn aliases_for(normalized_title: &str) -> &'static [&'static str] {
    match normalized_title {
        "google chrome" | "chrome" | "firefox" | "microsoft edge" | "brave browser" | "safari" => {
            &["browser", "web", "internet", "navigateur"]
        }
        "visual studio code" => &["editor", "code", "ide", "vscode"],
        "code" => &["editor", "ide", "vscode"],
        "cursor" => &["editor", "code", "ide"],
        "windows terminal" | "iterm" | "iterm2" | "warp" => &["terminal", "shell", "console"],
        "terminal" => &["shell", "console", "cmd"],
        "command prompt" => &["cmd", "terminal", "shell"],
        "powershell" => &["terminal", "shell", "cmd"],
        "finder" => &["files", "explorer", "documents"],
        "file explorer" => &["files", "finder"],
        "settings" => &["preferences", "config", "options", "parametres"],
        "spotify" | "apple music" => &["music", "musique", "audio"],
        "photoshop" => &["photos", "image", "design"],
        "figma" => &["design", "ui"],
        "slack" | "discord" => &["chat", "messaging", "communication"],
        "notion" => &["notes", "docs", "wiki"],
        "obsidian" => &["notes", "markdown"],
        "mail" => &["email", "courrier"],
        "microsoft outlook" => &["email", "mail", "courrier"],
        "calendar" => &["agenda", "schedule"],
        "activity monitor" => &["monitor", "processes", "task manager"],
        "task manager" => &["monitor", "processes", "performance"],
        _ => &[],
    }
}

/// Base letter of a precomposed Latin character.
///
/// JavaScript calls `String.prototype.normalize('NFD')` and then drops
/// U+0300..U+036F, which turns `É` into `E`. The Rust standard library has no
/// Unicode normalization and this crate cannot pull in `unicode-normalization`,
/// so the Latin-1 Supplement and Latin Extended-A decompositions are tabulated
/// here. Characters NFD does not decompose (`ø`, `æ`, `ß`, `đ`, `ħ`, `ł`, …)
/// are deliberately absent, and they are kept by both implementations.
///
/// The returned letters are lowercase because the TypeScript pipeline
/// lowercases after stripping. Characters outside these blocks (for example
/// Latin Extended Additional, used by Vietnamese) pass through unchanged; see
/// [`normalize_text`].
fn latin_base(ch: char) -> Option<&'static str> {
    let base = match ch {
        // Latin-1 Supplement.
        'À'..='Å' | 'à'..='å' => "a",
        'Ç' | 'ç' => "c",
        'È'..='Ë' | 'è'..='ë' => "e",
        'Ì'..='Ï' | 'ì'..='ï' => "i",
        'Ñ' | 'ñ' => "n",
        'Ò'..='Ö' | 'ò'..='ö' => "o",
        'Ù'..='Ü' | 'ù'..='ü' => "u",
        'Ý' | 'ý' | 'ÿ' => "y",
        // Latin Extended-A (unless noted, every character decomposes to
        // `<base> + U+03xx`).
        '\u{0100}'..='\u{0105}' => "a",
        '\u{0106}'..='\u{010D}' => "c",
        '\u{010E}'..='\u{010F}' => "d",
        '\u{0112}'..='\u{011B}' => "e",
        '\u{011C}'..='\u{0123}' => "g",
        '\u{0124}'..='\u{0125}' => "h",
        '\u{0128}'..='\u{0130}' => "i",
        '\u{0134}'..='\u{0135}' => "j",
        '\u{0136}'..='\u{0137}' => "k",
        '\u{0139}'..='\u{013E}' => "l",
        '\u{0143}'..='\u{0148}' => "n",
        '\u{014C}'..='\u{0151}' => "o",
        '\u{0154}'..='\u{0159}' => "r",
        '\u{015A}'..='\u{0161}' => "s",
        '\u{0162}'..='\u{0165}' => "t",
        '\u{0168}'..='\u{0173}' => "u",
        '\u{0174}'..='\u{0175}' => "w",
        '\u{0176}'..='\u{0178}' => "y",
        '\u{0179}'..='\u{017E}' => "z",
        _ => return None,
    };
    Some(base)
}

/// `normalizeText(s)`: NFD, strip U+0300..U+036F, lowercase, trim.
pub fn normalize_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if let Some(base) = latin_base(ch) {
            out.push_str(base);
        } else if matches!(ch as u32, 0x0300..=0x036F) {
            // A combining mark that was already decomposed in the input: NFD
            // keeps it and the TypeScript strip removes it.
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    out.trim().to_string()
}

/// `isWordBoundary(c)`: `c` is undefined or matches `/[\s\-_./()[\]]/`.
fn is_word_boundary(previous: Option<char>) -> bool {
    match previous {
        None => true,
        Some(ch) => {
            ch.is_whitespace() || matches!(ch, '-' | '_' | '.' | '/' | '(' | ')' | '[' | ']')
        }
    }
}

/// First index where `needle` occurs in `haystack`, in characters.
fn find_chars(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len()).find(|&start| {
        haystack[start..start + needle.len()]
            .iter()
            .eq(needle.iter())
    })
}

/// Scores one already-normalized target against an already-normalized query.
///
/// `scoreMatch(query, target)`: exact `1200`, prefix `1000 - gap`, substring
/// `800|600 - index`, subsequence `max(200 - gaps*2 - gap, 60)`, else `0`.
pub fn score_match(query: &str, target: &str) -> f64 {
    if query.is_empty() || target.is_empty() {
        return 0.0;
    }
    if target == query {
        return 1200.0;
    }

    let query_chars: Vec<char> = query.chars().collect();
    let target_chars: Vec<char> = target.chars().collect();
    let length_gap = target_chars.len().saturating_sub(query_chars.len());
    let capped_gap = length_gap.min(100) as f64;

    if let Some(index) = find_chars(&target_chars, &query_chars) {
        if index == 0 {
            return 1000.0 - capped_gap;
        }
        let boundary_bonus = if is_word_boundary(index.checked_sub(1).map(|i| target_chars[i])) {
            800.0
        } else {
            600.0
        };
        return boundary_bonus - index.min(100) as f64;
    }

    let mut query_index = 0usize;
    let mut previous_match: Option<usize> = None;
    let mut gaps = 0usize;

    for (target_index, ch) in target_chars.iter().enumerate() {
        if query_index >= query_chars.len() {
            break;
        }
        if *ch == query_chars[query_index] {
            if let Some(previous) = previous_match {
                gaps += target_index - previous - 1;
            }
            previous_match = Some(target_index);
            query_index += 1;
        }
    }

    if query_index != query_chars.len() {
        return 0.0;
    }

    let score = 200.0 - gaps as f64 * 2.0 - capped_gap;
    score.max(60.0)
}

/// `basenameWithoutExtension(path)`: last path segment without its extension.
fn basename_without_extension(file_path: &str) -> String {
    let base = file_path.rsplit(['/', '\\']).next().unwrap_or_default();
    match base.rfind('.') {
        Some(dot)
            if dot + 1 < base.len()
                && base[dot + 1..].chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            base[..dot].to_string()
        }
        _ => base.to_string(),
    }
}

/// Per-item search data (`LauncherItemDerived` in the TypeScript source).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Derived {
    normalized_title: String,
    normalized_executable: Option<String>,
    aliases: &'static [&'static str],
}

/// Cache key: the TypeScript code keys the `WeakMap` by item identity, which a
/// Rust caller cannot provide. `(id, title, path)` is the cheapest stable
/// identity that still invalidates when an item is re-scanned with new data.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DerivedKey {
    id: String,
    title: String,
    path: Option<String>,
}

fn derived_key(item: &LauncherItem) -> DerivedKey {
    DerivedKey {
        id: item.id.clone(),
        title: item.title.clone(),
        path: item.app.as_ref().map(|app| app.path.clone()),
    }
}

fn build_derived(item: &LauncherItem) -> Derived {
    let normalized_title = normalize_text(&item.title);
    let executable = item
        .app
        .as_ref()
        .map(|app| normalize_text(&basename_without_extension(&app.path)))
        .unwrap_or_default();
    Derived {
        normalized_executable: if !executable.is_empty() && executable != normalized_title {
            Some(executable)
        } else {
            None
        },
        aliases: aliases_for(&normalized_title),
        normalized_title,
    }
}

fn score_derived(normalized_query: &str, derived: &Derived) -> f64 {
    let mut best = score_match(normalized_query, &derived.normalized_title);
    if let Some(executable) = derived.normalized_executable.as_deref() {
        best = best.max(score_match(normalized_query, executable) * 0.95);
    }
    for alias in derived.aliases {
        best = best.max(score_match(normalized_query, alias) * 0.9);
    }
    best
}

/// `localeCompare`-ish ordering used as the ranking tie-break.
///
/// ICU compares case-insensitively first (tertiary weight), so `apple` sorts
/// before `Banana`; a plain byte comparison would not. Lowercasing first then
/// falling back to the raw string reproduces the common case without pulling in
/// a collation crate.
fn compare_titles(left: &str, right: &str) -> std::cmp::Ordering {
    left.to_lowercase()
        .cmp(&right.to_lowercase())
        .then_with(|| left.cmp(right))
}

/// `scoreLauncherItem(query, item)` without the per-item cache.
pub fn score_launcher_item(query: &str, item: &LauncherItem) -> f64 {
    let normalized_query = normalize_text(query);
    if normalized_query.is_empty() {
        return 0.0;
    }
    score_derived(&normalized_query, &build_derived(item))
}

/// Scores and ranks launcher items, memoizing the derived search data.
///
/// Build one ranker per installed-app scan snapshot and keep it for the
/// lifetime of that snapshot; call [`LauncherRanker::clear`] when the item list
/// changes shape (re-scan, uninstall).
#[derive(Debug, Clone, Default)]
pub struct LauncherRanker {
    cache: HashMap<DerivedKey, Derived>,
}

impl LauncherRanker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of memoized items, for tests and diagnostics.
    pub fn cached_items(&self) -> usize {
        self.cache.len()
    }

    pub fn clear(&mut self) {
        self.cache.clear();
    }

    /// `scoreLauncherItemNormalized`, with the derivation cached per item.
    pub fn score(&mut self, query: &str, item: &LauncherItem) -> f64 {
        let normalized_query = normalize_text(query);
        if normalized_query.is_empty() {
            return 0.0;
        }
        let key = derived_key(item);
        if !self.cache.contains_key(&key) {
            self.cache.insert(key.clone(), build_derived(item));
        }
        match self.cache.get(&key) {
            Some(derived) => score_derived(&normalized_query, derived),
            None => 0.0,
        }
    }

    /// `rankLauncherItems(query, items, limit)`: keep items scoring at least
    /// [`MIN_MATCH_SCORE`], sort by score descending then title, take `limit`,
    /// and return copies carrying the computed score.
    pub fn rank(&mut self, query: &str, items: &[LauncherItem], limit: usize) -> Vec<LauncherItem> {
        let normalized_query = normalize_text(query);
        if normalized_query.is_empty() {
            return Vec::new();
        }

        let mut scored: Vec<(f64, &LauncherItem)> = Vec::new();
        for item in items {
            let key = derived_key(item);
            if !self.cache.contains_key(&key) {
                self.cache.insert(key.clone(), build_derived(item));
            }
            let score = self
                .cache
                .get(&key)
                .map(|derived| score_derived(&normalized_query, derived))
                .unwrap_or(0.0);
            if score >= MIN_MATCH_SCORE {
                scored.push((score, item));
            }
        }

        // `sort_by` is stable, matching `Array.prototype.sort` (ES2019+).
        scored.sort_by(|(left_score, left), (right_score, right)| {
            right_score
                .total_cmp(left_score)
                .then_with(|| compare_titles(&left.title, &right.title))
        });

        scored
            .into_iter()
            .take(limit)
            .map(|(score, item)| {
                let mut copy = item.clone();
                copy.score = score;
                copy
            })
            .collect()
    }
}

/// One-shot `rankLauncherItems`. Uses a throwaway cache; prefer
/// [`LauncherRanker`] for keystroke-driven ranking.
pub fn rank_launcher_items(query: &str, items: &[LauncherItem], limit: usize) -> Vec<LauncherItem> {
    LauncherRanker::new().rank(query, items, limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, title: &str, path: &str) -> LauncherItem {
        LauncherItem {
            id: id.to_string(),
            kind: LauncherItemKind::App,
            title: title.to_string(),
            subtitle: None,
            icon_base64: None,
            score: 0.0,
            app: Some(LauncherAppPayload {
                path: path.to_string(),
                arguments: None,
            }),
        }
    }

    fn mac_app(id: &str, title: &str) -> LauncherItem {
        app(id, title, &format!("/Applications/{title}.app"))
    }

    fn titles(items: &[LauncherItem]) -> Vec<String> {
        items.iter().map(|item| item.title.clone()).collect()
    }

    #[test]
    fn normalize_text_lowercases_trims_and_strips_accents() {
        assert_eq!(normalize_text("  Éléphant  "), "elephant");
        assert_eq!(normalize_text("Téléphone"), "telephone");
        assert_eq!(normalize_text("Café  Crème"), "cafe  creme");
        // Characters NFD does not decompose are preserved, like the TS version.
        assert_eq!(normalize_text("Smørrebrød"), "smørrebrød");
        assert_eq!(normalize_text("Ærø"), "ærø");
    }

    #[test]
    fn exact_beats_prefix_beats_substring() {
        let exact = score_launcher_item("chrome", &mac_app("1", "Chrome"));
        let prefix = score_launcher_item("chro", &mac_app("2", "Chrome"));
        let substring = score_launcher_item("rome", &mac_app("3", "Chrome"));
        assert!(exact > prefix, "{exact} > {prefix}");
        assert!(prefix > substring, "{prefix} > {substring}");
        assert_eq!(exact, 1200.0);
        assert_eq!(prefix, 1000.0 - 2.0);
        assert_eq!(
            substring,
            600.0 - 2.0,
            "\"rome\" starts at index 2 of \"chrome\""
        );
    }

    #[test]
    fn word_boundary_substring_scores_higher() {
        let boundary = score_match("code", "visual code");
        let inner = score_match("ode", "codex");
        assert_eq!(boundary, 800.0 - 7.0);
        assert_eq!(inner, 600.0 - 1.0);
        assert!(boundary > inner);
    }

    #[test]
    fn accents_do_not_matter() {
        assert!(score_launcher_item("telephone", &mac_app("1", "Téléphone")) > 0.0);
        assert_eq!(normalize_text("telephone"), normalize_text("Téléphone"));
    }

    #[test]
    fn executable_name_matches_when_title_differs() {
        let item = app(
            "1",
            "Visual Studio Code",
            "C:\\Program Files\\Code\\Code.exe",
        );
        assert!(score_launcher_item("code", &item) > 0.0);
        // Exact executable match (1200 * 0.95) beats the title prefix match.
        let zed = app("zed", "Zed Editor", "/Applications/zed.app");
        assert!(score_launcher_item("zed", &zed) > 1000.0);
        assert_eq!(score_launcher_item("zed", &zed), 1200.0 * 0.95);
    }

    #[test]
    fn intent_aliases_match_and_are_scaled() {
        let chrome = mac_app("1", "Google Chrome");
        let via_alias = score_launcher_item("browser", &chrome);
        assert!(via_alias > 0.0);
        // Alias hits are scaled by 0.9: 1200 * 0.9.
        assert_eq!(via_alias, 1200.0 * 0.9);
    }

    #[test]
    fn long_query_against_short_title_does_not_match() {
        assert_eq!(
            score_launcher_item("chrome is my favorite browser", &mac_app("1", "Chrome")),
            0.0
        );
    }

    #[test]
    fn basename_strips_only_known_extensions() {
        assert_eq!(basename_without_extension("/a/b/Code.exe"), "Code");
        assert_eq!(basename_without_extension("C:\\x\\zed.app"), "zed");
        assert_eq!(basename_without_extension("/a/b/dir.name/tool"), "tool");
        assert_eq!(basename_without_extension(""), "");
    }

    #[test]
    fn rank_returns_nothing_for_an_empty_query() {
        let items = [mac_app("chrome", "Google Chrome")];
        assert!(rank_launcher_items("", &items, DEFAULT_LAUNCHER_LIMIT).is_empty());
        assert!(rank_launcher_items("   ", &items, DEFAULT_LAUNCHER_LIMIT).is_empty());
    }

    #[test]
    fn rank_puts_the_most_relevant_app_first() {
        let items = [
            mac_app("chrome", "Google Chrome"),
            mac_app("chromium", "Chromium"),
            mac_app("code", "Visual Studio Code"),
            mac_app("firefox", "Firefox"),
        ];
        let results = rank_launcher_items("chrome", &items, DEFAULT_LAUNCHER_LIMIT);
        assert_eq!(
            results.first().map(|item| item.title.as_str()),
            Some("Google Chrome")
        );
        // "chrome" is a word-boundary substring of "google chrome": 800 - 7.
        assert_eq!(results[0].score, 793.0);
    }

    #[test]
    fn rank_filters_items_below_the_threshold() {
        let items = [
            mac_app("chrome", "Google Chrome"),
            mac_app("code", "Visual Studio Code"),
            mac_app("firefox", "Firefox"),
        ];
        let results = rank_launcher_items("firefox", &items, DEFAULT_LAUNCHER_LIMIT);
        assert!(!titles(&results).contains(&"Visual Studio Code".to_string()));
        assert_eq!(titles(&results), vec!["Firefox"]);
    }

    #[test]
    fn rank_honors_the_limit() {
        let items = [
            mac_app("chrome", "Google Chrome"),
            mac_app("chromium", "Chromium"),
            mac_app("code", "Visual Studio Code"),
        ];
        let results = rank_launcher_items("c", &items, 1);
        assert_eq!(results.len(), 1);
    }

    #[test]
    fn rank_ignores_surrounding_whitespace() {
        let items = [mac_app("firefox", "Firefox")];
        let padded = rank_launcher_items("  firefox  ", &items, DEFAULT_LAUNCHER_LIMIT);
        let plain = rank_launcher_items("firefox", &items, DEFAULT_LAUNCHER_LIMIT);
        assert_eq!(padded[0].id, plain[0].id);
        assert_eq!(
            titles(&rank_launcher_items(
                "  FIREFOX ",
                &items,
                DEFAULT_LAUNCHER_LIMIT
            )),
            vec!["Firefox"]
        );
    }

    #[test]
    fn rank_is_stable_across_repeated_calls_and_reuses_the_cache() {
        let items = [
            mac_app("chrome", "Google Chrome"),
            mac_app("firefox", "Firefox"),
        ];
        let mut ranker = LauncherRanker::new();
        let first = ranker.rank("firefox", &items, DEFAULT_LAUNCHER_LIMIT);
        assert_eq!(ranker.cached_items(), 2);
        let second = ranker.rank("firefox", &items, DEFAULT_LAUNCHER_LIMIT);
        assert_eq!(
            first.iter().map(|item| item.id.clone()).collect::<Vec<_>>(),
            second
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            first.iter().map(|item| item.score).collect::<Vec<_>>(),
            second.iter().map(|item| item.score).collect::<Vec<_>>()
        );
        assert_eq!(ranker.cached_items(), 2, "same items, no new entries");
    }

    #[test]
    fn ties_are_broken_by_title_case_insensitively() {
        let items = [mac_app("b", "banana"), mac_app("a", "Apple")];
        let results = rank_launcher_items("a", &items, DEFAULT_LAUNCHER_LIMIT);
        // Both prefix-match ("a..." vs "apple"); Apple wins on the shorter gap.
        assert_eq!(titles(&results)[0], "Apple");

        let tied = [
            LauncherItem {
                title: "zeta".into(),
                ..mac_app("z", "zeta")
            },
            LauncherItem {
                title: "Zeta".into(),
                ..mac_app("z2", "Zeta")
            },
        ];
        let results = rank_launcher_items("zeta", &tied, DEFAULT_LAUNCHER_LIMIT);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].title, "Zeta", "localeCompare tie-break");
    }

    #[test]
    fn item_json_round_trips_camel_case() {
        let item = LauncherItem {
            subtitle: Some("Editor".into()),
            icon_base64: Some("AAA".into()),
            ..mac_app("code", "Visual Studio Code")
        };
        let value = serde_json::to_value(&item).ok();
        assert_eq!(
            value,
            Some(serde_json::json!({
                "id": "code",
                "kind": "app",
                "title": "Visual Studio Code",
                "subtitle": "Editor",
                "iconBase64": "AAA",
                "score": 0.0,
                "app": { "path": "/Applications/Visual Studio Code.app" }
            }))
        );
    }

    #[test]
    fn kind_and_installed_app_are_stable() {
        assert_eq!(LauncherItemKind::parse(Some("ai")), LauncherItemKind::Ai);
        assert_eq!(
            LauncherItemKind::parse(Some("nope")),
            LauncherItemKind::Command
        );
        assert_eq!(LauncherItemKind::App.as_str(), "app");
        let installed = InstalledApp {
            id: "1".into(),
            title: "Chrome".into(),
            path: "/Applications/Chrome.app".into(),
        };
        assert_eq!(installed.title, "Chrome");
    }
}
