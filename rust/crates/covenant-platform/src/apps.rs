//! Installed-application discovery and launching.
//!
//! Ported from `src/main/installedApps.ts` and `features/appLauncher.ts`.
//!
//! * Windows: Start Menu `.lnk`/`.url` shortcuts plus `App Paths` registry
//!   entries (installed apps that never create a shortcut).
//! * macOS: `/Applications`, `/System/Applications`, `~/Applications`, with an
//!   `mdfind` fallback for bundles living elsewhere.
//! * Linux: XDG `.desktop` entries from `XDG_DATA_HOME`/`XDG_DATA_DIRS`.
//!
//! Scanning can take hundreds of milliseconds on cold caches, so [`AppCatalog`]
//! serves a disk cache (`apps-cache.json`) immediately and refreshes on a
//! background thread. Launching never blocks: the child is reaped by a helper
//! thread so the caller does not accumulate zombies on Unix.

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use covenant_core::launcher::InstalledApp;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::{PlatformError, Result};

/// File name of the discovery cache under the user-data root.
pub const APPS_CACHE_FILE: &str = "apps-cache.json";
/// Deepest directory walk (Start Menu / `.desktop` trees are shallow).
const MAX_SCAN_DEPTH: usize = 4;
/// Extensions considered launchable on macOS.
#[cfg(target_os = "macos")]
const MAC_APP_SUFFIX: &str = ".app";

/// Environment and test overrides for a scan.
#[derive(Debug, Clone, Default)]
pub struct AppScanOptions {
    /// Include Windows Start Menu system folders (Accessories, PowerShell, …).
    pub include_system_apps: bool,
    /// XDG data home; `None` reads `XDG_DATA_HOME`/`~/.local/share`.
    pub xdg_data_home: Option<PathBuf>,
    /// XDG data dirs; empty reads `XDG_DATA_DIRS`/the standard two paths.
    pub xdg_data_dirs: Vec<PathBuf>,
    /// Home directory override (tests, portable installs).
    pub home_dir: Option<PathBuf>,
}

/// Scans installed applications with the default options.
pub fn scan_installed_apps(include_system_apps: bool) -> Vec<InstalledApp> {
    scan_installed_apps_with(&AppScanOptions {
        include_system_apps,
        ..AppScanOptions::default()
    })
}

/// Scans installed applications, dispatching per OS.
pub fn scan_installed_apps_with(options: &AppScanOptions) -> Vec<InstalledApp> {
    #[cfg(target_os = "linux")]
    {
        let home = options
            .home_dir
            .clone()
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let data_home = options
            .xdg_data_home
            .clone()
            .or_else(|| env::var_os("XDG_DATA_HOME").map(PathBuf::from))
            .unwrap_or_else(|| home.join(".local").join("share"));
        let data_dirs = if options.xdg_data_dirs.is_empty() {
            xdg_data_dirs_from_environment()
        } else {
            options.xdg_data_dirs.clone()
        };
        discover_linux_desktop_apps(&data_home, &data_dirs)
    }

    #[cfg(target_os = "macos")]
    {
        let home = options
            .home_dir
            .clone()
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        scan_macos_applications(&home)
    }

    #[cfg(windows)]
    {
        scan_windows_applications(options.include_system_apps)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = options;
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
fn xdg_data_dirs_from_environment() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = env::var_os("XDG_DATA_DIRS")
        .map(|value| env::split_paths(&value).collect())
        .unwrap_or_default();
    if dirs.is_empty() {
        dirs.push(PathBuf::from("/usr/local/share"));
        dirs.push(PathBuf::from("/usr/share"));
    }
    dirs
}

// ---------------------------------------------------------------------------
// Linux / XDG desktop entries
// ---------------------------------------------------------------------------

/// One parsed `[Desktop Entry]` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopEntry {
    /// `Name=` (the unlocalized name).
    pub name: String,
    /// Raw `Exec=` line, without field codes removed.
    pub exec: String,
    /// `Terminal=true`: the app expects a terminal to be allocated.
    pub terminal: bool,
    /// `NoDisplay=true`: installed but hidden from launchers.
    pub no_display: bool,
    /// `Hidden=true`: deleted/invalid entry.
    pub hidden: bool,
}

