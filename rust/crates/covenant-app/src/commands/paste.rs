//! `ipc/paste.ts` — clipboard history CRUD.
//!
//! The history itself is fully ported ([`covenant_store::PasteStore`]); only
//! the parts that touch the OS clipboard (`paste:copy`,
//! `paste:save-image`) and the dedicated paste window (`paste:ask-in-chat`,
//! `openManager`) still answer `NOT_IMPLEMENTED`.

use std::sync::Arc;

use covenant_core::paste::{PasteItemMeta, PasteItemType};
use covenant_core::protocol::{PasteCommand, PasteEvent, UiError};
use covenant_core::settings::PasteManagerSettings;
use serde_json::json;

use crate::commands::Dispatcher;

/// Pinned first, then newest first (`sortPasteItems`).
pub fn sort_items(items: &mut [PasteItemMeta]) {
    items.sort_by(|left, right| {
        right
            .pinned
            .cmp(&left.pinned)
            .then_with(|| right.created_at.cmp(&left.created_at))
    });
}

impl Dispatcher {
    pub(crate) async fn paste(&self, command: PasteCommand) {
        match command {
            PasteCommand::List { query, limit } => self.list_paste(query, limit).await,
            PasteCommand::Detail(id) => self.paste_detail(id).await,
            PasteCommand::Copy(_) => self.not_implemented(
                "paste.copy",
                "Writing to the OS clipboard needs covenant-platform::clipboard.",
            ),
            PasteCommand::TogglePin { id, pinned } => self.pin_paste(id, pinned).await,
            PasteCommand::Delete(id) => self.delete_paste(id).await,
            PasteCommand::Clear => self.clear_paste().await,
            PasteCommand::OpenManager => self.not_implemented(
                "paste.open-manager",
                "The paste-manager window is not ported to Slint yet.",
            ),
            PasteCommand::UpdateSettings(settings) => self.update_paste_settings(*settings).await,
        }
    }

    async fn list_paste(&self, query: Option<String>, limit: usize) {
        let store = Arc::clone(&self.services.paste);
        let limit = limit.clamp(1, 1_000);
        let query = query.unwrap_or_default().trim().to_string();
        let result = self
            .blocking("list paste items", move || {
                if query.is_empty() {
                    let mut items = store.entries()?;
                    sort_items(&mut items);
                    items.truncate(limit);
                    Ok(items)
                } else {
                    store.search(&query, limit)
                }
            })
            .await;
        match result {
            Ok(items) => self.ui.paste(PasteEvent::Listed(items)),
            Err(error) => self.ui.error(error),
        }
    }

    async fn paste_detail(&self, id: String) {
        let store = Arc::clone(&self.services.paste);
        match self
            .blocking("read paste item", move || store.detail(&id))
            .await
        {
            Ok(Some(detail)) => self.ui.paste(PasteEvent::Detail(Box::new(detail))),
            Ok(None) => self.paste_not_found(),
            Err(error) => self.ui.error(error),
        }
    }

    async fn pin_paste(&self, id: String, pinned: bool) {
        let store = Arc::clone(&self.services.paste);
        match self
            .blocking("pin paste item", move || store.set_pinned(&id, pinned))
            .await
        {
            Ok(Some(_)) => self.ui.paste(PasteEvent::Changed),
            Ok(None) => self.paste_not_found(),
            Err(error) => self.ui.error(error),
        }
    }

    async fn delete_paste(&self, id: String) {
        let store = Arc::clone(&self.services.paste);
        match self
            .blocking("delete paste item", move || store.delete(&id))
            .await
        {
            Ok(true) => self.ui.paste(PasteEvent::Changed),
            Ok(false) => self.paste_not_found(),
            Err(error) => self.ui.error(error),
        }
    }

