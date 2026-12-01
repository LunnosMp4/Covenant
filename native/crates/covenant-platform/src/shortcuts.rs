//! Electron global-accelerator parsing, canonicalization and conflict checks.
//!
//! The settings UI stores human-readable accelerators (`Alt+Space`,
//! `CommandOrControl+Shift+K`, …) exactly like the Electron app. This module
//! implements the subset the app actually uses, plus the keys users can record
//! (`src/renderer/src/settings/shortcutRecorder.tsx`):
//!
//! * modifiers: `CommandOrControl`, `Ctrl`/`Control`, `Alt`/`Option`, `Shift`,
//!   `Super`, `Cmd`/`Command` (macOS Command, or Meta on other platforms);
//! * keys: letters, digits, `F1`–`F24`, `Space`, `Tab`, `Enter`/`Return`,
//!   `Escape`/`Esc`, editing/navigation keys, the arrows and punctuation;
//! * shifted punctuation (`?`, `{`, `"`, …) is normalized to its physical key
//!   plus `Shift`, which is what a global-hotkey backend needs.
//!
//! Parsing is case-insensitive. [`Accelerator::format`] produces the canonical
//! spelling, so conflict detection and storage never depend on capitalization.
//!
//! Conversion to `global_hotkey::HotKey` lives behind the `hotkey` feature
//! (enabled by default). The parser and every test compile without the
//! desktop backend.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Platform-specific resolution of `CommandOrControl` and `Cmd`/`Super`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostPlatform {
    Windows,
    MacOs,
    Linux,
}

impl HostPlatform {
    /// The platform this binary was compiled for.
    pub const fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            HostPlatform::Windows
        }
        #[cfg(target_os = "macos")]
        {
            HostPlatform::MacOs
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            HostPlatform::Linux
        }
    }
}

/// `Cmd` versus `Super`: both map to the Meta key, but the original spelling is
/// kept so the settings UI round-trips what the user recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MetaModifier {
    Command,
    Super,
}

/// Modifiers as written in the accelerator string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ShortcutModifiers {
    pub command_or_control: bool,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: Option<MetaModifier>,
}

impl ShortcutModifiers {
    pub fn is_empty(&self) -> bool {
        !self.command_or_control && !self.control && !self.alt && !self.shift && self.meta.is_none()
    }

    /// Resolves the OS-independent spelling into actual modifier flags.
    pub fn resolve(self, platform: HostPlatform) -> ResolvedModifiers {
        ResolvedModifiers {
            control: self.control
                || (self.command_or_control && platform != HostPlatform::MacOs),
            alt: self.alt,
            shift: self.shift,
            meta: self.meta.is_some()
                || (self.command_or_control && platform == HostPlatform::MacOs),
        }
    }
}

/// Concrete modifier state for one platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ResolvedModifiers {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
}

/// The non-modifier part of an accelerator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AcceleratorKey {
    /// `A`–`Z`, `0`–`9` (canonical uppercase for letters).
    Character(char),
    /// `F1`–`F24`.
    Function(u8),
    Space,
    Tab,
    Enter,
    Escape,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    /// Unshifted US-layout punctuation. `+` is rendered as `Plus` because the
    /// accelerator separator is `+`.
    Punctuation(char),
    CapsLock,
    NumLock,
    PrintScreen,
    Pause,
    ContextMenu,
    MediaPlayPause,
    MediaNextTrack,
    MediaPreviousTrack,
    VolumeUp,
    VolumeDown,
    VolumeMute,
}

impl AcceleratorKey {
    /// Canonical token used by [`Accelerator::format`].
    pub fn token(self) -> String {
        match self {
            AcceleratorKey::Character(character) => character.to_string(),
            AcceleratorKey::Function(number) => format!("F{number}"),
            AcceleratorKey::Space => "Space".to_string(),
            AcceleratorKey::Tab => "Tab".to_string(),
            AcceleratorKey::Enter => "Enter".to_string(),
            AcceleratorKey::Escape => "Escape".to_string(),
            AcceleratorKey::Backspace => "Backspace".to_string(),
            AcceleratorKey::Delete => "Delete".to_string(),
            AcceleratorKey::Insert => "Insert".to_string(),
            AcceleratorKey::Home => "Home".to_string(),
            AcceleratorKey::End => "End".to_string(),
            AcceleratorKey::PageUp => "PageUp".to_string(),
            AcceleratorKey::PageDown => "PageDown".to_string(),
            AcceleratorKey::ArrowUp => "Up".to_string(),
            AcceleratorKey::ArrowDown => "Down".to_string(),
            AcceleratorKey::ArrowLeft => "Left".to_string(),
            AcceleratorKey::ArrowRight => "Right".to_string(),
            AcceleratorKey::Punctuation('+') => "Plus".to_string(),
            AcceleratorKey::Punctuation(character) => character.to_string(),
            AcceleratorKey::CapsLock => "Capslock".to_string(),
            AcceleratorKey::NumLock => "Numlock".to_string(),
            AcceleratorKey::PrintScreen => "PrintScreen".to_string(),
            AcceleratorKey::Pause => "Pause".to_string(),
            AcceleratorKey::ContextMenu => "ContextMenu".to_string(),
            AcceleratorKey::MediaPlayPause => "MediaPlayPause".to_string(),
            AcceleratorKey::MediaNextTrack => "MediaNextTrack".to_string(),
            AcceleratorKey::MediaPreviousTrack => "MediaPreviousTrack".to_string(),
            AcceleratorKey::VolumeUp => "VolumeUp".to_string(),
            AcceleratorKey::VolumeDown => "VolumeDown".to_string(),
            AcceleratorKey::VolumeMute => "VolumeMute".to_string(),
        }
    }