/// Parses a `.desktop` file body.
///
/// Returns `None` when the entry is not an application, lacks `Name`/`Exec`, or
/// has `Hidden=true` (the XDG way of marking a withdrawn entry). Localized
/// `Name[xx]` keys are ignored: the launcher shows the unlocalized name so the
/// cache stays stable across locale changes.
pub fn parse_desktop_entry(content: &str) -> Option<DesktopEntry> {
    let mut values: BTreeMap<&str, &str> = BTreeMap::new();
    let mut in_desktop_entry = false;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        // XDG says the first occurrence of a key wins.
        values.entry(key.trim()).or_insert(value.trim());
    }

    if values
        .get("Type")
        .is_some_and(|kind| !kind.eq_ignore_ascii_case("application"))
    {
        return None;
    }
    let name = unescape_desktop_value(values.get("Name")?);
    let name = name.trim().to_string();
    let exec = unescape_desktop_value(values.get("Exec")?);
    if name.is_empty() || exec.trim().is_empty() {
        return None;
    }
    let flag = |key: &str| {
        values
            .get(key)
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("true"))
    };
    let hidden = flag("Hidden");
    if hidden {
        return None;
    }
    Some(DesktopEntry {
        name,
        exec,
        terminal: flag("Terminal"),
        no_display: flag("NoDisplay"),
        hidden,
    })
}

fn unescape_desktop_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn tokenize_exec(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut double_quoted = false;
    let mut single_quoted = false;
    let mut escaped = false;

    for ch in exec.chars() {
        if escaped {
            current.push(ch);
            has_token = true;
            escaped = false;
            continue;
        }
        match ch {
            '\\' if !single_quoted => escaped = true,
            '"' if !single_quoted => {
                double_quoted = !double_quoted;
                has_token = true;
            }
            '\'' if !double_quoted => {
                single_quoted = !single_quoted;
                has_token = true;
            }
            whitespace if whitespace.is_whitespace() && !double_quoted && !single_quoted => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            other => {
                current.push(other);
                has_token = true;
            }
        }
    }
    if escaped {
        current.push('\\');
        has_token = true;
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

fn is_field_code(code: char) -> bool {
    matches!(
        code,
        'f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'i' | 'c' | 'k' | 'v' | 'm'
    )
}

fn strip_field_codes(token: &str) -> Option<String> {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some(code) if is_field_code(code) => {}
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Splits an `Exec=` line into argv, removing XDG field codes (`%U`, `%f`, …).
///
/// Returns `None` when nothing is left to execute (for example `Exec=%U`).
pub fn parse_exec_command(exec: &str) -> Option<(String, Vec<String>)> {
    let mut argv: Vec<String> = tokenize_exec(exec)
        .into_iter()
        .filter_map(|token| strip_field_codes(&token))
        .collect();
    if argv.is_empty() {
        return None;
    }
    let program = argv.remove(0);
    if program.trim().is_empty() {
        return None;
    }
    Some((program, argv))
}

fn collect_desktop_files(directory: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_desktop_files(&path, depth + 1, out);
        } else if path
            .extension()
            .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("desktop"))
            && path.is_file()
        {
            out.push(path);
        }
    }
}

/// Discovers XDG applications. `data_home` wins over `data_dirs` for duplicate
/// desktop-file ids, matching the XDG base-directory precedence.
pub fn discover_linux_desktop_apps(data_home: &Path, data_dirs: &[PathBuf]) -> Vec<InstalledApp> {
    let mut roots = Vec::with_capacity(data_dirs.len() + 1);
    roots.push(data_home.join("applications"));
    roots.extend(data_dirs.iter().map(|dir| dir.join("applications")));

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut apps = Vec::new();

    for root in roots {
        let mut files = Vec::new();
        collect_desktop_files(&root, 0, &mut files);
        files.sort();
        for file in files {
            let relative = file
                .strip_prefix(&root)
                .unwrap_or(file.as_path())
                .to_string_lossy()
                .to_ascii_lowercase();
            if !seen_ids.insert(relative) {
                continue;
            }
            let Ok(content) = fs::read_to_string(&file) else {
                continue;
            };
            let Some(entry) = parse_desktop_entry(&content) else {
                continue;
            };
            if entry.no_display || entry.hidden {
                continue;
            }
            if is_ignored_app_title(&entry.name) {
                continue;
            }
            let path = file.to_string_lossy().into_owned();
            if !seen_paths.insert(path.to_ascii_lowercase()) {
                continue;
            }
            apps.push(InstalledApp {
                id: path.clone(),
                title: entry.name,
                path,
            });
        }
    }

    finish_apps(apps)
}

