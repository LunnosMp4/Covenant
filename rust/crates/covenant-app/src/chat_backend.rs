//! Chat backend abstraction.
//!
//! `covenant-ai` (OpenAI Responses / OpenCode gateway + SSE) is being ported in
//! parallel, so the binary defines the narrow interface it needs and ships an
//! offline implementation. Enabling the `live-ai` feature is the only place
//! the network crate is linked; see [`live`].

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use covenant_core::chat::{ChatMessage, ChatRole, ChatUsage};
use covenant_core::protocol::{AppEvent, ChatEvent, ChatRequest, UiError};
use tokio_util::sync::CancellationToken;

use crate::bus::UiSink;

/// Milliseconds between two offline chunks (keeps the typing animation alive).
pub const OFFLINE_CHUNK_DELAY: Duration = Duration::from_millis(12);
/// Characters per offline chunk.
pub const OFFLINE_CHUNK_CHARS: usize = 6;

/// The subset of `covenant_ai` the dispatcher needs.
///
/// Implementations push [`AppEvent::Chat`] events through the [`UiSink`] while
/// streaming; `Ok(())` means the stream reached its terminal event.
#[async_trait]
pub trait ChatBackend: Send + Sync {
    /// Streams one answer, honouring `cancel` between chunks.
    async fn stream(
        &self,
        request: &ChatRequest,
        cancel: &CancellationToken,
        ui: &UiSink,
    ) -> Result<(), UiError>;

    /// One-shot completion (`covenant:chat`).
    async fn complete(&self, request: &ChatRequest) -> Result<String, UiError>;

    /// Backend name, logged at startup.
    fn name(&self) -> &'static str;
}

/// Returns the backend the binary should use.
#[allow(clippy::let_and_return)] // the `let` carries the `cfg` for the feature
pub fn default_backend() -> Arc<dyn ChatBackend> {
    #[cfg(feature = "live-ai")]
    let backend = live::backend();
    #[cfg(not(feature = "live-ai"))]
    let backend: Arc<dyn ChatBackend> = Arc::new(EchoBackend);
    backend
}

/// Offline backend: echoes the prompt so the whole pipeline (bus, stream
/// buffers, transcript, cancellation) is exercised without a key.
#[derive(Debug, Default, Clone, Copy)]
pub struct EchoBackend;

impl EchoBackend {
    fn reply(request: &ChatRequest) -> String {
        let prompt = last_user_prompt(request);
        let model = if request.model.trim().is_empty() {
            "no model".to_string()
        } else {
            request.model.clone()
        };
        format!(
            "Covenant is running offline ({model}).\n\n\
             Add an OpenAI or OpenCode key in Settings to talk to a real model; \
             until then I can only echo your prompt.\n\n\
             You said ({count} characters):\n\n{prompt}",
            count = prompt.chars().count(),
        )
    }

    fn usage(request: &ChatRequest, reply: &str) -> ChatUsage {
        let prompt_tokens: f64 = request
            .messages
            .iter()
            .map(|message| message.content.chars().count() as f64 / 4.0)
            .sum();
        let completion_tokens = reply.chars().count() as f64 / 4.0;
        ChatUsage {
            prompt_tokens: Some(prompt_tokens.round()),
            completion_tokens: Some(completion_tokens.round()),
            total_tokens: Some((prompt_tokens + completion_tokens).round()),
            ..ChatUsage::default()
        }
    }
}

#[async_trait]
impl ChatBackend for EchoBackend {
    async fn stream(
        &self,
        request: &ChatRequest,
        cancel: &CancellationToken,
        ui: &UiSink,
    ) -> Result<(), UiError> {
        let reply = Self::reply(request);
        let stream_id = request.stream_id.clone();
        let mut chunks = chunks(&reply, OFFLINE_CHUNK_CHARS);

        while let Some(chunk) = chunks.next() {
            if cancel.is_cancelled() {
                ui.event(AppEvent::Chat(ChatEvent::Done {
                    stream_id,
                    usage: None,
                    model: Some("offline".into()),
                    stopped: true,
                }));
                return Ok(());
            }
            tokio::select! {
                () = cancel.cancelled() => {
                    ui.event(AppEvent::Chat(ChatEvent::Done {
                        stream_id,
                        usage: None,
                        model: Some("offline".into()),
                        stopped: true,
                    }));
                    return Ok(());
                }
                () = tokio::time::sleep(OFFLINE_CHUNK_DELAY) => {}
            }
            ui.event(AppEvent::Chat(ChatEvent::Delta {
                stream_id: stream_id.clone(),
                delta: chunk,
            }));
        }

        ui.event(AppEvent::Chat(ChatEvent::Done {
            stream_id,
            usage: Some(Self::usage(request, &reply)),
            model: Some("offline".into()),
            stopped: false,
        }));
        Ok(())
    }

