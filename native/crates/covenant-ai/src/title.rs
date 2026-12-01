//! Conversation titles: the fixed title prompt, the cleanup rules and the
//! non-streaming Responses call (`src/main/openai/title.ts`).

use covenant_core::chat::DEFAULT_CONVERSATION_TITLE;
use covenant_core::models::model_supports_temperature_for;
use serde_json::{json, Value};

use crate::error::{AiError, AiResult};
use crate::params::{endpoint_url, RequestFamily};
use crate::provider::ProviderContext;
use crate::transport::{HttpRequest, HttpTransport};

/// Title generation always uses this model.
pub const CONVERSATION_TITLE_MODEL: &str = "gpt-6-luna";
/// Maximum generated title length.
pub const MAX_GENERATED_TITLE_LENGTH: usize = 60;
/// Verbatim title instructions.
pub const CONVERSATION_TITLE_INSTRUCTIONS: &str = "Generate a very short conversation title (at most 6 words) that summarizes the user prompt. Respond with only the title, without quotes, without trailing punctuation, and without any explanation.";

const QUOTE_CHARS: [char; 8] = ['"', '\'', '“', '”', '‘', '’', '«', '»'];

fn collapse_whitespace(text: &str) -> String {
    let mut collapsed = String::new();
    let mut in_whitespace = false;
    for character in text.chars() {
        if character.is_whitespace() {
            if !in_whitespace {
                collapsed.push(' ');
                in_whitespace = true;
            }
        } else {
            collapsed.push(character);
            in_whitespace = false;
        }
    }
    collapsed
}

fn trim_quotes(text: &str) -> &str {
    text.trim_matches(|character| QUOTE_CHARS.contains(&character))
}

fn trim_trailing_punctuation(text: &str) -> &str {
    text.trim_end_matches(|character| matches!(character, '.' | '!' | '?' | '…'))
}

/// Port of `normalizeGeneratedTitle`: collapse whitespace, strip surrounding
/// quotes, drop trailing punctuation and cap at 60 characters.
///
/// Returns `None` for non-strings and for an empty cleaned title.
pub fn normalize_generated_title(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let collapsed = collapse_whitespace(raw.trim());
    let without_quotes = trim_quotes(&collapsed);
    let without_punctuation = trim_trailing_punctuation(without_quotes);
    let cleaned = without_punctuation.trim();
    if cleaned.is_empty() {
        return None;
    }
    Some(cleaned.chars().take(MAX_GENERATED_TITLE_LENGTH).collect())
}

/// Builds the non-streaming Responses body for a title request.
///
/// `buildResponseParams` is consulted only for the temperature capability:
/// `instructions` and `reasoning` are deleted, and a non-reasoning model gets
/// `temperature: 0.3`.
pub fn build_title_body(
    provider: covenant_core::models::ChatProviderId,
    prompt: &str,
) -> AiResult<Value> {
    let normalized_prompt = prompt.trim();
    if normalized_prompt.is_empty() {
        return Err(AiError::EmptyPrompt);
    }

    let mut body = json!({
        "model": CONVERSATION_TITLE_MODEL,
        "instructions": CONVERSATION_TITLE_INSTRUCTIONS,
        "input": format!("User prompt: {normalized_prompt}")
    });
    if model_supports_temperature_for(provider, CONVERSATION_TITLE_MODEL) {
        body["temperature"] = json!(0.3);
    }
    Ok(body)
}

/// Builds the title body from a resolved provider context (the context should
/// have been resolved with `model: CONVERSATION_TITLE_MODEL`).
pub fn build_title_request(context: &ProviderContext, prompt: &str) -> AiResult<Value> {
    build_title_body(context.provider, prompt)
}

