//! Global shortcuts.
//!
//! Ported from `registerShortcuts` in `src/main/windows/index.ts:872-977`.
//! The nine bindings are declared in [`covenant_core::settings::ShortcutConfig`];
//! this module parses Electron-style accelerators (`Alt+Space`,
//! `Ctrl+Alt+Space`, …) into `global-hotkey` keys and re-registers them as a
//! group. Registration failures are non-fatal: the default `Alt+Space` can be
//! taken by another app, and the app must still start with the remaining keys.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use covenant_core::settings::ShortcutConfig;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use parking_lot::RwLock;

use crate::{PlatformError, Result};

/// Number of bindings in [`ShortcutConfig`].
pub const SHORTCUT_COUNT: usize = 9;

/// How long the listener blocks before checking its stop flag.
const LISTENER_POLL: Duration = Duration::from_millis(50);

/// A command-bar action triggered by a global shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutAction {
    /// `openApp` — open the command bar.
    OpenApp,
    /// `openLastConversation` — open the chat surface.
    OpenLastConversation,
    /// `openAppTerminal` — open the terminal surface.
    OpenAppTerminal,
    /// `openTasks` — open the tasks surface.
    OpenTasks,
    /// `openPaste` — open the clipboard history (gated by paste settings).
    OpenPaste,
    /// `openNotes` — open the notes surface.
    OpenNotes,
    /// `openCode` — open the Covenant Code surface.
    OpenCode,
    /// `toggleCodeMode` — flip Code mode without changing the view.
    ToggleCodeMode,
    /// `togglePin` — show/keep the command bar pinned.
    TogglePin,
}

impl ShortcutAction {
    /// Every binding, in tray/config order.
    pub const ALL: [ShortcutAction; SHORTCUT_COUNT] = [
        ShortcutAction::OpenApp,
        ShortcutAction::OpenLastConversation,
        ShortcutAction::OpenAppTerminal,
        ShortcutAction::OpenTasks,
        ShortcutAction::OpenPaste,
        ShortcutAction::OpenNotes,
        ShortcutAction::OpenCode,
        ShortcutAction::ToggleCodeMode,
        ShortcutAction::TogglePin,
    ];

    /// Stable identifier used in logs and event payloads.
    pub const fn id(self) -> &'static str {
        match self {
            ShortcutAction::OpenApp => "open-app",
            ShortcutAction::OpenLastConversation => "open-last-conversation",
            ShortcutAction::OpenAppTerminal => "open-app-terminal",
            ShortcutAction::OpenTasks => "open-tasks",
            ShortcutAction::OpenPaste => "open-paste",
            ShortcutAction::OpenNotes => "open-notes",
            ShortcutAction::OpenCode => "open-code",
            ShortcutAction::ToggleCodeMode => "toggle-code-mode",
            ShortcutAction::TogglePin => "toggle-pin",
        }
    }
}

/// Why an accelerator could not be converted into a [`HotKey`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HotkeyParseError {
    /// The configured accelerator is blank.
    #[error("shortcut accelerator is empty")]
    Empty,
    /// A modifier token is not one we understand.
    #[error("unknown shortcut modifier '{0}'")]
    UnknownModifier(String),
    /// The key token is not one we understand.
    #[error("unknown shortcut key '{0}'")]
    UnknownKey(String),
    /// More than one non-modifier key was supplied.
    #[error("shortcut '{0}' contains more than one key")]
    MultipleKeys(String),
    /// Only modifiers were supplied.
    #[error("shortcut '{0}' has no key")]
    MissingKey(String),
}

/// A shortcut that failed to register; never fatal by itself.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{action:?} ({accelerator}): {message}")]
pub struct HotkeyRegistrationError {
    /// Which action was being bound.
    pub action: ShortcutAction,
    /// The configured accelerator.
    pub accelerator: String,
    /// Parser or OS-level reason.
    pub message: String,
}