    /// Compact macOS keycap label used by the optional symbol display.
    fn mac_symbol(self) -> String {
        match self {
            AcceleratorKey::ArrowUp => "↑".to_string(),
            AcceleratorKey::ArrowDown => "↓".to_string(),
            AcceleratorKey::ArrowLeft => "←".to_string(),
            AcceleratorKey::ArrowRight => "→".to_string(),
            AcceleratorKey::Enter => "↩".to_string(),
            AcceleratorKey::Escape => "⎋".to_string(),
            AcceleratorKey::Backspace => "⌫".to_string(),
            AcceleratorKey::Delete => "⌦".to_string(),
            AcceleratorKey::Tab => "⇥".to_string(),
            AcceleratorKey::Space => "Space".to_string(),
            other => other.token(),
        }
    }
}

/// A fully parsed accelerator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Accelerator {
    pub modifiers: ShortcutModifiers,
    pub key: AcceleratorKey,
}

/// Why an accelerator string was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AcceleratorError {
    #[error("the shortcut is empty")]
    Empty,
    #[error("the shortcut has no key")]
    MissingKey,
    #[error("the shortcut has more than one key")]
    MultipleKeys,
    #[error("unknown shortcut key `{0}`")]
    UnknownKey(String),
    #[error("modifier `{0}` is repeated")]
    DuplicateModifier(String),
    #[error("modifier `{0}` must come before the key")]
    ModifierAfterKey(String),
}

struct ParsedKey {
    key: AcceleratorKey,
    /// A shifted glyph such as `?` implies `Shift`.
    shift: bool,
}

fn set_command_or_control(modifiers: &mut ShortcutModifiers) -> bool {
    let already = modifiers.command_or_control;
    modifiers.command_or_control = true;
    already
}

fn set_control(modifiers: &mut ShortcutModifiers) -> bool {
    let already = modifiers.control;
    modifiers.control = true;
    already
}

fn set_alt(modifiers: &mut ShortcutModifiers) -> bool {
    let already = modifiers.alt;
    modifiers.alt = true;
    already
}

fn set_shift(modifiers: &mut ShortcutModifiers) -> bool {
    let already = modifiers.shift;
    modifiers.shift = true;
    already
}

fn set_command(modifiers: &mut ShortcutModifiers) -> bool {
    let already = modifiers.meta == Some(MetaModifier::Command);
    modifiers.meta = Some(MetaModifier::Command);
    already
}

fn set_super(modifiers: &mut ShortcutModifiers) -> bool {
    let already = modifiers.meta == Some(MetaModifier::Super);
    modifiers.meta = Some(MetaModifier::Super);
    already
}

fn modifier_token(token: &str) -> Option<fn(&mut ShortcutModifiers) -> bool> {
    let setter: fn(&mut ShortcutModifiers) -> bool = match token.to_ascii_lowercase().as_str() {
        "commandorcontrol" | "cmdorctrl" => set_command_or_control,
        "ctrl" | "control" => set_control,
        "alt" | "option" => set_alt,
        "shift" => set_shift,
        "cmd" | "command" => set_command,
        "super" | "meta" | "win" | "windows" => set_super,
        _ => return None,
    };
    Some(setter)
}

