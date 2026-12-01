//! Desktop integration: global accelerators and the system tray.
//!
//! The tray is implemented on Windows and macOS. Linux status-notifier support
//! would require a GTK/AppIndicator main loop that conflicts with the winit
//! event loop, so the native port ships without a tray on Linux and documents
//! the gap (the Electron build has the same limitation in several desktops).
//! Global accelerators use X11 on Linux and work without a tray.

use std::collections::HashMap;

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::runtime::TrayAction;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopEvent {
    Hotkey(u32),
    Tray(TrayAction),
}

pub struct Desktop {
    hotkeys: Option<GlobalHotKeyManager>,
    /// HotKey id → action name (`openApp`, `openTasks`, ...).
    actions: HashMap<u32, String>,
    registered: Vec<HotKey>,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    tray: Option<tray_icon::TrayIcon>,
}

impl Desktop {
    pub fn new(light_icon: bool) -> Self {
        let hotkeys = match GlobalHotKeyManager::new() {
            Ok(manager) => Some(manager),
            Err(error) => {
                tracing::warn!(%error, "global hotkeys unavailable");
                None
            }
        };
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let tray = match build_tray(light_icon) {
            Ok(tray) => Some(tray),
            Err(error) => {
                tracing::warn!(%error, "tray unavailable");
                None
            }
        };
        Self {
            hotkeys,
            actions: HashMap::new(),
            registered: Vec::new(),
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            tray,
        }
    }

    /// Registers `(action, hotkey)` pairs, returning how many succeeded.
    pub fn register(&mut self, pairs: &[(String, HotKey)]) -> usize {
        let Some(manager) = &self.hotkeys else {
            return 0;
        };
        let mut registered = 0;
        for (action, hotkey) in pairs {
            let id = hotkey.id();
            match manager.register(*hotkey) {
                Ok(()) => {
                    self.actions.insert(id, action.clone());
                    self.registered.push(*hotkey);
                    registered += 1;
                }
                Err(error) => {
                    tracing::warn!(%error, action, "hotkey rejected");
                }
            }
        }
        registered
    }

    pub fn unregister_all(&mut self) {
        self.actions.clear();
        if let Some(manager) = &self.hotkeys {
            if !self.registered.is_empty() {
                if let Err(error) = manager.unregister_all(&self.registered) {
                    tracing::warn!(%error, "failed to unregister hotkeys");
                }
            }
        }
        self.registered.clear();
    }

    pub fn poll(&self) -> Option<DesktopEvent> {
        if let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
            if event.state == HotKeyState::Pressed {
                return Some(DesktopEvent::Hotkey(event.id));
            }
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            if let Ok(event) = tray_icon::menu::MenuEvent::receiver().try_recv() {
                return tray_action_for(event.id.0.as_ref()).map(DesktopEvent::Tray);
            }
            if let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv() {
                if matches!(event, tray_icon::TrayIconEvent::Click { .. }) {
                    return Some(DesktopEvent::Tray(TrayAction::Toggle));
                }
            }
        }
        None
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn build_tray(light_icon: bool) -> Result<tray_icon::TrayIcon, Box<dyn std::error::Error>> {
    use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, TrayIconBuilder};

    let bytes = if light_icon {
        include_bytes!("../assets/tray-icon-light.png").as_slice()
    } else {
        include_bytes!("../assets/tray-icon-dark.png").as_slice()
    };
    let decoded = image::load_from_memory(bytes)?.into_rgba8();
    let (width, height) = decoded.dimensions();
    let icon = Icon::from_rgba(decoded.into_raw(), width, height)?;

    let menu = Menu::new();
    let toggle = MenuItem::with_id("toggle", "Show Covenant", true, None);
    let chat = MenuItem::with_id("chat", "Open Chat", true, None);
    let tasks = MenuItem::with_id("tasks", "Tasks", true, None);
    let notes = MenuItem::with_id("notes", "Notes", true, None);
    let paste = MenuItem::with_id("paste", "Clipboard", true, None);
    let settings = MenuItem::with_id("settings", "Settings…", true, None);
    let new_chat = MenuItem::with_id("new", "New Conversation", true, None);
    let quit = MenuItem::with_id("quit", "Quit Covenant", true, None);
    menu.append_items(&[
        &toggle,
        &PredefinedMenuItem::separator(),
        &new_chat,
        &chat,
        &tasks,
        &notes,
        &paste,
        &PredefinedMenuItem::separator(),
        &settings,
        &PredefinedMenuItem::separator(),
        &quit,
    ])?;

