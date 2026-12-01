//! `ipc/ui.ts` — generative-UI surfaces.
//!
//! Validation lives in `covenant_core::ui` (and the Slint sandbox renderer),
//! so publishing a part is only a fan-out to the window. Row actions and the
//! `#ui-lab` preview have no native surface yet.

use covenant_core::protocol::{UiCommand, UiEvent};

use crate::commands::Dispatcher;

impl Dispatcher {
    pub(crate) async fn ui_command(&self, command: UiCommand) {
        match command {
            UiCommand::Publish(part) => {
                self.ui.ui_event(UiEvent::Surface(part));
            }
            UiCommand::RowAction { surface_id, row_id } => {
                // TODO(ui): the Slint surface runtime emits row actions as
                // Slint callbacks; route them back here once the sandbox host
                // is ported. Nothing to execute in the core today.
                tracing::info!(surface_id, row_id, "row action ignored");
            }
            UiCommand::Lab => self.not_implemented(
                "ui.lab",
                "The `#ui-lab` preview is not ported to Slint yet.",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::commands::test_support::{temp_root, Harness};
    use covenant_core::protocol::{AppCommand, AppEvent, UiCommand, UiEvent};
    use covenant_core::ui::{UiPart, UiSpec, UiSurface, UiSurfaceStatus};
    use std::collections::BTreeMap;

    fn surface() -> UiSurface {
        UiSurface {
            id: "s1".to_string(),
            revision: 1,
            status: UiSurfaceStatus::Ready,
            spec: UiSpec {
                version: "1".to_string(),
                title: None,
                root: "root".to_string(),
                elements: BTreeMap::new(),
            },
            created_at: 0,
        }
    }

    #[tokio::test]
    async fn publishing_forwards_the_part() {
        let mut harness = Harness::new(
            temp_root("ui-publish"),
            crate::chat_backend::default_backend(),
        );
        harness
            .run(AppCommand::Ui(UiCommand::Publish(Box::new(UiPart::new(
                "p1",
                surface(),
            )))))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Ui(UiEvent::Surface(part)) if part.id == "p1"
        )));
    }

    #[tokio::test]
    async fn the_lab_is_not_implemented() {
        let mut harness = Harness::new(temp_root("ui-lab"), crate::chat_backend::default_backend());
        harness.run(AppCommand::Ui(UiCommand::Lab)).await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Error(error) if error.code == "NOT_IMPLEMENTED"
        )));
    }
}