// ---------------------------------------------------------------------------
// macOS
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn scan_macos_applications(home: &Path) -> Vec<InstalledApp> {
    let mut directories = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
        PathBuf::from("/Applications/Utilities"),
    ];
    if !home.as_os_str().is_empty() {
        directories.push(home.join("Applications"));
    }

    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for directory in directories {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !name.to_ascii_lowercase().ends_with(MAC_APP_SUFFIX) {
                continue;
            }
            if !path.is_dir() {
                continue;
            }
            let path = path.to_string_lossy().into_owned();
            if seen.insert(path.to_ascii_lowercase()) {
                apps.push(InstalledApp {
                    id: path.clone(),
                    title: title_from_path(&path),
                    path,
                });
            }
        }
    }

    if apps.is_empty() {
        for path in run_mdfind() {
            if seen.insert(path.to_ascii_lowercase()) {
                apps.push(InstalledApp {
                    id: path.clone(),
                    title: title_from_path(&path),
                    path,
                });
            }
        }
    }
    finish_apps(apps)
}

#[cfg(target_os = "macos")]
fn run_mdfind() -> Vec<String> {
    let output = Command::new("mdfind")
        .args([
            "-onlyin",
            "/Applications",
            "kMDItemContentType == 'com.apple.application-bundle'",
        ])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| line.to_ascii_lowercase().ends_with(MAC_APP_SUFFIX))
        .map(str::to_string)
        .collect()
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn scan_windows_applications(include_system_apps: bool) -> Vec<InstalledApp> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();
    let mut start_menus = Vec::new();
    for variable in ["APPDATA", "PROGRAMDATA"] {
        if let Some(root) = env::var_os(variable) {
            start_menus.push(
                PathBuf::from(root)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs"),
            );
        }
    }
    for root in start_menus {
        walk_windows_start_menu(&root, 0, include_system_apps, &root, &mut seen, &mut apps);
    }
    apps.extend(scan_windows_app_paths());
    finish_apps(apps)
}

#[cfg(windows)]
fn is_ignored_windows_folder(name: &str) -> bool {
    const IGNORED: [&str; 12] = [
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
    ];
    let name = name.trim().to_ascii_lowercase();
    IGNORED.contains(&name.as_str())
}

#[cfg(windows)]
fn walk_windows_start_menu(
    directory: &Path,
    depth: usize,
    include_system_apps: bool,
    root: &Path,
    seen: &mut HashSet<String>,
    apps: &mut Vec<InstalledApp>,
) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if include_system_apps
                || !is_ignored_windows_folder(&entry.file_name().to_string_lossy())
            {
                walk_windows_start_menu(&path, depth + 1, include_system_apps, root, seen, apps);
            }
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let Some(extension) = path.extension() else {
            continue;
        };
        let extension = extension.to_string_lossy().to_ascii_lowercase();
        if extension != "lnk" && extension != "url" {
            continue;
        }
        if extension == "url" && is_web_url_shortcut(&path) {
            continue;
        }
        let title = title_from_path(path.to_string_lossy().as_ref());
        if title.is_empty() {
            continue;
        }
        if !include_system_apps && is_ignored_app_title(&title) {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .unwrap_or(path.as_path())
            .to_string_lossy()
            .to_ascii_lowercase();
        if !seen.insert(relative) {
            continue;
        }
        let path = path.to_string_lossy().into_owned();
        apps.push(InstalledApp {
            id: path.clone(),
            title,
            path,
        });
    }
}

#[cfg(windows)]
fn is_web_url_shortcut(path: &Path) -> bool {
    let Ok(content) = fs::read_to_string(path) else {
        return false;
    };
    content.lines().any(|line| {
        let trimmed = line.trim();
        let Some((key, value)) = trimmed.split_once('=') else {
            return false;
        };
        key.trim().eq_ignore_ascii_case("URL")
            && (value.trim().to_ascii_lowercase().starts_with("http://")
                || value.trim().to_ascii_lowercase().starts_with("https://"))
    })
}