/// Reads every accelerator from the config, keeping empty entries so the
/// caller can decide whether to skip them.
pub fn shortcuts_from_config(config: &ShortcutConfig) -> Vec<(ShortcutAction, &str)> {
    vec![
        (ShortcutAction::OpenApp, config.open_app.as_str()),
        (
            ShortcutAction::OpenLastConversation,
            config.open_last_conversation.as_str(),
        ),
        (
            ShortcutAction::OpenAppTerminal,
            config.open_app_terminal.as_str(),
        ),
        (ShortcutAction::OpenTasks, config.open_tasks.as_str()),
        (ShortcutAction::OpenPaste, config.open_paste.as_str()),
        (ShortcutAction::OpenNotes, config.open_notes.as_str()),
        (ShortcutAction::OpenCode, config.open_code.as_str()),
        (
            ShortcutAction::ToggleCodeMode,
            config.toggle_code_mode.as_str(),
        ),
        (ShortcutAction::TogglePin, config.toggle_pin.as_str()),
    ]
}

fn modifier_for(token: &str) -> Option<Modifiers> {
    match token.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(Modifiers::CONTROL),
        "alt" | "option" | "opt" => Some(Modifiers::ALT),
        "shift" => Some(Modifiers::SHIFT),
        "super" | "meta" | "cmd" | "command" | "win" | "windows" | "logo" => Some(Modifiers::META),
        "commandorcontrol" | "cmdorctrl" | "cmdorcontrol" => {
            if cfg!(target_os = "macos") {
                Some(Modifiers::META)
            } else {
                Some(Modifiers::CONTROL)
            }
        }
        _ => None,
    }
}

/// Canonical `keyboard-types::Code` name for common accelerators.
fn canonical_key_name(token: &str) -> Option<String> {
    let lower = token.trim().to_ascii_lowercase();
    let named = match lower.as_str() {
        "space" | "spacebar" => "Space",
        "tab" => "Tab",
        "enter" | "return" => "Enter",
        "escape" | "esc" => "Escape",
        "backspace" => "Backspace",
        "delete" | "del" => "Delete",
        "insert" | "ins" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" | "pgup" => "PageUp",
        "pagedown" | "pgdn" => "PageDown",
        "up" | "arrowup" => "ArrowUp",
        "down" | "arrowdown" => "ArrowDown",
        "left" | "arrowleft" => "ArrowLeft",
        "right" | "arrowright" => "ArrowRight",
        "backquote" | "grave" => "Backquote",
        "backslash" => "Backslash",
        "bracketleft" => "BracketLeft",
        "bracketright" => "BracketRight",
        "comma" => "Comma",
        "equal" => "Equal",
        "minus" | "dash" => "Minus",
        "period" | "dot" => "Period",
        "quote" | "apostrophe" => "Quote",
        "semicolon" => "Semicolon",
        "slash" => "Slash",
        "capslock" => "CapsLock",
        "numlock" => "NumLock",
        "scrolllock" => "ScrollLock",
        "printscreen" => "PrintScreen",
        "pause" => "Pause",
        "numpadadd" => "NumpadAdd",
        "numpadsubtract" => "NumpadSubtract",
        "numpadmultiply" => "NumpadMultiply",
        "numpaddivide" => "NumpadDivide",
        "numpaddecimal" => "NumpadDecimal",
        "numpadenter" => "NumpadEnter",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_string());
    }

    if let Some(number) = lower.strip_prefix("numpad") {
        if number.len() == 1 && number.as_bytes()[0].is_ascii_digit() {
            return Some(format!("Numpad{number}"));
        }
    }
    if let Some(number) = lower
        .strip_prefix('f')
        .and_then(|rest| rest.parse::<u8>().ok())
        .filter(|number| (1..=24).contains(number))
    {
        return Some(format!("F{number}"));
    }

    let mut chars = lower.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    match ch {
        'a'..='z' => Some(format!("Key{}", ch.to_ascii_uppercase())),
        '0'..='9' => Some(format!("Digit{ch}")),
        '`' => Some("Backquote".to_string()),
        '\\' => Some("Backslash".to_string()),
        '[' => Some("BracketLeft".to_string()),
        ']' => Some("BracketRight".to_string()),
        ',' => Some("Comma".to_string()),
        '=' => Some("Equal".to_string()),
        '-' => Some("Minus".to_string()),
        '.' => Some("Period".to_string()),
        '\'' => Some("Quote".to_string()),
        ';' => Some("Semicolon".to_string()),
        '/' => Some("Slash".to_string()),
        _ => None,
    }
}

