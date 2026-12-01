//! Conversation title generation (`generateConversationTitle`).
//!
//! The call uses the Responses API with a dedicated instruction, no reasoning
//! and (only when the model accepts it) `temperature: 0.3`. The answer is
//! cleaned exactly like the TypeScript helper: collapsed whitespace, surrounding
//! quotes dropped, trailing punctuation dropped, capped at 60 characters, and
//! `New chat` when nothing usable remains.
//!
//! [`fallback_title`] is the renderer's local title (first line, 48 chars) used
//! before the model answers and when the call fails.

use covenant_core::chat::{ChatMessage, ChatRole};
use covenant_core::models::model_supports_temperature_for;

use crate::error::AiError;
use crate::provider::{ChatProvider, ChatRequest, CONVERSATION_TITLE_MODEL};

/// Title instruction (audit §3.5, verbatim).
pub const TITLE_INSTRUCTIONS: &str = "Generate a very short conversation title (at most 6 words) that summarizes the user prompt. Respond with only the title, without quotes, without trailing punctuation, and without any explanation.";
/// Longest generated title (`MAX_GENERATED_TITLE_LENGTH`).
pub const MAX_GENERATED_TITLE_LENGTH: usize = 60;
/// Longest local fallback title (`MAX_CONVERSATION_TITLE_LENGTH`).
pub const MAX_CONVERSATION_TITLE_LENGTH: usize = 48;
/// Title shown when nothing could be generated (`DEFAULT_CONVERSATION_TITLE`).
pub const DEFAULT_CONVERSATION_TITLE: &str = "New chat";
/// Temperature used by the title call when the model supports it.
pub const TITLE_TEMPERATURE: f64 = 0.3;

fn is_title_quote(character: char) -> bool {
    matches!(character, '"' | '\'' | '“' | '”' | '‘' | '’' | '«' | '»')
}

fn is_trailing_punctuation(character: char) -> bool {
    matches!(character, '.' | '!' | '?' | '…')
}

/// `normalizeGeneratedTitle`: trims, collapses whitespace, strips the
/// surrounding quotes and trailing punctuation, then caps at 60 characters.
/// Returns `None` when the result is empty.
pub fn normalize_generated_title(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");

    let without_quotes = collapsed
        .trim_start_matches(is_title_quote)
        .trim_end_matches(is_title_quote);
    let without_punctuation = without_quotes.trim_end_matches(is_trailing_punctuation);
    let cleaned = without_punctuation.trim();
    if cleaned.is_empty() {
        return None;
    }

    Some(cleaned.chars().take(MAX_GENERATED_TITLE_LENGTH).collect())
}

/// `createConversationTitle`: first line, at most 48 characters, `...` on
/// overflow, `New chat` for an empty prompt.
pub fn fallback_title(prompt: &str) -> String {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return DEFAULT_CONVERSATION_TITLE.to_string();
    }
    let first_line = trimmed.split('\n').next().unwrap_or(trimmed).trim();
    let characters: Vec<char> = first_line.chars().collect();
    if characters.len() <= MAX_CONVERSATION_TITLE_LENGTH {
        return first_line.to_string();
    }
    let mut truncated: String = characters[..MAX_CONVERSATION_TITLE_LENGTH - 3]
        .iter()
        .collect();
    truncated.push_str("...");
    truncated
}

fn title_message(prompt: &str) -> ChatMessage {
    ChatMessage {
        id: uuid::Uuid::new_v4().to_string(),
        role: ChatRole::User,
        content: format!("User prompt: {prompt}"),
        created_at: chrono::Utc::now().timestamp_millis(),
        reasoning: None,
        reasoning_title: None,
        steps: None,
        usage: None,
        model: None,
        sources: None,
        stopped: None,
        images: None,
        parts: None,
    }
}

/// Builds the title request for `provider` (instruction only, no reasoning,
/// `temperature: 0.3` only when the title model supports it).
pub fn build_title_request(provider: &dyn ChatProvider, prompt: &str) -> ChatRequest {
    let model = provider.title_model();
    let mut request = ChatRequest::new(
        uuid::Uuid::new_v4().to_string(),
        model.clone(),
        vec![title_message(prompt.trim())],
    )
    .with_instructions_only(TITLE_INSTRUCTIONS);

    if model_supports_temperature_for(provider.provider_id(), &model) {
        request = request.with_temperature(TITLE_TEMPERATURE);
    }
    request
}

/// Generates and normalizes a conversation title from the user's first prompt.
///
/// The call is retried once (2 attempts, 700 ms apart), matching the OpenAI
/// SDK default the Electron app inherited for titles.
pub async fn generate(provider: &dyn ChatProvider, prompt: &str) -> Result<String, AiError> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return Err(AiError::InvalidRequest(
            "Prompt cannot be empty.".to_string(),
        ));
    }

    let raw = crate::http::retry_once(|_| {
        let request = build_title_request(provider, trimmed);
        provider.complete(request)
    })
    .await?;

    Ok(normalize_generated_title(Some(&raw))
        .unwrap_or_else(|| DEFAULT_CONVERSATION_TITLE.to_string()))
}