    Ok(TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Covenant")
        .with_icon(icon)
        .build()?)
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn tray_action_for(id: &str) -> Option<TrayAction> {
    Some(match id {
        "toggle" => TrayAction::Toggle,
        "chat" => TrayAction::OpenChat,
        "tasks" => TrayAction::OpenTasks,
        "notes" => TrayAction::OpenNotes,
        "paste" => TrayAction::OpenPaste,
        "settings" => TrayAction::OpenSettings,
        "new" => TrayAction::NewConversation,
        "quit" => TrayAction::Quit,
        _ => return None,
    })
}

/// Parses the Electron accelerator syntax the config stores (`Alt+Space`,
/// `Ctrl+Alt+Space`, `F11`, …) into a global-hotkey binding.
pub fn parse_accelerator(accelerator: &str) -> Result<HotKey, String> {
    use global_hotkey::hotkey::{Code, Modifiers};
    let mut modifiers = Modifiers::empty();
    let mut code = None;
    for raw in accelerator.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "commandorcontrol" | "cmdorctrl" => modifiers |= Modifiers::CONTROL,
            "cmd" | "command" | "super" | "meta" => modifiers |= Modifiers::SUPER,
            "alt" | "option" => modifiers |= Modifiers::ALT,
            "shift" => modifiers |= Modifiers::SHIFT,
            _ => {
                code = Some(match token.to_ascii_lowercase().as_str() {
                    "space" => Code::Space,
                    "tab" => Code::Tab,
                    "enter" | "return" => Code::Enter,
                    "escape" | "esc" => Code::Escape,
                    "up" => Code::ArrowUp,
                    "down" => Code::ArrowDown,
                    "left" => Code::ArrowLeft,
                    "right" => Code::ArrowRight,
                    "backspace" => Code::Backspace,
                    "delete" => Code::Delete,
                    "insert" => Code::Insert,
                    "home" => Code::Home,
                    "end" => Code::End,
                    "pageup" => Code::PageUp,
                    "pagedown" => Code::PageDown,
                    "comma" => Code::Comma,
                    "period" => Code::Period,
                    "slash" => Code::Slash,
                    "semicolon" => Code::Semicolon,
                    "quote" => Code::Quote,
                    "minus" => Code::Minus,
                    "equal" => Code::Equal,
                    "bracketleft" => Code::BracketLeft,
                    "bracketright" => Code::BracketRight,
                    other => {
                        if let Some(number) = other.strip_prefix('f') {
                            if let Ok(index) = number.parse::<u8>() {
                                return match index {
                                    1 => Ok(HotKey::new(Some(modifiers), Code::F1)),
                                    2 => Ok(HotKey::new(Some(modifiers), Code::F2)),
                                    3 => Ok(HotKey::new(Some(modifiers), Code::F3)),
                                    4 => Ok(HotKey::new(Some(modifiers), Code::F4)),
                                    5 => Ok(HotKey::new(Some(modifiers), Code::F5)),
                                    6 => Ok(HotKey::new(Some(modifiers), Code::F6)),
                                    7 => Ok(HotKey::new(Some(modifiers), Code::F7)),
                                    8 => Ok(HotKey::new(Some(modifiers), Code::F8)),
                                    9 => Ok(HotKey::new(Some(modifiers), Code::F9)),
                                    10 => Ok(HotKey::new(Some(modifiers), Code::F10)),
                                    11 => Ok(HotKey::new(Some(modifiers), Code::F11)),
                                    12 => Ok(HotKey::new(Some(modifiers), Code::F12)),
                                    _ => Err(format!("Unsupported function key: {token}")),
                                };
                            }
                        }
                        let mut chars = other.chars();
                        match (chars.next(), chars.next()) {
                            (Some(ch), None) if ch.is_ascii_alphanumeric() => {
                                let upper = ch.to_ascii_uppercase();
                                return parse_letter(upper, modifiers)
                                    .ok_or_else(|| format!("Unsupported key: {token}"));
                            }
                            _ => return Err(format!("Unsupported key: {token}")),
                        }
                    }
                });
            }
        }
    }
    let Some(code) = code else {
        return Err(format!("No key in accelerator: {accelerator}"));
    };
    Ok(HotKey::new(Some(modifiers), code))
}

fn parse_letter(letter: char, modifiers: global_hotkey::hotkey::Modifiers) -> Option<HotKey> {
    use global_hotkey::hotkey::{Code, HotKey};
    let code = match letter {
        'A' => Code::KeyA, 'B' => Code::KeyB, 'C' => Code::KeyC, 'D' => Code::KeyD,
        'E' => Code::KeyE, 'F' => Code::KeyF, 'G' => Code::KeyG, 'H' => Code::KeyH,
        'I' => Code::KeyI, 'J' => Code::KeyJ, 'K' => Code::KeyK, 'L' => Code::KeyL,
        'M' => Code::KeyM, 'N' => Code::KeyN, 'O' => Code::KeyO, 'P' => Code::KeyP,
        'Q' => Code::KeyQ, 'R' => Code::KeyR, 'S' => Code::KeyS, 'T' => Code::KeyT,
        'U' => Code::KeyU, 'V' => Code::KeyV, 'W' => Code::KeyW, 'X' => Code::KeyX,
        'Y' => Code::KeyY, 'Z' => Code::KeyZ,
        '0' => Code::Digit0, '1' => Code::Digit1, '2' => Code::Digit2, '3' => Code::Digit3,
        '4' => Code::Digit4, '5' => Code::Digit5, '6' => Code::Digit6, '7' => Code::Digit7,
        '8' => Code::Digit8, '9' => Code::Digit9,
        _ => return None,
    };
    Some(HotKey::new(Some(modifiers), code))
}

impl Desktop {
    pub fn action_for(&self, id: u32) -> Option<&str> {
        self.actions.get(&id).map(String::as_str)
    }
}