fn parse_key_token(token: &str) -> Option<ParsedKey> {
    let lower = token.to_ascii_lowercase();
    match lower.as_str() {
        "space" | "spacebar" => Some(ParsedKey { key: AcceleratorKey::Space, shift: false }),
        "tab" => Some(ParsedKey { key: AcceleratorKey::Tab, shift: false }),
        "enter" | "return" => Some(ParsedKey { key: AcceleratorKey::Enter, shift: false }),
        "escape" | "esc" => Some(ParsedKey { key: AcceleratorKey::Escape, shift: false }),
        "backspace" => Some(ParsedKey { key: AcceleratorKey::Backspace, shift: false }),
        "delete" | "del" => Some(ParsedKey { key: AcceleratorKey::Delete, shift: false }),
        "insert" | "ins" => Some(ParsedKey { key: AcceleratorKey::Insert, shift: false }),
        "home" => Some(ParsedKey { key: AcceleratorKey::Home, shift: false }),
        "end" => Some(ParsedKey { key: AcceleratorKey::End, shift: false }),
        "pageup" | "pgup" => Some(ParsedKey { key: AcceleratorKey::PageUp, shift: false }),
        "pagedown" | "pgdn" => Some(ParsedKey { key: AcceleratorKey::PageDown, shift: false }),
        "up" | "arrowup" => Some(ParsedKey { key: AcceleratorKey::ArrowUp, shift: false }),
        "down" | "arrowdown" => Some(ParsedKey { key: AcceleratorKey::ArrowDown, shift: false }),
        "left" | "arrowleft" => Some(ParsedKey { key: AcceleratorKey::ArrowLeft, shift: false }),
        "right" | "arrowright" => Some(ParsedKey { key: AcceleratorKey::ArrowRight, shift: false }),
        "capslock" => Some(ParsedKey { key: AcceleratorKey::CapsLock, shift: false }),
        "numlock" => Some(ParsedKey { key: AcceleratorKey::NumLock, shift: false }),
        "printscreen" | "printscreenkey" => {
            Some(ParsedKey { key: AcceleratorKey::PrintScreen, shift: false })
        }
        "pause" => Some(ParsedKey { key: AcceleratorKey::Pause, shift: false }),
        "contextmenu" => Some(ParsedKey { key: AcceleratorKey::ContextMenu, shift: false }),
        "mediaplaypause" => Some(ParsedKey { key: AcceleratorKey::MediaPlayPause, shift: false }),
        "medianexttrack" | "medianext" => {
            Some(ParsedKey { key: AcceleratorKey::MediaNextTrack, shift: false })
        }
        "mediaprevioustrack" | "mediaprevious" => Some(ParsedKey {
            key: AcceleratorKey::MediaPreviousTrack,
            shift: false,
        }),
        "volumeup" => Some(ParsedKey { key: AcceleratorKey::VolumeUp, shift: false }),
        "volumedown" => Some(ParsedKey { key: AcceleratorKey::VolumeDown, shift: false }),
        "volumemute" => Some(ParsedKey { key: AcceleratorKey::VolumeMute, shift: false }),
        "plus" => Some(ParsedKey { key: AcceleratorKey::Punctuation('+'), shift: false }),
        "comma" => Some(ParsedKey { key: AcceleratorKey::Punctuation(','), shift: false }),
        "period" => Some(ParsedKey { key: AcceleratorKey::Punctuation('.'), shift: false }),
        "slash" => Some(ParsedKey { key: AcceleratorKey::Punctuation('/'), shift: false }),
        "semicolon" => Some(ParsedKey { key: AcceleratorKey::Punctuation(';'), shift: false }),
        "quote" | "apostrophe" => {
            Some(ParsedKey { key: AcceleratorKey::Punctuation('\''), shift: false })
        }
        "bracketleft" => Some(ParsedKey { key: AcceleratorKey::Punctuation('['), shift: false }),
        "bracketright" => Some(ParsedKey { key: AcceleratorKey::Punctuation(']'), shift: false }),
        "backslash" => Some(ParsedKey { key: AcceleratorKey::Punctuation('\\'), shift: false }),
        "backquote" | "grave" => {
            Some(ParsedKey { key: AcceleratorKey::Punctuation('`'), shift: false })
        }
        "minus" => Some(ParsedKey { key: AcceleratorKey::Punctuation('-'), shift: false }),
        "equal" => Some(ParsedKey { key: AcceleratorKey::Punctuation('='), shift: false }),
        _ => parse_key_character(token),
    }
}

fn parse_key_character(token: &str) -> Option<ParsedKey> {
    let mut characters = token.chars();
    let character = characters.next()?;
    if characters.next().is_some() {
        return parse_function_key(token);
    }

    if character.is_ascii_alphabetic() {
        return Some(ParsedKey {
            key: AcceleratorKey::Character(character.to_ascii_uppercase()),
            shift: false,
        });
    }
    if character.is_ascii_digit() {
        return Some(ParsedKey {
            key: AcceleratorKey::Character(character),
            shift: false,
        });
    }
    if let Some(base) = shifted_punctuation(character) {
        if base == '+' {
            return Some(ParsedKey { key: AcceleratorKey::Punctuation('+'), shift: false });
        }
        return Some(ParsedKey {
            key: AcceleratorKey::Punctuation(base),
            shift: true,
        });
    }
    if is_base_punctuation(character) {
        return Some(ParsedKey {
            key: AcceleratorKey::Punctuation(character),
            shift: false,
        });
    }
    None
}