    async fn complete(&self, request: &ChatRequest) -> Result<String, UiError> {
        Ok(Self::reply(request))
    }

    fn name(&self) -> &'static str {
        "offline-echo"
    }
}

/// Iterates UTF-8 boundaries in fixed-size character chunks.
fn chunks(text: &str, max_chars: usize) -> impl Iterator<Item = &str> {
    let mut boundaries: Vec<usize> = text.char_indices().map(|(index, _)| index).collect();
    boundaries.push(text.len());
    let mut next = 0;
    std::iter::from_fn(move || {
        if next >= boundaries.len() - 1 {
            return None;
        }
        let start = boundaries[next];
        let mut end_index = next + max_chars.max(1);
        if end_index >= boundaries.len() {
            end_index = boundaries.len() - 1;
        }
        let end = boundaries[end_index];
        next = end_index;
        Some(&text[start..end])
    })
}

fn last_user_prompt(request: &ChatRequest) -> String {
    request
        .messages
        .iter()
        .rev()
        .find(|message| message.role == ChatRole::User)
        .map(|message: &ChatMessage| message.content.clone())
        .unwrap_or_else(|| "(empty prompt)".to_string())
}

/// Live provider wiring, disabled by default.
///
/// TODO(port): replace the echo fallback with
/// `covenant_ai::chat_provider_from_config` + a `ChatSink` adapter that maps
/// `covenant_ai::provider` events onto [`AppEvent::Chat`]. That needs three
/// things from `covenant-ai` that do not exist yet: a stable
/// `ChatProvider::stream` signature, a transport built from `AppConfig`
/// (proxy, User-Agent) and the usage ledger hook. Until then the feature only
/// proves the dependency links.
#[cfg(feature = "live-ai")]
mod live {
    use super::*;

    pub fn backend() -> Arc<dyn ChatBackend> {
        // Touch the optional dependency so the feature keeps it linked even
        // while the adapter below is a placeholder.
        let _: Option<covenant_ai::AiError> = None;
        tracing::warn!(
            "covenant-ai is linked (`live-ai`) but the streaming adapter is not wired yet; \
             falling back to the offline echo backend"
        );
        Arc::new(EchoBackend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::UiMessage;

    fn request(stream: &str, prompt: &str) -> ChatRequest {
        ChatRequest {
            stream_id: stream.to_string(),
            messages: vec![ChatMessage {
                id: "m1".into(),
                role: ChatRole::User,
                content: prompt.to_string(),
                created_at: 0,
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
            model: "gpt-6-luna".into(),
            provider: "openai".into(),
            ..ChatRequest::default()
        }
    }

    fn collect(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiMessage>) -> Vec<AppEvent> {
        let mut events = Vec::new();
        while let Ok(message) = rx.try_recv() {
            if let UiMessage::Event(event) = message {
                events.push(event);
            }
        }
        events
    }

    #[tokio::test]
    async fn echo_streams_then_reports_done() {
        let (sink, mut rx) = UiSink::channel();
        let backend = EchoBackend;
        let token = CancellationToken::new();
        backend
            .stream(&request("s1", "hello"), &token, &sink)
            .await
            .expect("stream");

        let events = collect(&mut rx);
        assert!(events.len() > 2);
        let text: String = events
            .iter()
            .filter_map(|event| match event {
                AppEvent::Chat(ChatEvent::Delta { delta, .. }) => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert!(text.contains("hello"));
        match events.last() {
            Some(AppEvent::Chat(ChatEvent::Done { stopped, .. })) => assert!(!stopped),
            other => panic!("unexpected last event: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_cancelled_stream_stops_without_deltas() {
        let (sink, mut rx) = UiSink::channel();
        let backend = EchoBackend;
        let token = CancellationToken::new();
        token.cancel();
        backend
            .stream(&request("s1", "hello"), &token, &sink)
            .await
            .expect("stream");

        let events = collect(&mut rx);
        assert!(events
            .iter()
            .all(|event| !matches!(event, AppEvent::Chat(ChatEvent::Delta { .. }))));
        match events.last() {
            Some(AppEvent::Chat(ChatEvent::Done { stopped, .. })) => assert!(stopped),
            other => panic!("unexpected last event: {other:?}"),
        }
    }

    #[test]
    fn chunks_respect_char_boundaries() {
        let text = "héllo wörld";
        let pieces: Vec<&str> = chunks(text, 3).collect();
        assert_eq!(pieces.concat(), text);
        assert!(pieces.iter().all(|piece| piece.chars().count() <= 3));
    }

    #[tokio::test]
    async fn complete_returns_the_echo() {
        let backend = EchoBackend;
        let reply = backend
            .complete(&request("s", "ping"))
            .await
            .expect("complete");
        assert!(reply.contains("ping"));
        assert_eq!(backend.name(), "offline-echo");
    }
}
