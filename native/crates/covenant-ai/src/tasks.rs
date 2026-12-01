//! LLM task evaluation (`src/main/services/taskEvaluator.ts`).
//!
//! The model call is optional: any failure falls back to the deterministic
//! heuristic from `covenant_core::gamification`. The JSON repair itself lives
//! in core (`parse_model_evaluation`); this module owns the prompt, the Chat
//! Completions body and the provider-specific retry.

use covenant_core::gamification::{heuristic_evaluation, parse_model_evaluation, TaskEvaluation};
use covenant_core::models::{model_supports_temperature_for, ChatProviderId};
use serde_json::{json, Value};

use crate::error::{AiError, AiResult};
use crate::params::{endpoint_url, RequestFamily};
use crate::provider::ProviderContext;
use crate::transport::{HttpRequest, HttpTransport};

/// Evaluation model, shared with the title and web-search helpers.
pub const TASK_EVALUATION_MODEL: &str = "gpt-6-luna";
/// Timeout for a refinement attempt.
pub const TASK_EVALUATION_TIMEOUT_MS: u64 = 8_000;

/// Verbosity of the evaluator system prompt.
pub const TASK_EVALUATOR_SYSTEM_PROMPT: &str = r#"You are the Task Gamification & Complexity Evaluator for Covenant.
Analyze the user's task title and return strict JSON with:
- tier: "TRIVIAL" (15-30 XP) | "EASY" (35-70 XP) | "MEDIUM" (75-150 XP) | "HARD" (160-300 XP) | "EPIC" (320-500 XP)
- xp_reward: integer within tier bounds
- estimated_minutes: integer
- category_tag: "Dev" | "DevOps" | "SysAdmin" | "Writing" | "Design" | "Admin" | "Personal" | "Health" | "General"
- action_type: "terminal_command" | "code_refactor" | "quick_action" | "deep_work" | "communication" | "maintenance"
- rationale: brief 3-5 word rationale
Return only the JSON object, with no markdown fences or commentary."#;

/// Builds the Chat Completions body. `temperature: 0.2` is omitted for
/// reasoning models (they reject it); `response_format` is optional because the
/// OpenCode gateway may not support JSON mode.
pub fn build_task_evaluation_body(
    model: &str,
    title: &str,
    supports_temperature: bool,
    json_mode: bool,
) -> Value {
    let mut body = json!({
        "model": model,
        "messages": [
            { "role": "system", "content": TASK_EVALUATOR_SYSTEM_PROMPT },
            { "role": "user", "content": title }
        ]
    });
    if supports_temperature {
        body["temperature"] = json!(0.2);
    }
    if json_mode {
        body["response_format"] = json!({ "type": "json_object" });
    }
    body
}

/// `choices[0].message.content` → repaired evaluation.
pub fn parse_task_evaluation_response(payload: &Value) -> Option<TaskEvaluation> {
    let content = payload
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)?;
    parse_model_evaluation(content)
}

fn supports_temperature(provider: ChatProviderId, model: &str) -> bool {
    model_supports_temperature_for(provider, model)
}

async fn attempt(
    transport: &dyn HttpTransport,
    context: &ProviderContext,
    title: &str,
    json_mode: bool,
) -> AiResult<Option<TaskEvaluation>> {
    let model = TASK_EVALUATION_MODEL;
    let body = build_task_evaluation_body(
        model,
        title,
        supports_temperature(context.provider, model),
        json_mode,
    );
    let request = HttpRequest::post_json(
        endpoint_url(&context.base_url, RequestFamily::ChatCompletions),
        &body,
    )
    .with_headers(context.request_headers())
    .with_timeout_ms(Some(TASK_EVALUATION_TIMEOUT_MS));

    let response = transport.send(request).await?;
    if !response.is_success() {
        return Err(AiError::Http {
            status: response.status,
            message: response.text().trim().chars().take(200).collect(),
        });
    }
    let payload = response
        .json_value()
        .ok_or_else(|| AiError::InvalidResponse("task evaluation response was not JSON".into()))?;
    Ok(parse_task_evaluation_response(&payload))
}