fn parse_function_key(token: &str) -> Option<ParsedKey> {
    let mut characters = token.chars();
    if characters.next()?.to_ascii_uppercase() != 'F' {
        return None;
    }
    let range: String = characters.collect();
    if range.is_empty() || !range.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    let number = range.parse::<u8>().ok()?;
    if !(1..=24).contains(&number) {
        return None;
    }
    Some(ParsedKey {
        key: AcceleratorKey::Function(number),
        shift: false,
    })
}

fn is_base_punctuation(character: char) -> bool {
    matches!(
        character,
        '`' | '-' | '=' | '[' | ']' | '\\' | ';' | '\'' | ',' | '.' | '/' | '+'
    )
}

/// Shifted US-layout glyph → unshifted physical key.
fn shifted_punctuation(character: char) -> Option<char> {
    Some(match character {
        '!' => '1',
        '@' => '2',
        '#' => '3',
        '$' => '4',
        '%' => '5',
        '^' => '6',
        '&' => '7',
        '*' => '8',
        '(' => '9',
        ')' => '0',
        '_' => '-',
        '+' => '+',
        '{' => '[',
        '}' => ']',
        '|' => '\\',
        ':' => ';',
        '"' => '\'',
        '<' => ',',
        '>' => '.',
        '?' => '/',
        '~' => '`',
        _ => return None,
    })
}

impl Accelerator {
    /// Parses and validates an Electron accelerator.
    pub fn parse(input: &str) -> Result<Self, AcceleratorError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(AcceleratorError::Empty);
        }

        let segments: Vec<&str> = trimmed.split('+').collect();
        // `Ctrl++` / `Alt+Shift++`: the final `+` is the key itself, not a
        // missing token. A single trailing separator (`Ctrl+`) stays invalid.
        let plus_key = segments.len() >= 3 && segments.last().map(|part| part.is_empty()) == Some(true);
        let tokens: Vec<&str> = segments
            .iter()
            .filter(|segment| !segment.is_empty())
            .copied()
            .collect();
        if tokens.is_empty() {
            return Err(AcceleratorError::Empty);
        }

        let mut modifiers = ShortcutModifiers::default();
        let mut key: Option<AcceleratorKey> = None;
        let mut extra_shift = false;

        for token in tokens {
            if let Some(insert) = modifier_token(token) {
                if key.is_some() {
                    return Err(AcceleratorError::ModifierAfterKey(token.to_string()));
                }
                if insert(&mut modifiers) {
                    return Err(AcceleratorError::DuplicateModifier(token.to_string()));
                }
                continue;
            }

            if key.is_some() {
                return Err(AcceleratorError::MultipleKeys);
            }
            let parsed = parse_key_token(token)
                .ok_or_else(|| AcceleratorError::UnknownKey(token.to_string()))?;
            key = Some(parsed.key);
            extra_shift = parsed.shift;
        }

        if plus_key {
            if key.is_some() {
                return Err(AcceleratorError::MultipleKeys);
            }
            key = Some(AcceleratorKey::Punctuation('+'));
        }

        let key = key.ok_or(AcceleratorError::MissingKey)?;
        if extra_shift {
            modifiers.shift = true;
        }
        Ok(Self { modifiers, key })
    }

    /// Validates without keeping the parsed value.
    pub fn is_valid(input: &str) -> bool {
        Self::parse(input).is_ok()
    }

    /// Canonical, round-trippable spelling.
    pub fn format(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(6);
        if self.modifiers.command_or_control {
            parts.push("CommandOrControl".to_string());
        }
        if self.modifiers.control {
            parts.push("Ctrl".to_string());
        }
        if self.modifiers.alt {
            parts.push("Alt".to_string());
        }
        if self.modifiers.shift {
            parts.push("Shift".to_string());
        }
        if let Some(meta) = self.modifiers.meta {
            parts.push(match meta {
                MetaModifier::Command => "Cmd".to_string(),
                MetaModifier::Super => "Super".to_string(),
            });
        }
        parts.push(self.key.token());
        parts.join("+")
    }

    /// Platform-aware label for the settings UI.
    ///
    /// With `mac_symbols` and [`HostPlatform::MacOs`], modifiers are rendered
    /// as `⌃⌥⇧⌘` (Apple's canonical order) and arrows as keycap glyphs.
    pub fn format_display(&self, platform: HostPlatform, mac_symbols: bool) -> String {
        if platform == HostPlatform::MacOs && mac_symbols {
            let resolved = self.modifiers.resolve(platform);
            let mut label = String::new();
            if resolved.control {
                label.push('⌃');
            }
            if resolved.alt {
                label.push('⌥');
            }
            if resolved.shift {
                label.push('⇧');
            }
            if resolved.meta {
                label.push('⌘');
            }
            label.push_str(&self.key.mac_symbol());
            return label;
        }

        let mut parts: Vec<String> = Vec::with_capacity(6);
        let resolved = self.modifiers.resolve(platform);
        if resolved.control {
            parts.push("Ctrl".to_string());
        }
        if resolved.alt {
            parts.push("Alt".to_string());
        }
        if resolved.shift {
            parts.push("Shift".to_string());
        }
        if resolved.meta {
            parts.push(
                match platform {
                    HostPlatform::MacOs => "Cmd",
                    HostPlatform::Windows => "Win",
                    HostPlatform::Linux => "Super",
                }
                .to_string(),
            );
        }
        parts.push(self.key.token());
        parts.join("+")
    }

    /// True when both accelerators register the same physical chord on
    /// `platform`. Comparison is inherently case-insensitive because parsing
    /// normalizes every token.
    pub fn conflicts_with(&self, other: &Accelerator, platform: HostPlatform) -> bool {
        self.key == other.key && self.modifiers.resolve(platform) == other.modifiers.resolve(platform)
    }

    pub fn resolved(&self, platform: HostPlatform) -> ResolvedModifiers {
        self.modifiers.resolve(platform)
    }
}