    async fn clear_paste(&self) {
        let store = Arc::clone(&self.services.paste);
        match self
            .blocking("clear paste history", move || store.clear())
            .await
        {
            Ok(removed) => {
                self.ui.paste(PasteEvent::Changed);
                self.ui.toast(
                    format!("Cleared {removed} clipboard items"),
                    covenant_core::protocol::ToastKind::Success,
                );
            }
            Err(error) => self.ui.error(error),
        }
    }

    async fn update_paste_settings(&self, settings: PasteManagerSettings) {
        let store = Arc::clone(&self.services.config);
        let value = match serde_json::to_value(&settings) {
            Ok(value) => json!({ "pasteManager": value }),
            Err(error) => {
                self.ui.fail(
                    "CONFIG_SERIALIZE",
                    format!("paste settings could not be serialized: {error}"),
                );
                return;
            }
        };
        match self
            .blocking("save paste settings", move || store.update(value))
            .await
        {
            Ok(config) => {
                self.ui
                    .config(covenant_core::protocol::ConfigEvent::Updated(Box::new(
                        crate::commands::config::redact(&config),
                    )));
                self.ui.paste(PasteEvent::Changed);
            }
            Err(error) => self.ui.error(error),
        }
    }

    fn paste_not_found(&self) {
        self.ui
            .error(UiError::new("PASTE_NOT_FOUND", "Unknown clipboard item."));
    }
}

/// Human label for a clipboard item kind.
pub fn kind_label(kind: PasteItemType) -> &'static str {
    match kind {
        PasteItemType::Text => "text",
        PasteItemType::Html => "html",
        PasteItemType::Image => "image",
        PasteItemType::Files => "files",
        PasteItemType::Url => "url",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_support::{temp_root, Harness};
    use covenant_core::protocol::{AppCommand, AppEvent};
    use covenant_store::PasteAddInput;

    fn harness(name: &str) -> Harness {
        Harness::new(temp_root(name), crate::chat_backend::default_backend())
    }

    fn item(id: &str, pinned: bool, created_at: i64) -> PasteItemMeta {
        PasteItemMeta {
            id: id.into(),
            kind: PasteItemType::Text,
            created_at,
            preview: id.into(),
            search_text: None,
            pinned,
            size: 1,
            hash: format!("hash-{id}"),
            source_app: None,
            link_title: None,
            link_url: None,
            ocr_text: None,
            char_count: None,
            word_count: None,
            image_width: None,
            image_height: None,
            blob_file: None,
            thumb_file: None,
            content_file: None,
            inline_text: None,
            file_paths: None,
        }
    }

    #[test]
    fn sorting_puts_pinned_first() {
        let mut items = vec![
            item("new", false, 20),
            item("pinned", true, 1),
            item("old", false, 10),
        ];
        sort_items(&mut items);
        assert_eq!(
            items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["pinned", "new", "old"]
        );
    }

    #[tokio::test]
    async fn adding_and_listing_uses_the_store() {
        let mut harness = harness("paste-list");
        let store = Arc::clone(&harness.dispatcher.services.paste);
        let add = PasteAddInput::new(covenant_core::paste::CapturedClip::new(
            PasteItemType::Text,
            "hello",
            5,
        ));
        store.add(add, 1).expect("add");

        harness
            .run(AppCommand::Paste(PasteCommand::List {
                query: None,
                limit: 10,
            }))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Paste(PasteEvent::Listed(items)) if items.len() == 1
        )));
    }

    #[tokio::test]
    async fn pinning_an_unknown_item_reports_not_found() {
        let mut harness = harness("paste-pin");
        harness
            .run(AppCommand::Paste(PasteCommand::TogglePin {
                id: "missing".into(),
                pinned: true,
            }))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Error(error) if error.code == "PASTE_NOT_FOUND"
        )));
    }

    #[tokio::test]
    async fn clipboard_writes_are_not_implemented() {
        let mut harness = harness("paste-copy");
        harness
            .run(AppCommand::Paste(PasteCommand::Copy("x".into())))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Error(error) if error.code == "NOT_IMPLEMENTED"
        )));
    }
}
