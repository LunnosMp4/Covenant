//! Installed-application discovery.
//!
//! Ported from `src/main/installedApps.ts` (`docs/rust-port/01-main-ipc-audit.md`
//! §1.6, `get-installed-apps`), with the Linux `.desktop` scanner the Electron
//! build never had:
//!
//! * **Linux** — XDG application directories, `[Desktop Entry]` parsing
//!   (`Name`, localized fallback, `Exec`, `TryExec`, `NoDisplay`, `Hidden`);
//! * **macOS** — `.app` bundles in `/Applications`, `/System/Applications`,
//!   their `Utilities` subfolders and `~/Applications`;
//! * **Windows** — Start Menu `.lnk` / `.url`, best effort.
//!
//! Scans are filesystem-bound and best effort; every parser is deterministic and
//! tested on fixture strings/bytes without touching the real menu.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub use covenant_core::launcher::InstalledApp;

/// Maximum directory recursion depth (`walkWindowsDirectory` caps at 4).
pub const MAX_SCAN_DEPTH: usize = 4;

/// Standard macOS application roots (before the user's `~/Applications`).
pub const MAC_SYSTEM_APPLICATION_DIRS: [&str; 4] = [
    "/Applications",
    "/System/Applications",
    "/System/Applications/Utilities",
    "/Applications/Utilities",
];

/// Folders hidden from the Windows Start Menu scan by default.
pub const WINDOWS_IGNORED_FOLDERS: [&str; 14] = [
    "accessibility",
    "accessories",
    "administrative tools",
    "windows administrative tools",
    "windows accessories",
    "windows ease of access",
    "windows system",
    "system tools",
    "ease of access",
    "maintenance",
    "startup",
    "windows powershell",
    "windows tools",
    "quick access",
];

/// Shortcut targets that are documentation/installers, not launchable apps.
pub const NON_APP_TARGET_EXTENSIONS: [&str; 17] = [
    "chm", "pdf", "txt", "hlp", "htm", "html", "rtf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
    "msc", "msi", "msp", "url",
];

const IGNORED_NAME_WORDS: [&str; 16] = [
    "uninstall",
    "uninstaller",
    "remove",
    "readme",
    "help",
    "documentation",
    "docs",
    "doc",
    "manual",
    "website",
    "faq",
    "support",
    "license",
    "licence",
    "homepage",
    "changelog",
];

const IGNORED_NAME_PHRASES: [&str; 6] = [
    "read me",
    "user guide",
    "release notes",
    "getting started",
    "quick start",
    "on the web",
];

/// Stable, opaque application id derived from the launch source.
///
/// Hashing keeps ids short and avoids leaking absolute home paths into logs or
/// the renderer, while still being deterministic across scans.
pub fn app_id(source: &str) -> String {
    let digest = Sha256::digest(source.as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in digest.iter().take(8) {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("app-{hex}")
}

/// `deriveTitle`: file name without `.app`/`.lnk`/`.exe`/`.url`, trimmed.
pub fn derive_app_title(path: &str) -> String {
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let lower = base.to_ascii_lowercase();
    for extension in [".app", ".lnk", ".exe", ".url"] {
        if lower.ends_with(extension) {
            return base[..base.len() - extension.len()].trim().to_string();
        }
    }
    base.trim().to_string()
}

/// `IGNORED_NAME_PATTERN`: documentation, uninstallers and website shortcuts.
pub fn is_ignored_app_name(title: &str) -> bool {
    let lower = title.to_lowercase();
    let words: Vec<&str> = lower
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    if words
        .iter()
        .any(|word| IGNORED_NAME_WORDS.contains(word))
    {
        return true;
    }
    let joined = format!(" {} ", words.join(" "));
    IGNORED_NAME_PHRASES
        .iter()
        .any(|phrase| joined.contains(&format!(" {phrase} ")))
}

/// `WINDOWS_IGNORED_FOLDER_PATTERN` (case-insensitive exact folder name).
pub fn is_ignored_windows_folder(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    WINDOWS_IGNORED_FOLDERS.contains(&lower.as_str())
}

// ── Linux `.desktop` ─────────────────────────────────────────────────────────

/// One parsed `[Desktop Entry]` group.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DesktopEntry {
    pub name: Option<String>,
    /// First `Name[locale]` value, used only when `Name` is absent.
    pub localized_name: Option<String>,
    pub exec: Option<String>,
    pub try_exec: Option<String>,
    pub entry_type: Option<String>,
    pub no_display: bool,
    pub hidden: bool,
    pub terminal: bool,
}

fn unescape_desktop_value(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len());
    let mut characters = raw.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            output.push(character);
            continue;
        }
        match characters.next() {
            Some('s') => output.push(' '),
            Some('n') => output.push('\n'),
            Some('t') => output.push('\t'),
            Some('r') => output.push('\r'),
            Some('\\') => output.push('\\'),
            Some(other) => {
                output.push('\\');
                output.push(other);
            }
            None => output.push('\\'),
        }
    }
    output
}