/// Title model used by the Responses/OpenCode gateways.
pub fn default_title_model() -> &'static str {
    CONVERSATION_TITLE_MODEL
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use covenant_core::models::ChatProviderId;

    use super::*;
    use crate::provider::{ChatSink, StreamSummary};

    struct RecordingProvider {
        provider: ChatProviderId,
        title_model: String,
        reply: Result<String, AiError>,
        requests: Mutex<Vec<ChatRequest>>,
    }

    impl RecordingProvider {
        fn new(
            provider: ChatProviderId,
            title_model: &str,
            reply: Result<String, AiError>,
        ) -> Self {
            Self {
                provider,
                title_model: title_model.to_string(),
                reply,
                requests: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl ChatProvider for RecordingProvider {
        fn provider_id(&self) -> ChatProviderId {
            self.provider
        }

        fn model(&self) -> &str {
            "gpt-6-luna"
        }

        fn title_model(&self) -> String {
            self.title_model.clone()
        }

        async fn stream(
            &self,
            _request: ChatRequest,
            _sink: &mut dyn ChatSink,
        ) -> Result<StreamSummary, AiError> {
            unimplemented!("titles never stream")
        }

        async fn complete(&self, request: ChatRequest) -> Result<String, AiError> {
            if let Ok(mut requests) = self.requests.lock() {
                requests.push(request);
            }
            self.reply.clone()
        }

        async fn title(&self, prompt: &str) -> Result<String, AiError> {
            generate(self, prompt).await
        }
    }

    #[test]
    fn normalization_strips_quotes_punctuation_and_whitespace() {
        assert_eq!(
            normalize_generated_title(Some("  \"My   Chat.\"  ")).as_deref(),
            Some("My Chat")
        );
        assert_eq!(
            normalize_generated_title(Some("«Rust port!»")).as_deref(),
            Some("Rust port")
        );
        assert_eq!(
            normalize_generated_title(Some("Why?")).as_deref(),
            Some("Why")
        );
        assert_eq!(
            normalize_generated_title(Some("...")).as_deref(),
            None,
            "punctuation-only titles are empty"
        );
        assert_eq!(normalize_generated_title(Some("   ")), None);
        assert_eq!(normalize_generated_title(None), None);
    }

    #[test]
    fn normalization_caps_at_sixty_characters() {
        let long = "a".repeat(80);
        assert_eq!(
            normalize_generated_title(Some(&long)).map(|title| title.chars().count()),
            Some(MAX_GENERATED_TITLE_LENGTH)
        );
    }

    #[test]
    fn fallback_uses_the_first_line_and_48_characters() {
        assert_eq!(fallback_title(""), DEFAULT_CONVERSATION_TITLE);
        assert_eq!(fallback_title("   "), DEFAULT_CONVERSATION_TITLE);
        assert_eq!(fallback_title("Short title"), "Short title");
        assert_eq!(fallback_title("First line\nsecond line"), "First line");

        let long = "x".repeat(60);
        let title = fallback_title(&long);
        assert_eq!(title.chars().count(), MAX_CONVERSATION_TITLE_LENGTH);
        assert!(title.ends_with("..."));
    }

    #[test]
    fn title_request_uses_instructions_only_and_no_reasoning() {
        let provider = RecordingProvider::new(ChatProviderId::Openai, "gpt-6-luna", Ok("x".into()));
        let request = build_title_request(&provider, "  hello  ");

        assert_eq!(request.model, CONVERSATION_TITLE_MODEL);
        assert_eq!(request.instructions.as_deref(), Some(TITLE_INSTRUCTIONS));
        assert!(!request.include_base_instructions);
        assert_eq!(request.instructions_text(), TITLE_INSTRUCTIONS);
        assert!(request.reasoning_effort.is_none());
        assert!(
            request.temperature.is_none(),
            "gpt-6-luna rejects temperature"
        );
        assert_eq!(request.messages.len(), 1);
        assert_eq!(request.messages[0].content, "User prompt: hello");
        assert_eq!(request.messages[0].role, ChatRole::User);
    }

    #[test]
    fn title_request_sets_temperature_for_non_reasoning_models() {
        let provider =
            RecordingProvider::new(ChatProviderId::Openai, "gpt-4o-mini", Ok("x".into()));
        let request = build_title_request(&provider, "hello");
        assert_eq!(request.temperature, Some(TITLE_TEMPERATURE));
    }

    #[tokio::test]
    async fn generate_normalizes_the_model_answer() {
        let provider = RecordingProvider::new(
            ChatProviderId::Openai,
            "gpt-6-luna",
            Ok("  \"Refactor the parser.\"  ".into()),
        );
        assert_eq!(
            generate(&provider, "refactor").await.expect("title"),
            "Refactor the parser"
        );

        let requests = provider.requests.lock().expect("requests");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].messages[0].content, "User prompt: refactor");
    }

    #[tokio::test]
    async fn generate_falls_back_to_new_chat_for_an_empty_answer() {
        let provider =
            RecordingProvider::new(ChatProviderId::Openai, "gpt-6-luna", Ok("   ".into()));
        assert_eq!(
            generate(&provider, "prompt").await.expect("title"),
            DEFAULT_CONVERSATION_TITLE
        );
    }

    #[tokio::test]
    async fn generate_rejects_an_empty_prompt() {
        let provider = RecordingProvider::new(ChatProviderId::Openai, "gpt-6-luna", Ok("x".into()));
        let error = generate(&provider, "   ").await.expect_err("empty prompt");
        assert_eq!(
            error,
            AiError::InvalidRequest("Prompt cannot be empty.".to_string())
        );
    }

    #[tokio::test]
    async fn generate_propagates_the_provider_error() {
        let provider = RecordingProvider::new(
            ChatProviderId::Openai,
            "gpt-6-luna",
            Err(AiError::MissingOpenAiKey),
        );
        assert_eq!(
            generate(&provider, "prompt").await,
            Err(AiError::MissingOpenAiKey)
        );
    }

    #[test]
    fn default_title_model_matches_the_audit() {
        assert_eq!(default_title_model(), "gpt-6-luna");
    }
}