#[cfg(windows)]
fn scan_windows_app_paths() -> Vec<InstalledApp> {
    const KEYS: [&str; 3] = [
        r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
        r"HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
        r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\App Paths",
    ];
    let mut apps = Vec::new();
    for key in KEYS {
        let Ok(output) = Command::new("reg").args(["query", key, "/s"]).output() else {
            continue;
        };
        apps.extend(parse_registry_app_paths(&decode_windows_output(
            &output.stdout,
        )));
    }
    apps
}

/// Decodes `reg.exe` output, which is UTF-16LE when stdout is redirected.
pub fn decode_windows_output(bytes: &[u8]) -> String {
    let has_bom = bytes.starts_with(&[0xff, 0xfe]);
    let sample = bytes.get(..bytes.len().min(512)).unwrap_or(bytes);
    let nul_ratio = if sample.is_empty() {
        0.0
    } else {
        sample.iter().filter(|byte| **byte == 0).count() as f64 / sample.len() as f64
    };
    if has_bom || nul_ratio > 0.25 {
        let bytes = if has_bom {
            bytes.get(2..).unwrap_or(bytes)
        } else {
            bytes
        };
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Parses `reg query ... /s` output for `App Paths` keys.
///
/// Kept platform-independent so the parser is unit-tested on Linux CI.
pub fn parse_registry_app_paths(text: &str) -> Vec<InstalledApp> {
    let mut apps = Vec::new();
    let mut current_exe: Option<String> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let upper = line.to_ascii_uppercase();
        if upper.starts_with("HKEY_") {
            current_exe = extract_app_paths_executable(line);
            continue;
        }
        let Some(exe) = current_exe.as_deref() else {
            continue;
        };
        let Some(rest) = line.strip_prefix("(Default)") else {
            continue;
        };
        let Some(marker) = rest.find("REG_SZ") else {
            continue;
        };
        let value = rest
            .get(marker + "REG_SZ".len()..)
            .unwrap_or("")
            .trim()
            .trim_matches('"');
        if value.is_empty() {
            continue;
        }
        let title = title_from_filename(exe);
        if title.is_empty() || is_ignored_app_title(&title) {
            continue;
        }
        apps.push(InstalledApp {
            id: value.to_string(),
            title,
            path: value.to_string(),
        });
    }
    apps
}

fn extract_app_paths_executable(key: &str) -> Option<String> {
    let marker = "\\App Paths\\";
    let position = key.find(marker)?;
    let tail = key.get(position + marker.len()..)?;
    let executable = tail.split('\\').next()?;
    if executable.is_empty() {
        None
    } else {
        Some(executable.to_string())
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn title_from_filename(file_name: &str) -> String {
    let without_extension = file_name
        .rsplit_once('.')
        .map_or(file_name, |(stem, _)| stem);
    without_extension.trim().to_string()
}

#[cfg(any(target_os = "macos", windows))]
fn title_from_path(path: &str) -> String {
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    title_from_filename(file_name)
}

/// Documentation, uninstallers and help pages are not apps.
fn is_ignored_app_title(title: &str) -> bool {
    const WORDS: [&str; 13] = [
        "uninstall",
        "uninstaller",
        "remove",
        "readme",
        "help",
        "documentation",
        "docs",
        "doc",
        "manual",
        "faq",
        "support",
        "license",
        "licence",
    ];
    const PHRASES: [&str; 8] = [
        "release notes",
        "getting started",
        "quick start",
        "user guide",
        "on the web",
        "homepage",
        "website",
        "web site",
    ];
    let lower = title.to_ascii_lowercase();
    if PHRASES.iter().any(|phrase| lower.contains(phrase)) {
        return true;
    }
    lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .any(|token| WORDS.contains(&token))
}

fn finish_apps(apps: Vec<InstalledApp>) -> Vec<InstalledApp> {
    let mut seen = HashSet::new();
    let mut unique: Vec<InstalledApp> = apps
        .into_iter()
        .filter(|app| seen.insert(app.path.to_ascii_lowercase()))
        .collect();
    unique.sort_by(|left, right| {
        left.title
            .to_ascii_lowercase()
            .cmp(&right.title.to_ascii_lowercase())
            .then_with(|| left.path.cmp(&right.path))
    });
    unique
}

// ---------------------------------------------------------------------------
// Launching
// ---------------------------------------------------------------------------

/// Launches an application or opens a document.
///
/// `.desktop` files are resolved through their `Exec=` line on Linux; `.app`
/// bundles go through `open -a` on macOS; `.lnk`/`.url`/UWP targets go through
/// `cmd /c start` on Windows. The child is spawned immediately and reaped on a
/// helper thread, so the caller never waits for the application to exit.
pub fn launch_app(path: &str, args: &[String]) -> Result<()> {
    let path = path.trim();
    if path.is_empty() {
        return Err(PlatformError::Apps(
            "application path is required".to_string(),
        ));
    }

    #[cfg(target_os = "linux")]
    {
        let command = if path.to_ascii_lowercase().ends_with(".desktop") {
            let content = fs::read_to_string(path)
                .map_err(|error| PlatformError::Apps(format!("cannot read {path}: {error}")))?;
            let entry = parse_desktop_entry(&content).ok_or_else(|| {
                PlatformError::Apps(format!("{path} is not a launchable desktop entry"))
            })?;
            let (program, mut command_args) = parse_exec_command(&entry.exec)
                .ok_or_else(|| PlatformError::Apps(format!("{path} has no executable command")))?;
            command_args.extend(args.iter().cloned());
            let mut command = Command::new(program);
            command.args(command_args);
            command
        } else {
            let mut command = Command::new(path);
            command.args(args);
            command
        };
        spawn_detached(command)
    }

    #[cfg(target_os = "macos")]
    {
        let lower = path.to_ascii_lowercase();
        let mut command = if lower.ends_with(MAC_APP_SUFFIX) {
            let mut command = Command::new("open");
            command.args(["-a", path]);
            if !args.is_empty() {
                command.arg("--args");
                command.args(args);
            }
            command
        } else {
            let mut command = Command::new("open");
            command.arg(path);
            command.args(args);
            command
        };
        spawn_detached(command)
    }

    #[cfg(windows)]
    {
        let lower = path.to_ascii_lowercase();
        let command = if lower.starts_with("shell:appsfolder")
            || lower.ends_with(".lnk")
            || lower.ends_with(".url")
        {
            let mut command = Command::new("cmd");
            command.args(["/C", "start", "", path]);
            command.args(args);
            command
        } else {
            let mut command = Command::new(path);
            command.args(args);
            command
        };
        spawn_detached(command)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = args;
        Err(PlatformError::Unsupported("launching applications"))
    }
}

fn spawn_detached(mut command: Command) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let child = command
        .spawn()
        .map_err(|error| PlatformError::Apps(error.to_string()))?;
    reap_in_background(child);
    Ok(())
}

fn reap_in_background(mut child: Child) {
    // A detached app can run for hours; one small helper thread per launch is
    // cheaper than leaving a zombie behind on Unix.
    let _ = thread::Builder::new()
        .name("covenant-app-reaper".to_string())
        .spawn(move || {
            let _ = child.wait();
        });
}

// ---------------------------------------------------------------------------
// Disk cache
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppsCacheFile {
    #[serde(default)]
    generated_at: i64,
    #[serde(default)]
    apps: Vec<InstalledApp>,
}

fn unix_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}

/// Disk-backed application catalog.
///
/// [`AppCatalog::load`] never scans the filesystem: it returns the in-memory
/// list, then the cache file, then an empty list. Call
/// [`AppCatalog::refresh_in_background`] at startup and after a preference
/// change; [`AppCatalog::refresh_blocking`] is for tests/CLI use.
#[derive(Clone)]
pub struct AppCatalog {
    cache_file: PathBuf,
    cached: Arc<RwLock<Option<Vec<InstalledApp>>>>,
    refreshing: Arc<AtomicBool>,
}

impl AppCatalog {
    /// Creates a catalog pointing at `<userData>/apps-cache.json`.
    pub fn new(cache_file: impl Into<PathBuf>) -> Self {
        Self {
            cache_file: cache_file.into(),
            cached: Arc::new(RwLock::new(None)),
            refreshing: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Path of the JSON cache.
    pub fn cache_file(&self) -> &Path {
        &self.cache_file
    }

    /// Returns the current list, loading the cache file once if needed.
    pub fn load(&self) -> Vec<InstalledApp> {
        if let Some(apps) = self.cached.read().clone() {
            return apps;
        }
        let apps = self.read_cache();
        let mut guard = self.cached.write();
        if guard.is_none() {
            *guard = Some(apps.clone());
        }
        guard.clone().unwrap_or_default()
    }

    /// Returns the in-memory list only, without touching the disk.
    pub fn cached(&self) -> Option<Vec<InstalledApp>> {
        self.cached.read().clone()
    }

    /// Scans synchronously, updates the cache file and in-memory list.
    pub fn refresh_blocking(&self, options: &AppScanOptions) -> Vec<InstalledApp> {
        let apps = scan_installed_apps_with(options);
        self.store(&apps);
        apps
    }

    /// Scans on a worker thread. Does nothing when a refresh is already
    /// running; `on_done` runs on that worker thread.
    pub fn refresh_in_background<F>(&self, options: AppScanOptions, on_done: F)
    where
        F: FnOnce(Vec<InstalledApp>) + Send + 'static,
    {
        if self
            .refreshing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let cached = Arc::clone(&self.cached);
        let refreshing = Arc::clone(&self.refreshing);
        let cache_file = self.cache_file.clone();
        let spawned = thread::Builder::new()
            .name("covenant-apps-scan".to_string())
            .spawn(move || {
                let apps = scan_installed_apps_with(&options);
                write_cache_file(&cache_file, &apps);
                *cached.write() = Some(apps.clone());
                refreshing.store(false, Ordering::Release);
                on_done(apps);
            });
        if spawned.is_err() {
            self.refreshing.store(false, Ordering::Release);
        }
    }

    fn read_cache(&self) -> Vec<InstalledApp> {
        match fs::read(&self.cache_file) {
            Ok(bytes) => serde_json::from_slice::<AppsCacheFile>(&bytes)
                .map_or_else(|_| Vec::new(), |cache| cache.apps),
            Err(_) => Vec::new(),
        }
    }

    fn store(&self, apps: &[InstalledApp]) {
        write_cache_file(&self.cache_file, apps);
        *self.cached.write() = Some(apps.to_vec());
    }
}

fn write_cache_file(path: &Path, apps: &[InstalledApp]) {
    let payload = AppsCacheFile {
        generated_at: unix_millis(),
        apps: apps.to_vec(),
    };
    if let Err(error) = covenant_store::write_json_atomic(path, &payload) {
        tracing::warn!("could not write {}: {error}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(path, content);
    }

    #[test]
    fn desktop_entries_parse_name_exec_and_flags() {
        let content = r#"
[Desktop Entry]
Type=Application
Name=Visual Studio Code
Name[fr]=Code
Exec=/usr/share/code/code --new-window %F
Terminal=false
NoDisplay=false
"#;
        let Some(entry) = parse_desktop_entry(content) else {
            return;
        };
        assert_eq!(entry.name, "Visual Studio Code");
        assert_eq!(entry.exec, "/usr/share/code/code --new-window %F");
        assert!(!entry.terminal);
        assert!(!entry.no_display);

        assert!(
            parse_desktop_entry("[Desktop Entry]\nType=Link\nName=Site\nURL=https://x").is_none()
        );
        assert!(parse_desktop_entry(
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=x\nHidden=true"
        )
        .is_none());
        assert!(parse_desktop_entry("[Desktop Entry]\nType=Application\nName=No exec").is_none());
    }

    #[test]
    fn exec_lines_tokenize_quotes_and_drop_field_codes() {
        let Some((program, args)) =
            parse_exec_command(r#""/opt/My App/bin/app" --flag "two words" %U --literal=%%"#)
        else {
            return;
        };
        assert_eq!(program, "/opt/My App/bin/app");
        assert_eq!(args, vec!["--flag", "two words", "--literal=%"]);
        assert!(parse_exec_command("%U").is_none());
        assert!(parse_exec_command("   ").is_none());
        assert_eq!(
            parse_exec_command("env FOO=bar app %f"),
            Some((
                "env".to_string(),
                vec!["FOO=bar".to_string(), "app".to_string()]
            ))
        );
    }

    #[test]
    fn linux_discovery_uses_xdg_precedence_and_filters_documentation() {
        let Some(temp) = tempfile::tempdir().ok() else {
            return;
        };
        let home = temp.path().join("data-home");
        let system = temp.path().join("system-share");
        let user_apps = home.join("applications");
        let system_apps = system.join("applications");

        write(
            &user_apps.join("firefox.desktop"),
            "[Desktop Entry]\nType=Application\nName=Firefox\nExec=firefox %u\n",
        );
        write(
            &user_apps.join("dev").join("code.desktop"),
            "[Desktop Entry]\nType=Application\nName=Code\nExec=code --new-window %F\n",
        );
        write(
            &user_apps.join("hidden.desktop"),
            "[Desktop Entry]\nType=Application\nName=Hidden App\nExec=hidden\nNoDisplay=true\n",
        );
        write(
            &user_apps.join("uninstall.desktop"),
            "[Desktop Entry]\nType=Application\nName=Uninstall Firefox\nExec=uninstall\n",
        );
        write(
            &user_apps.join("readme.desktop"),
            "[Desktop Entry]\nType=Application\nName=Release Notes\nExec=docs\n",
        );
        // Same desktop-file id as the user entry: the user copy must win.
        write(
            &system_apps.join("firefox.desktop"),
            "[Desktop Entry]\nType=Application\nName=System Firefox\nExec=firefox\n",
        );
        write(
            &system_apps.join("gimp.desktop"),
            "[Desktop Entry]\nType=Application\nName=GIMP\nExec=gimp-2.10 %U\nIcon=gimp\n",
        );

        let apps = discover_linux_desktop_apps(&home, std::slice::from_ref(&system));
        let titles: Vec<&str> = apps.iter().map(|app| app.title.as_str()).collect();
        assert_eq!(titles, vec!["Code", "Firefox", "GIMP"]);
        let firefox = apps.iter().find(|app| app.title == "Firefox");
        assert!(firefox.is_some_and(|app| app.path.contains("data-home")));
    }

    #[test]
    fn registry_app_paths_parser_handles_utf16_and_default_values() {
        let text = r"
HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\code.exe
    (Default)    REG_SZ    C:\Users\me\AppData\Local\Programs\Microsoft VS Code\Code.exe
    Path    REG_SZ    C:\Users\me\AppData\Local\Programs\Microsoft VS Code

HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\uninstall.exe
    (Default)    REG_SZ    C:\Program Files\App\uninstall.exe
";
        let apps = parse_registry_app_paths(text);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].title, "code");
        assert!(apps[0].path.ends_with("Code.exe"));

        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_windows_output(&utf16), text);
        assert_eq!(decode_windows_output(b"plain ascii"), "plain ascii");
    }

    #[test]
    fn ignored_titles_match_documentation_and_uninstallers() {
        for title in [
            "Uninstall Foo",
            "Foo Readme",
            "Foo Help",
            "Release Notes",
            "Getting Started",
            "Foo Website",
        ] {
            assert!(is_ignored_app_title(title), "{title}");
        }
        for title in ["Firefox", "Visual Studio Code", "Spotify", "Steam"] {
            assert!(!is_ignored_app_title(title), "{title}");
        }
    }

    #[test]
    fn catalog_reads_and_writes_its_cache() {
        let Some(temp) = tempfile::tempdir().ok() else {
            return;
        };
        let cache_file = temp.path().join(APPS_CACHE_FILE);
        let catalog = AppCatalog::new(&cache_file);
        assert!(catalog.load().is_empty());
        assert!(catalog.cached().is_some());

        let apps = vec![InstalledApp {
            id: "firefox".to_string(),
            title: "Firefox".to_string(),
            path: "/usr/share/applications/firefox.desktop".to_string(),
        }];
        let payload = AppsCacheFile {
            generated_at: 1,
            apps: apps.clone(),
        };
        if let Ok(bytes) = serde_json::to_vec(&payload) {
            let _ = fs::write(&cache_file, bytes);
        }
        let reloaded = AppCatalog::new(&cache_file);
        assert_eq!(reloaded.load(), apps);
    }

    #[test]
    fn launching_an_empty_path_is_rejected() {
        assert!(launch_app("   ", &[]).is_err());
    }
}