/// Refines a task title with the active provider, falling back to the local
/// heuristic on any failure (exactly like `evaluateTaskWithProvider`).
pub async fn evaluate_task(
    transport: &dyn HttpTransport,
    context: &ProviderContext,
    title: &str,
) -> TaskEvaluation {
    let first = attempt(transport, context, title, true).await;
    if let Ok(Some(evaluation)) = first {
        return evaluation;
    }

    if context.provider == ChatProviderId::Opencode {
        if let Ok(Some(evaluation)) = attempt(transport, context, title, false).await {
            return evaluation;
        }
    }

    heuristic_evaluation(title)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{resolve_chat_provider, ProviderKeys, ResolveProviderOptions};
    use crate::transport::MockTransport;
    use covenant_core::config::AppConfig;
    use covenant_core::gamification::{TaskCategory, TaskTier};
    use serde_json::json;

    fn context(provider: ChatProviderId) -> ProviderContext {
        let mut config = AppConfig::default();
        config.chat_provider = provider;
        config.api_key = "sk-test".into();
        let keys = ProviderKeys::from_config(&config, None).with_opencode_key(Some("go-key"));
        resolve_chat_provider(
            &config,
            &keys,
            &ResolveProviderOptions {
                session_id: None,
                model: None,
            },
            &[],
        )
        .expect("provider")
    }

    #[test]
    fn prompt_is_verbatim() {
        assert!(TASK_EVALUATOR_SYSTEM_PROMPT
            .starts_with("You are the Task Gamification & Complexity Evaluator for Covenant."));
        assert!(TASK_EVALUATOR_SYSTEM_PROMPT
            .ends_with("Return only the JSON object, with no markdown fences or commentary."));
        assert!(TASK_EVALUATOR_SYSTEM_PROMPT.contains("xp_reward: integer within tier bounds"));
    }

    #[test]
    fn body_includes_json_mode_and_omits_temperature_for_reasoning_models() {
        let body = build_task_evaluation_body("gpt-6-luna", "Write a blog post", false, true);
        assert_eq!(body["response_format"], json!({ "type": "json_object" }));
        assert!(body.get("temperature").is_none());
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["content"], "Write a blog post");

        let body = build_task_evaluation_body("glm-5.3", "task", true, false);
        assert_eq!(body["temperature"], 0.2);
        assert!(body.get("response_format").is_none());
    }

    #[test]
    fn parses_chat_completion_content() {
        let payload = json!({
            "choices": [{
                "message": {
                    "content": "{\"tier\":\"HARD\",\"xp_reward\":200,\"estimated_minutes\":90,\"category_tag\":\"Dev\",\"action_type\":\"deep_work\",\"rationale\":\"complex implementation\"}"
                }
            }]
        });
        let evaluation = parse_task_evaluation_response(&payload).expect("evaluation");
        assert_eq!(evaluation.tier, TaskTier::Hard);
        assert_eq!(evaluation.xp_reward, 200);
        assert_eq!(evaluation.estimated_minutes, 90);
        assert_eq!(evaluation.category_tag, TaskCategory::Dev);
        assert_eq!(evaluation.rationale, "complex implementation");

        assert!(parse_task_evaluation_response(&json!({})).is_none());
        assert!(parse_task_evaluation_response(&json!({ "choices": [] })).is_none());
        assert!(parse_task_evaluation_response(&json!({
            "choices": [{ "message": { "content": "not json" } }]
        }))
        .is_none());
    }

    #[tokio::test]
    async fn evaluates_with_the_provider() {
        let transport = MockTransport::new();
        transport.enqueue_json(&json!({
            "choices": [{ "message": {
                "content": "```json\n{\"tier\":\"EASY\",\"xp_reward\":50,\"estimated_minutes\":20,\"category_tag\":\"Writing\",\"action_type\":\"quick_action\",\"rationale\":\"short task\"}\n```"
            } }]
        }));
        let evaluation =
            evaluate_task(&transport, &context(ChatProviderId::Openai), "draft email").await;
        assert_eq!(evaluation.tier, TaskTier::Easy);
        assert_eq!(evaluation.xp_reward, 50);
        let request = transport.last_request().expect("request");
        assert_eq!(request.url, "https://api.openai.com/v1/chat/completions");
        assert_eq!(request.timeout_ms, Some(TASK_EVALUATION_TIMEOUT_MS));
    }

    #[tokio::test]
    async fn falls_back_to_the_heuristic_on_any_failure() {
        let transport = MockTransport::new();
        transport.enqueue_text(500, "nope");
        let evaluation =
            evaluate_task(&transport, &context(ChatProviderId::Openai), "fix a bug").await;
        assert_eq!(evaluation, heuristic_evaluation("fix a bug"));

        let transport = MockTransport::new();
        let evaluation =
            evaluate_task(&transport, &context(ChatProviderId::Openai), "fix a bug").await;
        assert_eq!(evaluation, heuristic_evaluation("fix a bug"));
    }

    #[tokio::test]
    async fn opencode_retries_without_json_mode() {
        let transport = MockTransport::new();
        transport.enqueue_text(400, "response_format unsupported");
        transport.enqueue_json(&json!({
            "choices": [{ "message": {
                "content": "{\"tier\":\"TRIVIAL\",\"xp_reward\":20,\"estimated_minutes\":5,\"category_tag\":\"Admin\",\"action_type\":\"quick_action\",\"rationale\":\"tiny task\"}"
            } }]
        }));
        let evaluation = evaluate_task(
            &transport,
            &context(ChatProviderId::Opencode),
            "reply to a message",
        )
        .await;
        assert_eq!(evaluation.tier, TaskTier::Trivial);
        assert_eq!(transport.request_count(), 2);
        let second = transport
            .last_request()
            .and_then(|request| request.json_body());
        assert!(second.expect("body").get("response_format").is_none());
    }
}