impl fmt::Display for Accelerator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.format())
    }
}

impl std::str::FromStr for Accelerator {
    type Err = AcceleratorError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse(input)
    }
}

/// One pair of bindings that would fight over the same chord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutConflict {
    pub first_index: usize,
    pub second_index: usize,
    pub first_action: String,
    pub second_action: String,
    pub accelerator: String,
}

/// Reports every conflicting pair of named accelerators.
///
/// Only bindings that parse successfully are considered; invalid strings are
/// the settings UI's job to reject before they reach this function.
pub fn detect_conflicts(
    bindings: &[(&str, Accelerator)],
    platform: HostPlatform,
) -> Vec<ShortcutConflict> {
    let mut conflicts = Vec::new();
    for first in 0..bindings.len() {
        for second in (first + 1)..bindings.len() {
            let (first_action, first_accelerator) = bindings[first];
            let (second_action, second_accelerator) = bindings[second];
            if first_accelerator.conflicts_with(&second_accelerator, platform) {
                conflicts.push(ShortcutConflict {
                    first_index: first,
                    second_index: second,
                    first_action: first_action.to_string(),
                    second_action: second_action.to_string(),
                    accelerator: first_accelerator.format_display(platform, false),
                });
            }
        }
    }
    conflicts
}

/// Conflict indexes over a bare accelerator list.
pub fn find_conflicts(accelerators: &[Accelerator], platform: HostPlatform) -> Vec<(usize, usize)> {
    let mut conflicts = Vec::new();
    for first in 0..accelerators.len() {
        for second in (first + 1)..accelerators.len() {
            if accelerators[first].conflicts_with(&accelerators[second], platform) {
                conflicts.push((first, second));
            }
        }
    }
    conflicts
}

#[cfg(feature = "hotkey")]
mod hotkey_bridge {
    use super::{Accelerator, AcceleratorKey, HostPlatform};
    use global_hotkey::hotkey::{Code, HotKey, Modifiers};

