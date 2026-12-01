//! Slint bridge: pushes [`AppState`] into the generated `MainWindow` and wires
//! its callbacks back into the state and the command bus.
//!
//! Rendering is dirty-flag driven: [`render`] runs from the 16 ms timer and
//! only rebuilds the models whose slice changed. Callbacks never block: every
//! one mutates the UI-thread state or sends a command, and [`flush`] forwards
//! the commands the state queued.
//!
//! TODO(ui): `Ctrl+K` (command palette) and `Tab` (terminal mode) are not
//! forwarded by `command_bar.slint`; [`crate::search::parse`] and
//! [`AppState::open_palette`] / [`AppState::toggle_mode`] implement the
//! behaviour, so only the key handler is missing.

use std::cell::RefCell;
use std::rc::Rc;

use covenant_core::protocol::{AppCommand, ConfigCommand, ConfigPatch, ToastKind, WindowCommand};
use covenant_ui::model::{chat_model, empty_toast, result_model, toast as toast_view};
use covenant_ui::MainWindow;
use slint::{CloseRequestResponse, ComponentHandle};

use crate::bus::CommandBus;
use crate::search::Route;
use crate::state::AppState;

/// Height reserved for the chat surface (`Theme.surface-body-collapsed`).
pub const SURFACE_HEIGHT: f32 = 300.0;

/// Chat placeholder.
pub const CHAT_PLACEHOLDER: &str = "What can I help you with today?";
/// Terminal placeholder.
pub const TERMINAL_PLACEHOLDER: &str = "Run a command…";

/// Applies the dirty slices to the window.
pub fn render(ui: &MainWindow, state: &mut AppState) {
    let dirty = state.take_dirty();

    if dirty.query {
        ui.set_query(slint::SharedString::from(state.query.as_str()));
    }
    if dirty.mode {
        ui.set_mode(slint::SharedString::from(state.mode.as_str()));
        ui.set_placeholder(slint::SharedString::from(match state.mode {
            crate::search::EditorMode::Ai => CHAT_PLACEHOLDER,
            crate::search::EditorMode::Terminal => TERMINAL_PLACEHOLDER,
        }));
    }
    if dirty.chat {
        let messages = state.view_messages();
        let has_transcript = !messages.is_empty();
        ui.set_messages(chat_model(&messages, covenant_store::now_ms()));
        ui.set_busy(state.busy());
        ui.set_surface_open(has_transcript);
        ui.set_surface_height(SURFACE_HEIGHT);
    }
    if dirty.results {
        ui.set_results(result_model(state.search.rows.clone()));
        ui.set_expanded(matches!(
            state.search.route,
            Route::Commands | Route::Preprompts | Route::Mentions
        ));
    }
    if dirty.status {
        ui.set_status(slint::SharedString::from(state.status.as_str()));
    }
    if dirty.toast {
        match &state.toast {
            Some(active) => {
                let kind = match active.toast.kind {
                    ToastKind::Info => "info",
                    ToastKind::Success => "success",
                    ToastKind::Error => "error",
                };
                ui.set_toast(toast_view(active.toast.message.as_str(), kind));
            }
            None => ui.set_toast(empty_toast()),
        }
    }
}

/// Forwards the commands the state queued during a callback.
pub fn flush(state: &Rc<RefCell<AppState>>, bus: &CommandBus) {
    let pending = match state.try_borrow_mut() {
        Ok(mut state) => state.take_pending(),
        Err(_) => return,
    };
    for command in pending {
        bus.send(command);
    }
}

/// Wires every `MainWindow` callback.
pub fn wire(ui: &MainWindow, bus: &CommandBus, state: &Rc<RefCell<AppState>>) {
    {
        let state = Rc::clone(state);
        ui.on_query_edited(move |text| {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.on_query_edited(text.as_str());
            }
        });
    }
    {
        let state = Rc::clone(state);
        let bus = bus.clone();
        ui.on_submit(move |_text| {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.submit(&bus);
            }
            flush(&state, &bus);
        });
    }
    {
        let state = Rc::clone(state);
        ui.on_navigate(move |direction| {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.move_selection(direction);
            }
        });
    }
    {
        let state = Rc::clone(state);
        let bus = bus.clone();
        ui.on_row_activated(move |id| {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.activate_row(id.as_str(), &bus);
            }
            flush(&state, &bus);
        });
    }
    {
        let state = Rc::clone(state);
        let bus = bus.clone();
        ui.on_toolbar_clicked(move |id| {
            toolbar(id.as_str(), &state, &bus);
            flush(&state, &bus);
        });
    }
    {
        let state = Rc::clone(state);
        let bus = bus.clone();
        ui.on_escape(move || {
            let hide = match state.try_borrow_mut() {
                Ok(mut state) => {
                    if state.busy() {
                        state.cancel_streams(&bus);
                        false
                    } else if state.palette {
                        state.palette = false;
                        state.rebuild_results();
                        false
                    } else {
                        true
                    }
                }
                Err(_) => false,
            };
            if hide {
                bus.send(AppCommand::Window(WindowCommand::Hide));
            }
        });
    }
    {
        let bus = bus.clone();
        ui.on_close_requested(move || {
            bus.send(AppCommand::Quit);
        });
    }
    {
        let state = Rc::clone(state);
        ui.on_copy_message(move |_id| {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.not_implemented(
                    "chat.copy",
                    "Clipboard access needs covenant-platform::clipboard (not ported yet).",
                );
            }
        });
    }
    {
        let state = Rc::clone(state);
        let bus = bus.clone();
        ui.on_retry_message(move |id| {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.retry(id.as_str(), &bus);
            }
            flush(&state, &bus);
        });
    }
    {
        // Expansion is owned by `ChatSurface`; the core has nothing to do.
        ui.on_toggle_reasoning(|_id| {});
    }
    {
        let bus = bus.clone();
        ui.on_open_settings(move || {
            bus.send(AppCommand::Window(WindowCommand::OpenSettings));
        });
    }

    // Window-manager close button (Alt+F4 / title-bar close).
    ui.window().on_close_requested({
        let bus = bus.clone();
        move || {
            bus.send(AppCommand::Quit);
            CloseRequestResponse::HideWindow
        }
    });
}