/// Parses an Electron-style accelerator into a `global-hotkey` binding.
///
/// Modifiers are case-insensitive and order-independent (`"ctrl+alt+v"` works).
/// `"Plus"`/`"+"` map to `Shift+Equal`, matching a US keyboard layout. Empty
/// strings are rejected — the config normalizer keeps them for unbound
/// shortcuts and the manager skips them.
pub fn parse_accelerator(accelerator: &str) -> std::result::Result<HotKey, HotkeyParseError> {
    let trimmed = accelerator.trim();
    if trimmed.is_empty() {
        return Err(HotkeyParseError::Empty);
    }

    let tokens: Vec<&str> = trimmed.split('+').collect();
    let mut modifiers = Modifiers::empty();
    let mut key: Option<Code> = None;
    let mut shifted_plus = false;

    for (index, raw) in tokens.iter().enumerate() {
        let token = raw.trim();
        if token.is_empty() {
            // A trailing '+' is the plus key (`Ctrl++`, `Ctrl+Plus`).
            let is_trailing = index + 1 == tokens.len();
            if is_trailing && tokens.len() > 1 && key.is_none() {
                key = Some(Code::Equal);
                shifted_plus = true;
            }
            continue;
        }
        if let Some(flag) = modifier_for(token) {
            modifiers |= flag;
            continue;
        }
        if token.eq_ignore_ascii_case("plus") {
            if key.is_some() {
                return Err(HotkeyParseError::MultipleKeys(trimmed.to_string()));
            }
            key = Some(Code::Equal);
            shifted_plus = true;
            continue;
        }
        let Some(canonical) = canonical_key_name(token) else {
            return Err(HotkeyParseError::UnknownKey(token.to_string()));
        };
        let Ok(code) = canonical.parse::<Code>() else {
            return Err(HotkeyParseError::UnknownKey(token.to_string()));
        };
        if key.is_some() {
            return Err(HotkeyParseError::MultipleKeys(trimmed.to_string()));
        }
        key = Some(code);
    }

    if shifted_plus {
        modifiers |= Modifiers::SHIFT;
    }
    let Some(key) = key else {
        return Err(HotkeyParseError::MissingKey(trimmed.to_string()));
    };
    Ok(HotKey::new(Some(modifiers), key))
}

/// Owns the process-wide global shortcut registrations.
///
/// Create it on the thread that runs the platform event loop (required by
/// Windows and macOS). Dropping the manager unregisters every binding and stops
/// the listener thread.
pub struct HotkeyManager {
    manager: GlobalHotKeyManager,
    registered: Vec<HotKey>,
    dispatch: Arc<RwLock<HashMap<u32, ShortcutAction>>>,
    running: Arc<AtomicBool>,
    listener: Option<JoinHandle<()>>,
}

impl HotkeyManager {
    /// Creates the OS manager, registers `config` and starts dispatching
    /// pressed events to `on_action` (on the listener thread, so the app must
    /// forward the action to its UI/event loop).
    ///
    /// A single binding may fail (conflict with another application); the
    /// errors are logged and available from [`HotkeyManager::re_register`].
    /// Failing to create the OS manager (for example a Wayland session) is
    /// returned as [`PlatformError::Hotkey`].
    pub fn new<F>(config: &ShortcutConfig, on_action: F) -> Result<Self>
    where
        F: Fn(ShortcutAction) + Send + Sync + 'static,
    {
        let manager =
            GlobalHotKeyManager::new().map_err(|error| PlatformError::Hotkey(error.to_string()))?;
        let dispatch = Arc::new(RwLock::new(HashMap::new()));
        let running = Arc::new(AtomicBool::new(true));

        let mut hotkeys = Self {
            manager,
            registered: Vec::new(),
            dispatch: Arc::clone(&dispatch),
            running: Arc::clone(&running),
            listener: None,
        };
        for error in hotkeys.re_register(config) {
            tracing::warn!(action = error.action.id(), accelerator = %error.accelerator, "global shortcut unavailable: {}", error.message);
        }

        let on_action = Arc::new(on_action);
        let listener_dispatch = Arc::clone(&dispatch);
        let listener = thread::Builder::new()
            .name("covenant-hotkeys".to_string())
            .spawn(move || {
                while running.load(Ordering::Relaxed) {
                    match GlobalHotKeyEvent::receiver().recv_timeout(LISTENER_POLL) {
                        Ok(event) if event.state == HotKeyState::Pressed => {
                            let action = listener_dispatch.read().get(&event.id()).copied();
                            if let Some(action) = action {
                                on_action(action);
                            }
                        }
                        Ok(_) | Err(_) => {}
                    }
                }
            })
            .map_err(|error| PlatformError::Hotkey(error.to_string()))?;
        hotkeys.listener = Some(listener);
        Ok(hotkeys)
    }