fn desktop_boolean(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("true") || value.trim() == "1"
}

/// Parses the `[Desktop Entry]` group, ignoring every other group and comments.
pub fn parse_desktop_entry(content: &str) -> DesktopEntry {
    let mut entry = DesktopEntry::default();
    let mut in_entry_group = false;
    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_entry_group = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_entry_group || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = unescape_desktop_value(value.trim());
        match key {
            "Name" => entry.name = Some(value),
            "Exec" => entry.exec = Some(value),
            "TryExec" => entry.try_exec = Some(value),
            "Type" => entry.entry_type = Some(value),
            "NoDisplay" => entry.no_display = desktop_boolean(&value),
            "Hidden" => entry.hidden = desktop_boolean(&value),
            "Terminal" => entry.terminal = desktop_boolean(&value),
            _ if key.starts_with("Name[") => {
                if entry.localized_name.is_none() {
                    entry.localized_name = Some(value);
                }
            }
            _ => {}
        }
    }
    entry
}

/// Removes `%f`, `%F`, `%u`, … field codes from an `Exec` value.
pub fn strip_exec_field_codes(exec: &str) -> String {
    let mut output = String::with_capacity(exec.len());
    let mut characters = exec.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '%' {
            output.push(character);
            continue;
        }
        match characters.next() {
            Some('%') => output.push('%'),
            Some('f' | 'F' | 'u' | 'U' | 'i' | 'c' | 'k' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm') => {}
            Some(other) => {
                output.push('%');
                output.push(other);
            }
            None => output.push('%'),
        }
    }
    output.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn tokenize_exec(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = exec.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\\' {
            // A backslash only escapes whitespace, quotes or another
            // backslash; otherwise it is a literal path separator (Windows
            // `Exec` lines are full of them).
            match chars.peek().copied() {
                Some(next)
                    if next.is_whitespace()
                        || next == '"'
                        || next == '\''
                        || next == '\\' =>
                {
                    chars.next();
                    current.push(next);
                }
                _ => current.push('\\'),
            }
            continue;
        }
        match quote {
            Some(active) if character == active => quote = None,
            Some(_) => current.push(character),
            None if character == '\'' || character == '"' => quote = Some(character),
            None if character.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            None => current.push(character),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Executable of an `Exec` line, skipping a leading `env VAR=value` prefix and
/// resolving quoted paths.
pub fn exec_program(exec: &str) -> Option<String> {
    let cleaned = strip_exec_field_codes(exec);
    let tokens = tokenize_exec(&cleaned);
    let mut index = 0;
    if tokens
        .first()
        .map(|token| {
            Path::new(token)
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.eq_ignore_ascii_case("env"))
                .unwrap_or(false)
        })
        .unwrap_or(false)
    {
        index = 1;
        while let Some(token) = tokens.get(index) {
            if token.contains('=') {
                index += 1;
            } else {
                break;
            }
        }
    }
    tokens
        .get(index)
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
}

/// Looks up a `TryExec` value: absolute paths are checked directly, bare names
/// are searched on `PATH` (with `PATHEXT` on Windows).
pub fn try_exec_available(try_exec: &str) -> bool {
    let candidate = Path::new(try_exec.trim());
    if candidate.is_absolute() {
        return candidate.is_file();
    }
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let extensions: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".to_string())
            .split(';')
            .map(|extension| extension.to_lowercase())
            .collect()
    } else {
        vec![String::new()]
    };
    for directory in std::env::split_paths(&path) {
        let direct = directory.join(try_exec.trim());
        if direct.is_file() {
            return true;
        }
        for extension in &extensions {
            if extension.is_empty() {
                continue;
            }
            let with_extension = directory.join(format!("{}{}", try_exec.trim(), extension));
            if with_extension.is_file() {
                return true;
            }
        }
    }
    false
}