fn toolbar(id: &str, state: &Rc<RefCell<AppState>>, bus: &CommandBus) {
    let Ok(mut state) = state.try_borrow_mut() else {
        return;
    };
    match id {
        "stop" => state.cancel_streams(bus),
        "terminal" => state.toggle_mode(),
        "settings" => {
            bus.send(AppCommand::Window(WindowCommand::OpenSettings));
        }
        "generative" => {
            let enabled = !state.config.enable_generative_ui;
            bus.send(AppCommand::Config(ConfigCommand::Update(Box::new(
                ConfigPatch {
                    enable_generative_ui: Some(enabled),
                    ..ConfigPatch::default()
                },
            ))));
        }
        "attach" => state.not_implemented(
            "chat.attach",
            "Attachments need the file picker (covenant-platform), not ported yet.",
        ),
        "mic" => state.not_implemented(
            "chat.dictate",
            "Dictation needs the OpenAI audio endpoint (covenant-ai), not wired yet.",
        ),
        "tasks" => {
            state.not_implemented("tasks.open", "The tasks popup is not ported to Slint yet.")
        }
        "notes" => state.not_implemented(
            "notes.open",
            "The notes surface is not ported to Slint yet.",
        ),
        "paste" => state.not_implemented(
            "paste.open-manager",
            "The paste-manager window is not ported to Slint yet.",
        ),
        "code" => state.not_implemented("code.open", "Covenant Code is not ported to Slint yet."),
        other => tracing::debug!(other, "unknown toolbar button"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::EditorMode;
    use covenant_core::protocol::WindowCommand;
    use covenant_store::StoreDocument;

    fn state() -> AppState {
        AppState::new(
            covenant_core::config::AppConfig::default(),
            StoreDocument::default(),
            Vec::new(),
            Vec::new(),
        )
    }

    #[test]
    fn flushing_forwards_queued_commands() {
        let state = Rc::new(RefCell::new(state()));
        let (bus, mut commands) = CommandBus::channel();
        {
            let mut borrowed = state.borrow_mut();
            borrowed.toggle_mode();
        }
        flush(&state, &bus);
        assert!(matches!(commands.try_recv(), Ok(AppCommand::Terminal(_))));
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn palettes_and_terminal_modes_use_the_right_route() {
        let mut state = state();
        state.on_query_edited("> new");
        assert!(matches!(state.search.route, Route::Commands));
        state.toggle_mode();
        assert_eq!(state.mode, EditorMode::Terminal);
        assert!(state.search.rows.is_empty());
    }

    #[test]
    fn retry_truncates_and_resends() {
        let mut state = state();
        let (bus, mut commands) = CommandBus::channel();
        state.query = "first question".into();
        state.submit(&bus);
        // Drop the echoed answer stream so the transcript has one user message.
        if let Some(stream) = state.streams.keys().next().cloned() {
            state.apply_event(covenant_core::protocol::AppEvent::Chat(
                covenant_core::protocol::ChatEvent::Done {
                    stream_id: stream,
                    usage: None,
                    model: None,
                    stopped: true,
                },
            ));
        }
        let user_id = state.messages[0].id.clone();
        state.retry(&user_id, &bus);
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].content, "first question");
        assert!(matches!(
            commands.try_recv(),
            Ok(AppCommand::Chat(
                covenant_core::protocol::ChatCommand::Stream(_)
            ))
        ));
    }

    #[test]
    fn window_commands_carry_the_right_variant() {
        let (bus, mut commands) = CommandBus::channel();
        assert!(bus.send(AppCommand::Window(WindowCommand::Hide)));
        assert!(matches!(
            commands.try_recv(),
            Ok(AppCommand::Window(WindowCommand::Hide))
        ));
    }
}