    /// Unregisters everything, then registers the bindings in `config` again.
    ///
    /// Returns every failure so Settings can surface "already in use" without
    /// aborting the update.
    pub fn re_register(&mut self, config: &ShortcutConfig) -> Vec<HotkeyRegistrationError> {
        if !self.registered.is_empty() {
            match self.manager.unregister_all(&self.registered) {
                Ok(()) => {}
                Err(error) => tracing::debug!("could not unregister old shortcuts: {error}"),
            }
        }
        self.registered.clear();
        self.dispatch.write().clear();

        let mut failures = Vec::new();
        for (action, accelerator) in shortcuts_from_config(config) {
            let accelerator = accelerator.trim();
            if accelerator.is_empty() {
                continue;
            }
            let hotkey = match parse_accelerator(accelerator) {
                Ok(hotkey) => hotkey,
                Err(error) => {
                    failures.push(HotkeyRegistrationError {
                        action,
                        accelerator: accelerator.to_string(),
                        message: error.to_string(),
                    });
                    continue;
                }
            };
            match self.manager.register(hotkey) {
                Ok(()) => {
                    self.dispatch.write().insert(hotkey.id(), action);
                    self.registered.push(hotkey);
                }
                Err(error) => failures.push(HotkeyRegistrationError {
                    action,
                    accelerator: accelerator.to_string(),
                    message: error.to_string(),
                }),
            }
        }
        failures
    }

    /// Bindings currently held by the OS.
    pub fn registered(&self) -> &[HotKey] {
        &self.registered
    }