    fn code_for_key(key: AcceleratorKey) -> Option<Code> {
        let code = match key {
            AcceleratorKey::Character(character) => match character {
                'A' => Code::KeyA,
                'B' => Code::KeyB,
                'C' => Code::KeyC,
                'D' => Code::KeyD,
                'E' => Code::KeyE,
                'F' => Code::KeyF,
                'G' => Code::KeyG,
                'H' => Code::KeyH,
                'I' => Code::KeyI,
                'J' => Code::KeyJ,
                'K' => Code::KeyK,
                'L' => Code::KeyL,
                'M' => Code::KeyM,
                'N' => Code::KeyN,
                'O' => Code::KeyO,
                'P' => Code::KeyP,
                'Q' => Code::KeyQ,
                'R' => Code::KeyR,
                'S' => Code::KeyS,
                'T' => Code::KeyT,
                'U' => Code::KeyU,
                'V' => Code::KeyV,
                'W' => Code::KeyW,
                'X' => Code::KeyX,
                'Y' => Code::KeyY,
                'Z' => Code::KeyZ,
                '0' => Code::Digit0,
                '1' => Code::Digit1,
                '2' => Code::Digit2,
                '3' => Code::Digit3,
                '4' => Code::Digit4,
                '5' => Code::Digit5,
                '6' => Code::Digit6,
                '7' => Code::Digit7,
                '8' => Code::Digit8,
                '9' => Code::Digit9,
                _ => return None,
            },
            AcceleratorKey::Function(1) => Code::F1,
            AcceleratorKey::Function(2) => Code::F2,
            AcceleratorKey::Function(3) => Code::F3,
            AcceleratorKey::Function(4) => Code::F4,
            AcceleratorKey::Function(5) => Code::F5,
            AcceleratorKey::Function(6) => Code::F6,
            AcceleratorKey::Function(7) => Code::F7,
            AcceleratorKey::Function(8) => Code::F8,
            AcceleratorKey::Function(9) => Code::F9,
            AcceleratorKey::Function(10) => Code::F10,
            AcceleratorKey::Function(11) => Code::F11,
            AcceleratorKey::Function(12) => Code::F12,
            AcceleratorKey::Function(13) => Code::F13,
            AcceleratorKey::Function(14) => Code::F14,
            AcceleratorKey::Function(15) => Code::F15,
            AcceleratorKey::Function(16) => Code::F16,
            AcceleratorKey::Function(17) => Code::F17,
            AcceleratorKey::Function(18) => Code::F18,
            AcceleratorKey::Function(19) => Code::F19,
            AcceleratorKey::Function(20) => Code::F20,
            AcceleratorKey::Function(21) => Code::F21,
            AcceleratorKey::Function(22) => Code::F22,
            AcceleratorKey::Function(23) => Code::F23,
            AcceleratorKey::Function(24) => Code::F24,
            AcceleratorKey::Space => Code::Space,
            AcceleratorKey::Tab => Code::Tab,
            AcceleratorKey::Enter => Code::Enter,
            AcceleratorKey::Escape => Code::Escape,
            AcceleratorKey::Backspace => Code::Backspace,
            AcceleratorKey::Delete => Code::Delete,
            AcceleratorKey::Insert => Code::Insert,
            AcceleratorKey::Home => Code::Home,
            AcceleratorKey::End => Code::End,
            AcceleratorKey::PageUp => Code::PageUp,
            AcceleratorKey::PageDown => Code::PageDown,
            AcceleratorKey::ArrowUp => Code::ArrowUp,
            AcceleratorKey::ArrowDown => Code::ArrowDown,
            AcceleratorKey::ArrowLeft => Code::ArrowLeft,
            AcceleratorKey::ArrowRight => Code::ArrowRight,
            AcceleratorKey::Punctuation('`') => Code::Backquote,
            AcceleratorKey::Punctuation('-') => Code::Minus,
            AcceleratorKey::Punctuation('=') => Code::Equal,
            AcceleratorKey::Punctuation('[') => Code::BracketLeft,
            AcceleratorKey::Punctuation(']') => Code::BracketRight,
            AcceleratorKey::Punctuation('\\') => Code::Backslash,
            AcceleratorKey::Punctuation(';') => Code::Semicolon,
            AcceleratorKey::Punctuation('\'') => Code::Quote,
            AcceleratorKey::Punctuation(',') => Code::Comma,
            AcceleratorKey::Punctuation('.') => Code::Period,
            AcceleratorKey::Punctuation('/') => Code::Slash,
            AcceleratorKey::Punctuation('+') => Code::Equal,
            AcceleratorKey::CapsLock => Code::CapsLock,
            AcceleratorKey::NumLock => Code::NumLock,
            AcceleratorKey::PrintScreen => Code::PrintScreen,
            AcceleratorKey::Pause => Code::Pause,
            AcceleratorKey::ContextMenu => Code::ContextMenu,
            AcceleratorKey::MediaPlayPause => Code::MediaPlayPause,
            AcceleratorKey::MediaNextTrack => Code::MediaTrackNext,
            AcceleratorKey::MediaPreviousTrack => Code::MediaTrackPrevious,
            AcceleratorKey::VolumeUp => Code::AudioVolumeUp,
            AcceleratorKey::VolumeDown => Code::AudioVolumeDown,
            AcceleratorKey::VolumeMute => Code::AudioVolumeMute,
            _ => return None,
        };
        Some(code)
    }

