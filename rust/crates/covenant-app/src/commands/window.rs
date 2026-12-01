//! `ipc/window.ts` — window operations.
//!
//! The Slint window lives on the UI thread, so the dispatcher only mirrors the
//! state (`visible`, `pinned`) and emits [`UiEffect`]s; `main` applies them to
//! the real window on the next tick.

use covenant_core::protocol::{AppEvent, WindowCommand, WindowEvent};

use crate::bus::UiEffect;
use crate::commands::Dispatcher;

impl Dispatcher {
    pub(crate) async fn window(&self, command: WindowCommand) {
        match command {
            WindowCommand::Show => self.show_window(),
            WindowCommand::Hide => self.hide_window(),
            WindowCommand::Toggle => {
                if self.is_visible() {
                    self.hide_window();
                } else {
                    self.show_window();
                }
            }
            WindowCommand::SetPin(pin) => {
                self.pinned.store(pin, std::sync::atomic::Ordering::Relaxed);
                self.ui.effect(UiEffect::SetPinned(pin));
                self.ui
                    .event(AppEvent::Window(WindowEvent::PinChanged(pin)));
            }
            WindowCommand::SetContentHeight(height) => {
                self.ui.effect(UiEffect::SetContentHeight(height));
            }
            WindowCommand::SetInteractiveRegions(regions) => {
                self.ui.effect(UiEffect::SetInteractiveRegions(regions));
            }
            WindowCommand::OpenSettings => {
                // TODO(ui): the settings surface is a separate Slint window that
                // does not exist yet (`covenant-ui` only exposes `MainWindow`).
                self.not_implemented(
                    "window.open-settings",
                    "The settings window is not ported to Slint yet.",
                );
            }
            WindowCommand::CloseSettings => {
                self.ui.effect(UiEffect::CloseSettings);
                self.ui.event(AppEvent::Window(WindowEvent::SettingsClosed));
            }
            WindowCommand::StartDrag => {
                // TODO(winit): `winit::window::Window::drag_window()` through
                // `slint::winit_030::WinitWindowAccessor` once the platform
                // crate (or the unstable winit feature) is wired.
                self.not_implemented(
                    "window.start-drag",
                    "Window dragging needs the winit window accessor (not wired yet).",
                );
            }
            WindowCommand::Minimize => {
                self.ui.effect(UiEffect::Minimize);
            }
            WindowCommand::Quit => {
                self.ui.effect(UiEffect::Quit);
            }
        }
    }

    fn show_window(&self) {
        self.set_visible(true);
        self.ui.effect(UiEffect::Show);
        self.ui.event(AppEvent::Window(WindowEvent::Shown));
    }

    fn hide_window(&self) {
        self.set_visible(false);
        self.ui.effect(UiEffect::Hide);
        self.ui.event(AppEvent::Window(WindowEvent::Hidden));
    }
}

#[cfg(test)]
mod tests {
    use crate::bus::UiEffect;
    use crate::commands::test_support::Harness;
    use covenant_core::protocol::{AppCommand, AppEvent, WindowCommand, WindowEvent};

    #[tokio::test]
    async fn hide_and_show_report_events() {
        let mut harness = Harness::new(
            crate::commands::test_support::temp_root("window-show"),
            crate::chat_backend::default_backend(),
        );
        harness.run(AppCommand::Window(WindowCommand::Hide)).await;
        let batch = harness.inbox.drain();
        assert!(batch
            .events
            .iter()
            .any(|event| matches!(event, AppEvent::Window(WindowEvent::Hidden))));
        assert_eq!(batch.effects, vec![UiEffect::Hide]);

        harness.run(AppCommand::Window(WindowCommand::Toggle)).await;
        let batch = harness.inbox.drain();
        assert!(batch
            .events
            .iter()
            .any(|event| matches!(event, AppEvent::Window(WindowEvent::Shown))));
        assert_eq!(batch.effects, vec![UiEffect::Show]);
    }

    #[tokio::test]
    async fn pin_and_content_height_reach_the_window() {
        let mut harness = Harness::new(
            crate::commands::test_support::temp_root("window-pin"),
            crate::chat_backend::default_backend(),
        );
        harness
            .run(AppCommand::Window(WindowCommand::SetPin(true)))
            .await;
        harness
            .run(AppCommand::Window(WindowCommand::SetContentHeight(280)))
            .await;
        let batch = harness.inbox.drain();
        assert_eq!(
            batch.effects,
            vec![UiEffect::SetPinned(true), UiEffect::SetContentHeight(280)]
        );
        assert!(batch
            .events
            .iter()
            .any(|event| matches!(event, AppEvent::Window(WindowEvent::PinChanged(true)))));
    }

    #[tokio::test]
    async fn settings_are_not_implemented_yet() {
        let mut harness = Harness::new(
            crate::commands::test_support::temp_root("window-settings"),
            crate::chat_backend::default_backend(),
        );
        harness
            .run(AppCommand::Window(WindowCommand::OpenSettings))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Error(error) if error.code == "NOT_IMPLEMENTED"
        )));
    }
}