    /// Stops the listener and releases every binding.
    pub fn shutdown(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if !self.registered.is_empty() {
            match self.manager.unregister_all(&self.registered) {
                Ok(()) => {}
                Err(error) => {
                    tracing::debug!("could not unregister shortcuts on shutdown: {error}")
                }
            }
        }
        self.registered.clear();
        self.dispatch.write().clear();
        if let Some(listener) = self.listener.take() {
            if listener.join().is_err() {
                tracing::debug!("global shortcut listener thread panicked");
            }
        }
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(accelerator: &str) -> Option<HotKey> {
        parse_accelerator(accelerator).ok()
    }

    #[test]
    fn parses_the_shipped_defaults() {
        let config = ShortcutConfig::default();
        let shortcuts = shortcuts_from_config(&config);
        assert_eq!(shortcuts.len(), SHORTCUT_COUNT);
        assert_eq!(
            shortcuts
                .iter()
                .map(|(action, _)| *action)
                .collect::<Vec<_>>(),
            ShortcutAction::ALL.as_slice()
        );

        for (_, accelerator) in shortcuts {
            assert!(
                parse_ok(accelerator).is_some(),
                "default accelerator {accelerator:?} must parse"
            );
        }
        let Some(open_app) = parse_ok(&config.open_app) else {
            return;
        };
        assert_eq!(open_app.mods, Modifiers::ALT);
        assert_eq!(open_app.key, Code::Space);

        let Some(last) = parse_ok(&config.open_last_conversation) else {
            return;
        };
        assert_eq!(last.mods, Modifiers::CONTROL | Modifiers::ALT);
        assert_eq!(last.key, Code::Space);
    }

    #[test]
    fn modifiers_are_case_insensitive_and_order_independent() {
        assert!(matches!(
            parse_ok("ctrl+alt+v"),
            Some(HotKey { mods, key: Code::KeyV, .. })
                if mods == Modifiers::CONTROL | Modifiers::ALT
        ));
        assert!(matches!(
            parse_ok("Shift + Control + F5"),
            Some(HotKey { mods, key: Code::F5, .. })
                if mods == Modifiers::SHIFT | Modifiers::CONTROL
        ));
        assert!(matches!(
            parse_ok("Option+Space"),
            Some(HotKey { mods, key: Code::Space, .. }) if mods == Modifiers::ALT
        ));
    }

    #[test]
    fn named_and_punctuation_keys_resolve() {
        let cases = [
            (
                "Ctrl+Plus",
                Code::Equal,
                Modifiers::CONTROL | Modifiers::SHIFT,
            ),
            ("Ctrl++", Code::Equal, Modifiers::CONTROL | Modifiers::SHIFT),
            ("Ctrl+=", Code::Equal, Modifiers::CONTROL),
            (
                "Ctrl+Shift+Tab",
                Code::Tab,
                Modifiers::CONTROL | Modifiers::SHIFT,
            ),
            ("Ctrl+Up", Code::ArrowUp, Modifiers::CONTROL),
            ("Ctrl+PageDown", Code::PageDown, Modifiers::CONTROL),
            ("Alt+Esc", Code::Escape, Modifiers::ALT),
            ("Alt+Backquote", Code::Backquote, Modifiers::ALT),
            ("Alt+Numpad7", Code::Numpad7, Modifiers::ALT),
            ("F12", Code::F12, Modifiers::empty()),
        ];
        for (accelerator, expected_key, expected_mods) in cases {
            assert!(
                parse_ok(accelerator).is_some(),
                "{accelerator:?} should parse"
            );
            if let Some(hotkey) = parse_ok(accelerator) {
                assert_eq!(hotkey.key, expected_key, "{accelerator:?}");
                assert_eq!(hotkey.mods, expected_mods, "{accelerator:?}");
            }
        }
    }

    #[test]
    fn rejects_malformed_accelerators() {
        assert_eq!(parse_accelerator(""), Err(HotkeyParseError::Empty));
        assert_eq!(parse_accelerator("   "), Err(HotkeyParseError::Empty));
        assert_eq!(
            parse_accelerator("Alt+Space+X"),
            Err(HotkeyParseError::MultipleKeys("Alt+Space+X".to_string()))
        );
        assert_eq!(
            parse_accelerator("Ctrl+Hyper+X"),
            Err(HotkeyParseError::UnknownKey("Hyper".to_string()))
        );
        assert_eq!(
            parse_accelerator("Ctrl+Alt"),
            Err(HotkeyParseError::MissingKey("Ctrl+Alt".to_string()))
        );
        // A lone punctuation character that is not a known key.
        assert!(match parse_accelerator("Ctrl+!") {
            Err(HotkeyParseError::UnknownKey(token)) => token == "!",
            _ => false,
        });
    }

    #[test]
    fn hotkey_ids_match_the_registered_action_map_keys() {
        let config = ShortcutConfig::default();
        let mut ids = Vec::new();
        for (_, accelerator) in shortcuts_from_config(&config) {
            if let Some(hotkey) = parse_ok(accelerator) {
                ids.push(hotkey.id());
            }
        }
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), SHORTCUT_COUNT);
    }

    #[test]
    fn unbound_shortcuts_are_kept_but_skipped_by_the_manager_contract() {
        let mut config = ShortcutConfig::default();
        config.toggle_pin.clear();
        let shortcuts = shortcuts_from_config(&config);
        assert_eq!(shortcuts.len(), SHORTCUT_COUNT);
        assert_eq!(shortcuts[8].1, "");
        assert!(parse_accelerator(shortcuts[8].1).is_err());
    }
}