    impl Accelerator {
        /// Converts to the `global-hotkey` representation.
        ///
        /// Returns `None` only for a key the backend cannot express. Shifted
        /// punctuation and `Plus` get their physical-key `Shift` added here, so
        /// `Ctrl+?` registers the same chord the user typed.
        pub fn to_global_hotkey(&self, platform: HostPlatform) -> Option<HotKey> {
            let code = code_for_key(self.key)?;
            let resolved = self.modifiers.resolve(platform);
            let mut modifiers = Modifiers::empty();
            if resolved.control {
                modifiers |= Modifiers::CONTROL;
            }
            if resolved.alt {
                modifiers |= Modifiers::ALT;
            }
            if resolved.shift {
                modifiers |= Modifiers::SHIFT;
            }
            if resolved.meta {
                modifiers |= Modifiers::META;
            }
            // A bare `+`/shifted glyph still needs Shift to produce its symbol.
            if matches!(self.key, AcceleratorKey::Punctuation('+')) {
                modifiers |= Modifiers::SHIFT;
            }
            let mods = if modifiers.is_empty() {
                None
            } else {
                Some(modifiers)
            };
            Some(HotKey::new(mods, code))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &str) -> Accelerator {
        Accelerator::parse(input).expect("valid accelerator")
    }

    #[test]
    fn app_defaults_round_trip() {
        for input in [
            "Alt+Space",
            "Ctrl+Alt+Space",
            "Alt+T",
            "Alt+L",
            "Alt+V",
            "Alt+N",
            "Alt+C",
            "Alt+M",
            "Alt+P",
        ] {
            assert_eq!(parse(input).format(), input);
        }
    }

    #[test]
    fn parsing_is_case_insensitive_and_alias_aware() {
        let accelerator = parse("cmdorctrl+option+shift+k");
        assert_eq!(accelerator.format(), "CommandOrControl+Alt+Shift+K");
        assert_eq!(parse("control+space").format(), "Ctrl+Space");
        assert_eq!(parse("win+space").format(), "Super+Space");
        assert_eq!(parse("command+space").format(), "Cmd+Space");
        assert_eq!(parse("meta+space").format(), "Super+Space");
    }

    #[test]
    fn function_keys_are_bounded_to_f1_f24() {
        assert_eq!(parse("F1").key, AcceleratorKey::Function(1));
        assert_eq!(parse("f24").key, AcceleratorKey::Function(24));
        assert!(matches!(
            Accelerator::parse("F25"),
            Err(AcceleratorError::UnknownKey(_))
        ));
        assert!(matches!(
            Accelerator::parse("F0"),
            Err(AcceleratorError::UnknownKey(_))
        ));
    }

    #[test]
    fn named_keys_and_arrows_are_supported() {
        assert_eq!(parse("Alt+Space").key, AcceleratorKey::Space);
        assert_eq!(parse("Ctrl+Tab").key, AcceleratorKey::Tab);
        assert_eq!(parse("Ctrl+Up").key, AcceleratorKey::ArrowUp);
        assert_eq!(parse("Ctrl+ArrowDown").key, AcceleratorKey::ArrowDown);
        assert_eq!(parse("Ctrl+Return").format(), "Ctrl+Enter");
        assert_eq!(parse("Ctrl+Esc").format(), "Ctrl+Escape");
        assert_eq!(parse("Ctrl+PgDn").format(), "Ctrl+PageDown");
    }

    #[test]
    fn punctuation_keys_are_supported() {
        assert_eq!(parse("Ctrl+,").key, AcceleratorKey::Punctuation(','));
        assert_eq!(parse("Ctrl+Slash").key, AcceleratorKey::Punctuation('/'));
        assert_eq!(parse("Ctrl+;").key, AcceleratorKey::Punctuation(';'));
        assert_eq!(parse("Ctrl+`").key, AcceleratorKey::Punctuation('`'));
        assert_eq!(parse("Ctrl+\\").key, AcceleratorKey::Punctuation('\\'));
    }

    #[test]
    fn shifted_glyphs_normalize_to_the_physical_key() {
        let question = parse("Ctrl+?");
        assert_eq!(question.key, AcceleratorKey::Punctuation('/'));
        assert!(question.modifiers.shift);
        assert_eq!(question.format(), "Ctrl+Shift+/");

        let brace = parse("Ctrl+{");
        assert_eq!(brace.key, AcceleratorKey::Punctuation('['));
        assert!(brace.modifiers.shift);

        let colon = parse("Alt+:");
        assert_eq!(colon.key, AcceleratorKey::Punctuation(';'));
        assert!(colon.modifiers.shift);
    }

    #[test]
    fn plus_can_be_a_key() {
        let plus = parse("Ctrl++");
        assert_eq!(plus.key, AcceleratorKey::Punctuation('+'));
        assert_eq!(plus.format(), "Ctrl+Plus");
        assert_eq!(parse("Ctrl+Plus").key, AcceleratorKey::Punctuation('+'));
    }