/// Converts a visible desktop entry into an [`InstalledApp`].
///
/// `try_exec_exists` is passed in so the decision stays deterministic; the
/// scanner uses [`try_exec_available`].
pub fn desktop_entry_to_app(
    entry: &DesktopEntry,
    desktop_file: &Path,
    try_exec_exists: bool,
    include_system_apps: bool,
) -> Option<InstalledApp> {
    if entry.hidden {
        return None;
    }
    if entry.no_display && !include_system_apps {
        return None;
    }
    if let Some(entry_type) = &entry.entry_type {
        if !entry_type.eq_ignore_ascii_case("Application") {
            return None;
        }
    }
    if let Some(try_exec) = &entry.try_exec {
        if !try_exec.trim().is_empty() && !try_exec_exists {
            return None;
        }
    }
    let program = exec_program(entry.exec.as_deref()?)?;
    let title = entry
        .name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| entry.localized_name.clone())
        .unwrap_or_else(|| derive_app_title(&desktop_file.to_string_lossy()));
    if title.trim().is_empty() {
        return None;
    }
    let source = desktop_file.to_string_lossy();
    Some(InstalledApp {
        id: app_id(source.as_ref()),
        title: title.trim().to_string(),
        path: program,
    })
}

/// Parses one `.desktop` document.
pub fn parse_desktop_file(
    desktop_file: &Path,
    content: &str,
    include_system_apps: bool,
) -> Option<InstalledApp> {
    let entry = parse_desktop_entry(content);
    let try_exec_exists = entry
        .try_exec
        .as_deref()
        .map(try_exec_available)
        .unwrap_or(true);
    desktop_entry_to_app(&entry, desktop_file, try_exec_exists, include_system_apps)
}

/// XDG application directories for a given environment.
pub fn linux_application_dirs_from(
    home: Option<&Path>,
    xdg_data_home: Option<&Path>,
    xdg_data_dirs: Option<&str>,
) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(home) = home {
        directories.push(home.join(".local").join("share").join("applications"));
    }
    if let Some(data_home) = xdg_data_home {
        directories.push(data_home.join("applications"));
    }
    let data_dirs = xdg_data_dirs.unwrap_or("/usr/local/share:/usr/share");
    for directory in data_dirs.split(':').filter(|part| !part.is_empty()) {
        directories.push(Path::new(directory).join("applications"));
    }
    dedupe_paths(directories)
}

/// XDG application directories using the process environment.
pub fn linux_application_dirs() -> Vec<PathBuf> {
    let home = dirs::home_dir();
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let xdg_data_dirs = std::env::var("XDG_DATA_DIRS").ok();
    linux_application_dirs_from(
        home.as_deref(),
        xdg_data_home.as_deref(),
        xdg_data_dirs.as_deref(),
    )
}

fn dedupe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for path in paths {
        let key = path.to_string_lossy().to_lowercase();
        if seen.insert(key) {
            result.push(path);
        }
    }
    result
}

