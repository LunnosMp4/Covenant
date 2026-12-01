//! `ipc/chat.ts` + `ipc/store.ts` conversation handlers.
//!
//! Streaming goes through [`crate::chat_backend::ChatBackend`]: the dispatcher
//! registers a [`tokio_util::sync::CancellationToken`] per stream, calls the
//! backend, and forwards its events. `covenant:chat-cancel` is a separate
//! command that only trips the token, so it never waits for the stream task.

use std::sync::Arc;

use covenant_core::chat::{ChatConversation, DEFAULT_CONVERSATION_TITLE};
use covenant_core::protocol::{AppEvent, ChatCommand, ChatEvent, UiError};

use crate::bus::LocalEvent;
use crate::commands::Dispatcher;

impl Dispatcher {
    pub(crate) async fn chat(&self, command: ChatCommand) {
        match command {
            ChatCommand::Stream(request) => self.stream(*request).await,
            ChatCommand::Complete(request) => self.complete(*request).await,
            ChatCommand::Cancel(stream_id) => {
                let cancelled = self.services.cancellation.cancel(&stream_id);
                tracing::debug!(stream_id, cancelled, "chat cancel");
            }
            ChatCommand::SuggestTitle { conversation_id } => {
                self.suggest_title(&conversation_id).await
            }
            ChatCommand::SaveConversation(conversation) => {
                self.save_conversation(*conversation).await;
            }
            ChatCommand::DeleteConversation(id) => self.delete_conversation(&id).await,
            ChatCommand::ListConversations => self.list_conversations().await,
            ChatCommand::LoadConversation(id) => self.load_conversation(&id).await,
            ChatCommand::TranscribeAudio { .. } => self.not_implemented(
                "chat.transcribe",
                "Dictation needs the OpenAI audio endpoint (covenant-ai), not wired yet.",
            ),
        }
    }

    async fn stream(&self, request: covenant_core::protocol::ChatRequest) {
        let stream_id = request.stream_id.clone();
        let token = self.services.cancellation.begin(&stream_id);
        let result = self
            .services
            .backend
            .stream(&request, &token, &self.ui)
            .await;
        self.services.cancellation.finish(&stream_id);
        if let Err(error) = result {
            self.ui.event(AppEvent::Chat(ChatEvent::Error {
                stream_id,
                error: error.message,
            }));
        }
        // TODO(ledger): append an `AiUsageEntry` here once the live backend
        // reports usage; the offline echo has no billable tokens.
    }

    async fn complete(&self, request: covenant_core::protocol::ChatRequest) {
        match self.services.backend.complete(&request).await {
            Ok(content) => {
                self.ui.event(AppEvent::Chat(ChatEvent::Completed {
                    stream_id: request.stream_id,
                    content,
                }));
            }
            Err(error) => self.chat_error(&request.stream_id, &error),
        }
    }

    fn chat_error(&self, stream_id: &str, error: &UiError) {
        self.ui.event(AppEvent::Chat(ChatEvent::Error {
            stream_id: stream_id.to_string(),
            error: error.message.clone(),
        }));
    }

    async fn suggest_title(&self, conversation_id: &str) {
        let store = Arc::clone(&self.services.domain);
        let conversations = match self
            .blocking("list conversations", move || store.conversations())
            .await
        {
            Ok(conversations) => conversations,
            Err(error) => {
                self.ui.error(error);
                return;
            }
        };
        let Some(conversation) = conversations
            .into_iter()
            .find(|conversation| conversation.id == conversation_id)
        else {
            self.chat_error(
                &format!("title:{conversation_id}"),
                &UiError::new("CONVERSATION_NOT_FOUND", "Unknown conversation id."),
            );
            return;
        };
        // TODO(live-ai): ask the model for a title (`covenant_ai::title`) and
        // fall back to the local derivation; the offline build only derives.
        let title = crate::state::title_from_messages(&conversation.messages);
        self.ui.event(AppEvent::Chat(ChatEvent::Completed {
            stream_id: format!("title:{conversation_id}"),
            content: if title.is_empty() {
                DEFAULT_CONVERSATION_TITLE.to_string()
            } else {
                title
            },
        }));
    }

    async fn save_conversation(&self, conversation: ChatConversation) {
        let store = Arc::clone(&self.services.domain);
        match self
            .blocking("save conversation", move || {
                store.upsert_conversation(conversation)
            })
            .await
        {
            Ok(conversations) => {
                self.ui.local(LocalEvent::Conversations(conversations));
            }
            Err(error) => self.ui.error(error),
        }
    }

    async fn delete_conversation(&self, id: &str) {
        let store = Arc::clone(&self.services.domain);
        let id = id.to_string();
        match self
            .blocking("delete conversation", move || {
                store.delete_conversation(&id)?;
                store.conversations()
            })
            .await
        {
            Ok(conversations) => self.ui.local(LocalEvent::Conversations(conversations)),
            Err(error) => self.ui.error(error),
        }
    }