/// Calls the Responses API and returns the cleaned title (or `"New chat"`).
pub async fn generate_conversation_title(
    transport: &dyn HttpTransport,
    context: &ProviderContext,
    prompt: &str,
) -> AiResult<String> {
    let body = build_title_request(context, prompt)?;
    let request = HttpRequest::post_json(
        endpoint_url(&context.base_url, RequestFamily::Responses),
        &body,
    )
    .with_headers(context.request_headers());

    let response = transport.send(request).await?;
    if !response.is_success() {
        let detail = response.text();
        let detail = detail.trim().chars().take(400).collect::<String>();
        return Err(AiError::Http {
            status: response.status,
            message: detail,
        });
    }

    let payload = response
        .json_value()
        .ok_or_else(|| AiError::InvalidResponse("title response was not JSON".into()))?;
    let raw_title = payload.get("output_text").and_then(Value::as_str);
    Ok(normalize_generated_title(raw_title)
        .unwrap_or_else(|| DEFAULT_CONVERSATION_TITLE.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{resolve_chat_provider, ProviderKeys, ResolveProviderOptions};
    use crate::transport::MockTransport;
    use covenant_core::config::AppConfig;
    use covenant_core::models::ChatProviderId;
    use serde_json::json;

    fn openai_context() -> ProviderContext {
        let mut config = AppConfig::default();
        config.api_key = "sk-test".into();
        let keys = ProviderKeys::from_config(&config, None);
        resolve_chat_provider(
            &config,
            &keys,
            &ResolveProviderOptions {
                session_id: Some("conv-1".into()),
                model: Some(CONVERSATION_TITLE_MODEL.into()),
            },
            &[],
        )
        .expect("provider")
    }

    #[test]
    fn cleans_quotes_whitespace_and_punctuation() {
        assert_eq!(
            normalize_generated_title(Some("  \"Hello   world.\"  ")).as_deref(),
            Some("Hello world")
        );
        assert_eq!(
            normalize_generated_title(Some("«Plan the migration?!")).as_deref(),
            Some("Plan the migration")
        );
        assert_eq!(
            normalize_generated_title(Some("‘Summarize meeting notes’")).as_deref(),
            Some("Summarize meeting notes")
        );
        assert_eq!(normalize_generated_title(Some("   ")), None);
        assert_eq!(normalize_generated_title(Some("\"\"")), None);
        assert_eq!(normalize_generated_title(None), None);
    }

    #[test]
    fn caps_titles_at_sixty_characters() {
        let long = "a".repeat(100);
        let title = normalize_generated_title(Some(&long)).unwrap_or_default();
        assert_eq!(title.chars().count(), MAX_GENERATED_TITLE_LENGTH);
    }

    #[test]
    fn title_body_deletes_reasoning_and_uses_temperature_only_when_supported() {
        let body =
            build_title_body(ChatProviderId::Openai, "  explain rust streams ").expect("body");
        assert_eq!(
            body,
            json!({
                "model": "gpt-6-luna",
                "instructions": CONVERSATION_TITLE_INSTRUCTIONS,
                "input": "User prompt: explain rust streams"
            })
        );
        assert!(body.get("reasoning").is_none());
        assert!(body.get("temperature").is_none());

        // An unknown (non-reasoning) model name accepts temperature 0.3.
        assert!(model_supports_temperature_for(
            ChatProviderId::Openai,
            "gpt-4o-mini"
        ));
    }

    #[test]
    fn empty_prompts_are_rejected() {
        let error = build_title_body(ChatProviderId::Openai, "   ").expect_err("empty");
        assert_eq!(format!("{error}"), "Prompt cannot be empty.");
    }

    #[tokio::test]
    async fn generates_and_cleans_a_title() {
        let transport = MockTransport::new();
        transport.enqueue_json(&json!({ "output_text": "  \"Rust SSE parser.\"  " }));
        let context = openai_context();
        let title = generate_conversation_title(&transport, &context, "how do I parse sse?")
            .await
            .expect("title");
        assert_eq!(title, "Rust SSE parser");

        let request = transport.last_request().expect("request");
        assert_eq!(request.url, "https://api.openai.com/v1/responses");
        assert_eq!(request.header("Authorization"), Some("Bearer sk-test"));
        let body = request.json_body().expect("body");
        assert_eq!(body["input"], "User prompt: how do I parse sse?");
        assert_eq!(body["instructions"], CONVERSATION_TITLE_INSTRUCTIONS);
        assert!(body.get("stream").is_none());
    }

    #[tokio::test]
    async fn falls_back_to_new_chat_without_output_text() {
        let transport = MockTransport::new();
        transport.enqueue_json(&json!({}));
        let title = generate_conversation_title(&transport, &openai_context(), "q")
            .await
            .expect("title");
        assert_eq!(title, "New chat");
    }

    #[tokio::test]
    async fn surfaces_http_errors() {
        let transport = MockTransport::new();
        transport.enqueue_text(500, "upstream exploded");
        let error = generate_conversation_title(&transport, &openai_context(), "q")
            .await
            .expect_err("http error");
        assert_eq!(
            format!("{error}"),
            "the model returned HTTP 500: upstream exploded"
        );
    }
}