fn walk_files(root: &Path, depth: usize, output: &mut Vec<PathBuf>) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            walk_files(&path, depth + 1, output);
        } else if file_type.is_file() || file_type.is_symlink() {
            output.push(path);
        }
    }
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|value| value.eq_ignore_ascii_case(extension))
        .unwrap_or(false)
}

/// Scans Linux application directories for visible `.desktop` entries.
pub fn scan_linux_applications(
    directories: &[PathBuf],
    include_system_apps: bool,
) -> Vec<InstalledApp> {
    let mut files = Vec::new();
    for directory in directories {
        walk_files(directory, 0, &mut files);
    }
    files.sort();
    let mut apps = Vec::new();
    for file in files {
        if !has_extension(&file, "desktop") {
            continue;
        }
        let Ok(content) = fs::read_to_string(&file) else {
            continue;
        };
        if let Some(app) = parse_desktop_file(&file, &content, include_system_apps) {
            apps.push(app);
        }
    }
    sort_and_dedupe(apps)
}

// ── macOS ────────────────────────────────────────────────────────────────────

/// `/Applications`, the system folders and `~/Applications`.
pub fn mac_application_dirs(home: &Path) -> Vec<PathBuf> {
    let mut directories: Vec<PathBuf> = MAC_SYSTEM_APPLICATION_DIRS
        .iter()
        .copied()
        .map(PathBuf::from)
        .collect();
    directories.push(home.join("Applications"));
    dedupe_paths(directories)
}

/// Lists `.app` bundles in the given directories.
pub fn scan_mac_applications(directories: &[PathBuf]) -> Vec<InstalledApp> {
    let mut apps = Vec::new();
    for directory in directories {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.to_lowercase().ends_with(".app") || name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let is_directory = entry
                .file_type()
                .map(|file_type| file_type.is_dir() || file_type.is_symlink())
                .unwrap_or(false);
            if !is_directory {
                continue;
            }
            let title = name
                .strip_suffix(".app")
                .or_else(|| name.strip_suffix(".APP"))
                .or_else(|| name.strip_suffix(".App"))
                .unwrap_or(name.as_ref())
                .trim();
            if title.is_empty() {
                continue;
            }
            let source = path.to_string_lossy().to_string();
            apps.push(InstalledApp {
                id: app_id(&source),
                title: title.to_string(),
                path: source,
            });
        }
    }
    sort_and_dedupe(apps)
}

// ── Windows ──────────────────────────────────────────────────────────────────