    async fn list_conversations(&self) {
        let store = Arc::clone(&self.services.domain);
        match self
            .blocking("list conversations", move || store.conversations())
            .await
        {
            Ok(conversations) => self.ui.local(LocalEvent::Conversations(conversations)),
            Err(error) => self.ui.error(error),
        }
    }

    async fn load_conversation(&self, id: &str) {
        let store = Arc::clone(&self.services.domain);
        let id = id.to_string();
        match self
            .blocking("load conversation", move || store.conversations())
            .await
        {
            Ok(conversations) => {
                match conversations
                    .into_iter()
                    .find(|conversation| conversation.id == id)
                {
                    Some(conversation) => {
                        self.ui
                            .local(LocalEvent::Conversation(Box::new(conversation)));
                    }
                    None => self.chat_error(
                        &format!("load:{id}"),
                        &UiError::new("CONVERSATION_NOT_FOUND", "Unknown conversation id."),
                    ),
                }
            }
            Err(error) => self.ui.error(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::LocalEvent;
    use crate::commands::test_support::{temp_root, Harness};
    use covenant_core::chat::{ChatMessage, ChatRole};
    use covenant_core::protocol::{AppCommand, AppEvent, ChatRequest};

    fn harness(name: &str) -> Harness {
        Harness::new(temp_root(name), crate::chat_backend::default_backend())
    }

    fn conversation(id: &str) -> ChatConversation {
        ChatConversation {
            id: id.to_string(),
            title: "New chat".into(),
            created_at: 1,
            updated_at: 2,
            messages: vec![ChatMessage {
                id: "m1".into(),
                role: ChatRole::User,
                content: "Explain the command bus".into(),
                created_at: 1,
                reasoning: None,
                reasoning_title: None,
                steps: None,
                usage: None,
                model: None,
                sources: None,
                stopped: None,
                images: None,
                parts: None,
            }],
            system_prompt: None,
            terminal_session_id: None,
        }
    }

    #[tokio::test]
    async fn conversations_round_trip_through_the_store() {
        let mut harness = harness("chat-save");
        harness
            .run(AppCommand::Chat(ChatCommand::SaveConversation(Box::new(
                conversation("c1"),
            ))))
            .await;
        let batch = harness.inbox.drain();
        assert!(batch.local.iter().any(|event| matches!(
            event,
            LocalEvent::Conversations(list) if list.len() == 1 && list[0].id == "c1"
        )));

        harness
            .run(AppCommand::Chat(ChatCommand::LoadConversation("c1".into())))
            .await;
        let batch = harness.inbox.drain();
        assert!(batch.local.iter().any(|event| matches!(
            event,
            LocalEvent::Conversation(conversation) if conversation.id == "c1"
        )));
    }

    #[tokio::test]
    async fn missing_conversation_reports_an_error() {
        let mut harness = harness("chat-missing");
        harness
            .run(AppCommand::Chat(ChatCommand::LoadConversation(
                "nope".into(),
            )))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Chat(ChatEvent::Error { error, .. }) if error.contains("Unknown conversation")
        )));
    }

    #[tokio::test]
    async fn title_reply_uses_the_first_prompt() {
        let mut harness = harness("chat-title");
        harness
            .run(AppCommand::Chat(ChatCommand::SaveConversation(Box::new(
                conversation("c1"),
            ))))
            .await;
        harness
            .run(AppCommand::Chat(ChatCommand::SuggestTitle {
                conversation_id: "c1".into(),
            }))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Chat(ChatEvent::Completed { stream_id, content })
                if stream_id == "title:c1" && content == "Explain the command bus"
        )));
    }

    #[tokio::test]
    async fn one_shot_completion_emits_completed() {
        let mut harness = harness("chat-complete");
        let request = ChatRequest {
            stream_id: "s1".into(),
            model: "gpt-6-luna".into(),
            ..ChatRequest::default()
        };
        harness
            .run(AppCommand::Chat(ChatCommand::Complete(Box::new(request))))
            .await;
        let events = harness.events();
        assert!(events
            .iter()
            .any(|event| matches!(event, AppEvent::Chat(ChatEvent::Completed { stream_id, .. }) if stream_id == "s1")));
    }

    #[tokio::test]
    async fn cancelling_an_unknown_stream_is_a_no_op() {
        let mut harness = harness("chat-cancel");
        harness
            .run(AppCommand::Chat(ChatCommand::Cancel("missing".into())))
            .await;
        assert!(harness.events().is_empty());
    }

    #[tokio::test]
    async fn dictation_is_not_implemented() {
        let mut harness = harness("chat-dictation");
        harness
            .run(AppCommand::Chat(ChatCommand::TranscribeAudio {
                bytes: Vec::new(),
                mime: "audio/webm".into(),
            }))
            .await;
        let events = harness.events();
        assert!(events.iter().any(|event| matches!(
            event,
            AppEvent::Error(error) if error.code == "NOT_IMPLEMENTED"
        )));
    }
}