    #[test]
    fn invalid_shortcuts_are_rejected() {
        assert_eq!(Accelerator::parse(""), Err(AcceleratorError::Empty));
        assert_eq!(Accelerator::parse("   "), Err(AcceleratorError::Empty));
        assert_eq!(Accelerator::parse("Ctrl+"), Err(AcceleratorError::MissingKey));
        assert_eq!(Accelerator::parse("Ctrl"), Err(AcceleratorError::MissingKey));
        assert_eq!(
            Accelerator::parse("Ctrl+K+L"),
            Err(AcceleratorError::MultipleKeys)
        );
        assert!(matches!(
            Accelerator::parse("Ctrl+Nope"),
            Err(AcceleratorError::UnknownKey(_))
        ));
        assert!(matches!(
            Accelerator::parse("Ctrl+Ctrl+K"),
            Err(AcceleratorError::DuplicateModifier(_))
        ));
        assert!(matches!(
            Accelerator::parse("K+Ctrl"),
            Err(AcceleratorError::ModifierAfterKey(_))
        ));
    }

    #[test]
    fn mac_symbols_use_the_apple_order() {
        let accelerator = parse("Alt+Shift+K");
        assert_eq!(accelerator.format_display(HostPlatform::MacOs, true), "⌥⇧K");
        assert_eq!(accelerator.format_display(HostPlatform::MacOs, false), "Alt+Shift+K");
        assert_eq!(accelerator.format_display(HostPlatform::Windows, true), "Alt+Shift+K");

        let command = parse("CommandOrControl+Shift+K");
        assert_eq!(command.format_display(HostPlatform::MacOs, true), "⇧⌘K");
        assert_eq!(command.format_display(HostPlatform::Windows, false), "Ctrl+Shift+K");
        assert_eq!(command.format_display(HostPlatform::Linux, false), "Ctrl+Shift+K");
    }

    #[test]
    fn command_or_control_resolves_per_platform() {
        let accelerator = parse("CommandOrControl+K");
        assert_eq!(
            accelerator.resolved(HostPlatform::Windows),
            ResolvedModifiers {
                control: true,
                ..ResolvedModifiers::default()
            }
        );
        assert_eq!(
            accelerator.resolved(HostPlatform::MacOs),
            ResolvedModifiers {
                meta: true,
                ..ResolvedModifiers::default()
            }
        );
    }

    #[test]
    fn conflicts_are_case_insensitive_and_platform_aware() {
        let windows_ctrl = parse("ctrl+k");
        let command_or_control = parse("CMDORCTRL+K");
        assert!(windows_ctrl.conflicts_with(&command_or_control, HostPlatform::Linux));
        assert!(windows_ctrl.conflicts_with(&command_or_control, HostPlatform::Windows));
        assert!(!windows_ctrl.conflicts_with(&command_or_control, HostPlatform::MacOs));

        let cmd = parse("Cmd+K");
        let super_key = parse("Super+K");
        assert!(cmd.conflicts_with(&super_key, HostPlatform::MacOs));
        assert!(cmd.conflicts_with(&super_key, HostPlatform::Windows));

        let shift_k = parse("Ctrl+Shift+K");
        assert!(!windows_ctrl.conflicts_with(&shift_k, HostPlatform::Linux));
    }

    #[test]
    fn conflict_lists_report_every_pair() {
        let bindings = [
            ("openApp", parse("Alt+Space")),
            ("openTasks", parse("Alt+L")),
            ("other", parse("alt+space")),
        ];
        let conflicts = detect_conflicts(&bindings, HostPlatform::Linux);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].first_action, "openApp");
        assert_eq!(conflicts[0].second_action, "other");
        assert_eq!(conflicts[0].accelerator, "Alt+Space");

        let accelerators = [parse("Alt+Space"), parse("Alt+L"), parse("Alt+Space")];
        assert_eq!(find_conflicts(&accelerators, HostPlatform::Linux), vec![(0, 2)]);
    }

    #[cfg(feature = "hotkey")]
    #[test]
    fn hotkey_conversion_matches_equivalent_spellings() {
        let first = parse("CommandOrControl+Shift+K")
            .to_global_hotkey(HostPlatform::Windows)
            .expect("hotkey");
        let second = parse("Shift+Ctrl+K")
            .to_global_hotkey(HostPlatform::Windows)
            .expect("hotkey");
        assert_eq!(first, second);
    }

    #[cfg(feature = "hotkey")]
    #[test]
    fn hotkey_conversion_covers_function_keys_and_punctuation() {
        assert!(parse("F24")
            .to_global_hotkey(HostPlatform::Linux)
            .is_some());
        assert!(parse("Alt+Space")
            .to_global_hotkey(HostPlatform::Linux)
            .is_some());
        assert!(parse("Ctrl+,")
            .to_global_hotkey(HostPlatform::Linux)
            .is_some());
        assert!(parse("Ctrl+?")
            .to_global_hotkey(HostPlatform::Linux)
            .is_some());
    }
}