/// Per-user and machine-wide Start Menu program folders.
pub fn windows_start_menu_dirs(
    appdata: Option<&Path>,
    program_data: Option<&Path>,
) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(appdata) = appdata {
        directories.push(
            appdata
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Some(program_data) = program_data {
        directories.push(
            program_data
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    dedupe_paths(directories)
}

fn is_http_url(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// True when a shortcut target is a real app rather than docs/installer/web.
pub fn windows_target_is_launchable(target: &str) -> bool {
    let trimmed = target.trim();
    if trimmed.is_empty() || is_http_url(trimmed) {
        return false;
    }
    let normalized = trimmed.replace('/', "\\").to_ascii_lowercase();
    if normalized.contains("uninstall") || normalized.contains("unins") || normalized.contains("msiexec") {
        return false;
    }
    let extension = Path::new(trimmed)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    !NON_APP_TARGET_EXTENSIONS.contains(&extension.as_str())
}

/// `.url` files are internet shortcuts; Steam/Epic use custom protocols, which
/// must stay, while plain website shortcuts are documentation.
pub fn windows_url_content_is_launchable(content: &str) -> bool {
    for line in content.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.starts_with("url=") {
            continue;
        }
        let value = trimmed[4..].trim();
        return !is_http_url(value);
    }
    true
}

fn printable_candidate(character: char) -> bool {
    character == ' ' || character == '\\' || character == '/' || character.is_alphanumeric()
        || matches!(character, ':' | '.' | '-' | '_' | '(' | ')' | '[' | ']' | '#' | '&' | '+')
}

fn push_candidate(candidates: &mut Vec<String>, current: &mut String) {
    let candidate = current.trim().to_string();
    current.clear();
    if candidate.len() >= 4 {
        candidates.push(candidate);
    }
}

/// Best-effort target extraction from a Windows `.lnk`.
///
/// Shell links are a binary format; instead of claiming full MS-SHLLINK
/// support, this scans printable ASCII and UTF-16LE runs (both appear in real
/// shortcuts) and prefers the longest path ending in `.exe`.
pub fn read_windows_lnk_hint(bytes: &[u8]) -> Option<String> {
    let mut candidates = Vec::new();

    // UTF-16LE runs.
    let mut current = String::new();
    let mut index = 0;
    while index + 1 < bytes.len() {
        let unit = u16::from_le_bytes([bytes[index], bytes[index + 1]]);
        if unit == 0 {
            push_candidate(&mut candidates, &mut current);
        } else if let Some(character) = char::from_u32(unit as u32) {
            if printable_candidate(character) {
                current.push(character);
            } else {
                push_candidate(&mut candidates, &mut current);
            }
        } else {
            push_candidate(&mut candidates, &mut current);
        }
        index += 2;
    }
    push_candidate(&mut candidates, &mut current);

    // ASCII runs.
    let mut current = String::new();
    for &byte in bytes {
        let character = byte as char;
        if (0x20..=0x7e).contains(&byte) {
            current.push(character);
        } else {
            push_candidate(&mut candidates, &mut current);
        }
    }
    push_candidate(&mut candidates, &mut current);

    let mut best: Option<&str> = None;
    for candidate in &candidates {
        let lower = candidate.to_ascii_lowercase();
        let is_exe = lower.ends_with(".exe") || lower.ends_with(".exe\"");
        if is_exe && !windows_target_is_launchable(candidate) {
            continue;
        }
        let better = match best {
            None => true,
            Some(previous) => {
                let previous_is_exe = previous.to_ascii_lowercase().ends_with(".exe");
                (is_exe && !previous_is_exe)
                    || (is_exe == previous_is_exe && candidate.len() > previous.len())
            }
        };
        if better {
            best = Some(candidate.as_str());
        }
    }
    best.map(|candidate| candidate.to_string())
}

/// Scans Start Menu folders for launchable `.lnk` / `.url` shortcuts.
pub fn scan_windows_shortcuts(
    directories: &[PathBuf],
    include_system_apps: bool,
) -> Vec<InstalledApp> {
    let mut files = Vec::new();
    for directory in directories {
        walk_files(directory, 0, &mut files);
    }
    files.sort();
    let mut apps = Vec::new();
    for file in files {
        let is_shortcut = has_extension(&file, "lnk") || has_extension(&file, "url");
        if !is_shortcut {
            continue;
        }
        if !include_system_apps {
            let ignored_folder = file
                .parent()
                .and_then(Path::file_name)
                .map(|name| is_ignored_windows_folder(&name.to_string_lossy()))
                .unwrap_or(false);
            if ignored_folder {
                continue;
            }
        }
        let path_string = file.to_string_lossy().to_string();
        let title = derive_app_title(&path_string);
        if title.is_empty() || title.starts_with('.') {
            continue;
        }
        if !include_system_apps && is_ignored_app_name(&title) {
            continue;
        }

        if has_extension(&file, "url") {
            if let Ok(content) = fs::read_to_string(&file) {
                if !windows_url_content_is_launchable(&content) {
                    continue;
                }
            }
        } else if let Ok(bytes) = fs::read(&file) {
            if let Some(target) = read_windows_lnk_hint(&bytes) {
                if !windows_target_is_launchable(&target) {
                    continue;
                }
            }
        }

        apps.push(InstalledApp {
            id: app_id(&path_string),
            title,
            path: path_string,
        });
    }
    sort_and_dedupe(apps)
}

// ── Shared ───────────────────────────────────────────────────────────────────

/// De-duplicates by lowercased path and sorts case-insensitively by title.
pub fn sort_and_dedupe(apps: Vec<InstalledApp>) -> Vec<InstalledApp> {
    let mut seen = HashSet::new();
    let mut apps: Vec<InstalledApp> = apps
        .into_iter()
        .filter(|app| seen.insert(app.path.to_lowercase()))
        .collect();
    apps.sort_by(|left, right| {
        left.title
            .to_lowercase()
            .cmp(&right.title.to_lowercase())
            .then_with(|| left.title.cmp(&right.title))
            .then_with(|| left.path.cmp(&right.path))
    });
    apps
}

/// Platform dispatcher used by `get-installed-apps`.
pub fn scan_installed_apps(include_system_apps: bool) -> Vec<InstalledApp> {
    #[cfg(target_os = "linux")]
    {
        scan_linux_applications(&linux_application_dirs(), include_system_apps)
    }
    #[cfg(target_os = "macos")]
    {
        match dirs::home_dir() {
            Some(home) => scan_mac_applications(&mac_application_dirs(&home)),
            None => Vec::new(),
        }
    }
    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
        let program_data = std::env::var_os("ProgramData").map(PathBuf::from);
        scan_windows_shortcuts(
            &windows_start_menu_dirs(appdata.as_deref(), program_data.as_deref()),
            include_system_apps,
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = include_system_apps;
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const BASIC_DESKTOP: &str = "[Desktop Entry]\n\
Type=Application\n\
Name=Firefox\n\
Exec=/usr/lib/firefox/firefox %u\n\
Icon=firefox\n";

    #[test]
    fn app_ids_are_deterministic_and_distinct() {
        assert_eq!(app_id("/usr/share/applications/a.desktop"), app_id("/usr/share/applications/a.desktop"));
        assert_ne!(app_id("/a"), app_id("/b"));
        assert!(app_id("/a").starts_with("app-"));
        assert_eq!(app_id("/a").len(), 20);
    }

    #[test]
    fn derive_title_strips_known_extensions() {
        assert_eq!(derive_app_title("/Applications/Arc.app"), "Arc");
        assert_eq!(derive_app_title("C:\\Menu\\Slack.lnk"), "Slack");
        assert_eq!(derive_app_title("/usr/bin/code"), "code");
        assert_eq!(derive_app_title("/x/.hidden"), ".hidden");
    }

    #[test]
    fn desktop_entry_parses_the_entry_group_only() {
        let content = format!(
            "# comment\n[Desktop Action new]\nName=New Window\nExec=x\n\n{BASIC_DESKTOP}"
        );
        let entry = parse_desktop_entry(&content);
        assert_eq!(entry.name.as_deref(), Some("Firefox"));
        assert_eq!(entry.exec.as_deref(), Some("/usr/lib/firefox/firefox %u"));
        assert_eq!(entry.entry_type.as_deref(), Some("Application"));
        assert!(!entry.no_display);
        assert!(!entry.hidden);
    }

    #[test]
    fn desktop_entry_parses_flags_and_localized_names() {
        let entry = parse_desktop_entry(
            "[Desktop Entry]\nType=Application\nName[fr]=Feu\nName=Fire\nNoDisplay=true\nHidden = true\nTerminal=1\n",
        );
        assert_eq!(entry.name.as_deref(), Some("Fire"));
        assert_eq!(entry.localized_name.as_deref(), Some("Feu"));
        assert!(entry.no_display);
        assert!(entry.hidden);
        assert!(entry.terminal);
    }

    #[test]
    fn desktop_visibility_honours_no_display_hidden_and_try_exec() {
        let path = Path::new("/apps/firefox.desktop");
        let entry = parse_desktop_entry(BASIC_DESKTOP);
        assert!(desktop_entry_to_app(&entry, path, true, false).is_some());

        let mut hidden = entry.clone();
        hidden.hidden = true;
        assert!(desktop_entry_to_app(&hidden, path, true, true).is_none());

        let mut no_display = entry.clone();
        no_display.no_display = true;
        assert!(desktop_entry_to_app(&no_display, path, true, false).is_none());
        assert!(desktop_entry_to_app(&no_display, path, true, true).is_some());

        let mut try_exec = entry.clone();
        try_exec.try_exec = Some("/usr/bin/firefox".to_string());
        assert!(desktop_entry_to_app(&try_exec, path, false, false).is_none());
        assert!(desktop_entry_to_app(&try_exec, path, true, false).is_some());
    }

    #[test]
    fn desktop_exec_is_cleaned_and_resolved() {
        assert_eq!(
            strip_exec_field_codes("/usr/bin/app --flag %U %f %% done"),
            "/usr/bin/app --flag % done"
        );
        assert_eq!(
            exec_program("\"C:\\Program Files\\App\\app.exe\" --open %U"),
            Some("C:\\Program Files\\App\\app.exe".to_string())
        );
        assert_eq!(
            exec_program("env FOO=bar /usr/bin/app %F"),
            Some("/usr/bin/app".to_string())
        );
        assert_eq!(exec_program("%F"), None);
    }

    #[test]
    fn desktop_app_uses_name_and_hashed_id() {
        let entry = parse_desktop_entry(BASIC_DESKTOP);
        let app = desktop_entry_to_app(&entry, Path::new("/apps/firefox.desktop"), true, false)
            .expect("app");
        assert_eq!(app.title, "Firefox");
        assert_eq!(app.path, "/usr/lib/firefox/firefox");
        assert_eq!(app.id, app_id("/apps/firefox.desktop"));
    }

    #[test]
    fn linux_scan_reads_a_fixture_directory() {
        let directory = TempDir::new().expect("tempdir");
        let applications = directory.path().join("applications");
        fs::create_dir_all(&applications).expect("dir");
        fs::write(applications.join("firefox.desktop"), BASIC_DESKTOP).expect("write");
        fs::write(
            applications.join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=/bin/true\nNoDisplay=true\n",
        )
        .expect("write");
        fs::write(
            applications.join("link.desktop"),
            "[Desktop Entry]\nType=Link\nName=Website\nURL=https://example.com\n",
        )
        .expect("write");
        fs::write(
            applications.join("code.desktop"),
            "[Desktop Entry]\nType=Application\nName=Code\nExec=code --new-window\nTryExec=definitely-not-a-real-binary-covenant\n",
        )
        .expect("write");

        let apps = scan_linux_applications(&[applications.clone()], false);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].title, "Firefox");

        let all = scan_linux_applications(&[applications], true);
        assert!(all.iter().any(|app| app.title == "Hidden"));
    }

    #[test]
    fn xdg_directories_are_deduplicated_and_include_user_and_system_roots() {
        let directories = linux_application_dirs_from(
            Some(Path::new("/home/me")),
            Some(Path::new("/home/me/.local/share")),
            Some("/usr/local/share:/usr/share:/usr/share"),
        );
        assert!(directories.contains(&PathBuf::from("/home/me/.local/share/applications")));
        assert!(directories.contains(&PathBuf::from("/usr/local/share/applications")));
        assert!(directories.contains(&PathBuf::from("/usr/share/applications")));
        assert_eq!(
            directories
                .iter()
                .filter(|directory| directory.ends_with("applications"))
                .count(),
            3
        );
    }

    #[test]
    fn mac_application_dirs_include_the_user_folder() {
        let directories = mac_application_dirs(Path::new("/Users/me"));
        assert!(directories.contains(&PathBuf::from("/Applications")));
        assert!(directories.contains(&PathBuf::from("/System/Applications/Utilities")));
        assert!(directories.contains(&PathBuf::from("/Users/me/Applications")));
    }

    #[test]
    fn mac_scan_lists_app_bundles_only() {
        let directory = TempDir::new().expect("tempdir");
        fs::create_dir_all(directory.path().join("Arc.app")).expect("dir");
        fs::create_dir_all(directory.path().join("Notes.txt")).expect("dir");
        fs::write(directory.path().join("Loose.app"), b"not a bundle").expect("write");

        let apps = scan_mac_applications(&[directory.path().to_path_buf()]);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].title, "Arc");
        assert!(apps[0].path.ends_with("Arc.app"));
    }

    #[test]
    fn windows_start_menu_dirs_are_derived_from_the_environment() {
        let directories = windows_start_menu_dirs(
            Some(Path::new("C:\\Users\\me\\AppData\\Roaming")),
            Some(Path::new("C:\\ProgramData")),
        );
        assert_eq!(directories.len(), 2);
        assert!(directories[0].to_string_lossy().contains("Start Menu"));
        assert!(directories[0].ends_with("Programs"));
    }

    #[test]
    fn lnk_hint_prefers_utf16_exe_targets() {
        let target = "C:\\Program Files\\Covenant\\covenant.exe";
        let mut bytes = Vec::new();
        for unit in target.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(&[0, 0]);
        bytes.extend_from_slice(&[0x01, 0x02, 0x03, 0x04]);
        let hint = read_windows_lnk_hint(&bytes).expect("hint");
        assert_eq!(hint, target);
    }

    #[test]
    fn windows_launchability_filters_docs_installers_and_websites() {
        assert!(windows_target_is_launchable("C:\\Apps\\game.exe"));
        assert!(windows_target_is_launchable("steam://rungameid/123"));
        assert!(!windows_target_is_launchable("https://example.com"));
        assert!(!windows_target_is_launchable("C:\\App\\readme.pdf"));
        assert!(!windows_target_is_launchable("C:\\App\\uninstall.exe"));
        assert!(!windows_target_is_launchable("C:\\App\\setup.msi"));
        assert!(!windows_target_is_launchable(""));
    }

    #[test]
    fn windows_url_shortcuts_keep_custom_protocols() {
        assert!(!windows_url_content_is_launchable("URL=https://example.com\n"));
        assert!(!windows_url_content_is_launchable("[InternetShortcut]\nURL=http://x\n"));
        assert!(windows_url_content_is_launchable("URL=steam://rungameid/1\n"));
        assert!(windows_url_content_is_launchable("[InternetShortcut]\n"));
    }

    #[test]
    fn ignored_names_match_whole_words_and_phrases() {
        for title in [
            "Uninstall Firefox",
            "README",
            "User Guide",
            "Release Notes",
            "Getting Started with X",
            "Spotify Documentation",
        ] {
            assert!(is_ignored_app_name(title), "{title} should be ignored");
        }
        for title in ["Firefox", "Visual Studio Code", "Removable Disk", "Supportive App"] {
            assert!(!is_ignored_app_name(title), "{title} should be kept");
        }
    }

    #[test]
    fn ignored_windows_folders_are_exact_and_case_insensitive() {
        assert!(is_ignored_windows_folder("Accessories"));
        assert!(is_ignored_windows_folder("WINDOWS SYSTEM"));
        assert!(!is_ignored_windows_folder("Games"));
    }

    #[test]
    fn sorting_is_case_insensitive_and_dedupes_paths() {
        let apps = vec![
            InstalledApp {
                id: "1".to_string(),
                title: "zeta".to_string(),
                path: "/Apps/Zeta.app".to_string(),
            },
            InstalledApp {
                id: "2".to_string(),
                title: "Alpha".to_string(),
                path: "/Apps/Alpha.app".to_string(),
            },
            InstalledApp {
                id: "3".to_string(),
                title: "Zeta again".to_string(),
                path: "/apps/zeta.app".to_string(),
            },
        ];
        let sorted = sort_and_dedupe(apps);
        assert_eq!(sorted.len(), 2);
        assert_eq!(sorted[0].title, "Alpha");
        assert_eq!(sorted[1].title, "zeta");
    }
}
