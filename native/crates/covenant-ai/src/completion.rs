//! Non-streaming chat completion with the MCP/builtin tool loop
//! (`src/main/openai/completion.ts`).
//!
//! Used by small internal callers (recaps, OCR, summaries) that need a plain
//! string instead of a stream. The loop caps at `MAX_MCP_TOOL_ROUNDS`
//! *attempts* (unlike the streaming loop's `0..=5` rounds), matching the
//! TypeScript implementation.

use serde_json::Value;

use futures_util::StreamExt;

use crate::error::{AiError, AiResult};
use crate::params::{
    build_responses_body_from_input, endpoint_url, RequestFamily, ResponseParams, ToolDefinition,
    MAX_MCP_TOOL_ROUNDS, MAX_PARALLEL_MCP_CALLS,
};
use crate::stream::{
    extract_function_calls, sanitize_response_output, FunctionCall, ToolCatalog, ToolError,
    ToolInvoker, TOO_MANY_TOOL_ROUNDS_MESSAGE,
};
use crate::transport::{HttpRequest, HttpTransport};

/// Returned when the model produced no text at all.
pub const NO_RESPONSE_MESSAGE: &str = "No response from model.";

/// Everything a non-streaming completion needs.
#[derive(Debug, Clone)]
pub struct CompletionConfig {
    pub provider: covenant_core::models::ChatProviderId,
    pub model: String,
    pub base_url: String,
    pub headers: Vec<(String, String)>,
    pub params: ResponseParams,
    pub tools: Vec<ToolDefinition>,
    pub catalog: ToolCatalog,
    pub max_output_tokens: Option<u64>,
    pub request_timeout_ms: Option<u64>,
}

/// `response.output_text.trim()`, falling back to joining message text parts.
pub fn extract_output_text(payload: &Value) -> String {
    if let Some(text) = payload.get("output_text").and_then(Value::as_str) {
        return text.trim().to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(items) = payload.get("output").and_then(Value::as_array) {
        for item in items {
            if item.get("type").and_then(Value::as_str) != Some("message") {
                continue;
            }
            if let Some(content) = item.get("content").and_then(Value::as_array) {
                for part in content {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        parts.push(text.to_string());
                    }
                }
            }
        }
    }
    parts.join("\n").trim().to_string()
}

async fn run_tool(
    invoker: &dyn ToolInvoker,
    catalog: &ToolCatalog,
    call: &FunctionCall,
) -> Result<String, AiError> {
    let known = catalog.is_builtin(&call.name) || catalog.mcp(&call.name).is_some();
    if !known {
        return Ok(format!("Tool {} is unavailable.", call.name));
    }
    match invoker.invoke(&call.name, &call.arguments).await {
        Ok(invocation) => Ok(invocation.content),
        Err(ToolError(message)) => Err(AiError::message(message)),
    }
}

async fn run_tools(
    invoker: &dyn ToolInvoker,
    catalog: &ToolCatalog,
    calls: &[FunctionCall],
) -> AiResult<Vec<String>> {
    let futures = calls
        .iter()
        .enumerate()
        .map(|(index, call)| async move { (index, run_tool(invoker, catalog, call).await) });
    let mut outcomes: Vec<(usize, AiResult<String>)> = futures_util::stream::iter(futures)
        .buffer_unordered(MAX_PARALLEL_MCP_CALLS)
        .collect()
        .await;
    outcomes.sort_by_key(|(index, _)| *index);

    let mut outputs = Vec::with_capacity(outcomes.len());
    for (_, outcome) in outcomes {
        outputs.push(outcome?);
    }
    Ok(outputs)
}

/// Runs the non-streaming Responses call, executing tools until the model
/// answers with text.
pub async fn complete_chat(
    transport: &dyn HttpTransport,
    config: &CompletionConfig,
    initial_input: Vec<Value>,
    invoker: &dyn ToolInvoker,
) -> AiResult<String> {
    let endpoint = endpoint_url(&config.base_url, RequestFamily::Responses);
    let mut input = initial_input;

    for _attempt in 0..MAX_MCP_TOOL_ROUNDS {
        let body = build_responses_body_from_input(
            &config.model,
            &input,
            &config.params,
            &config.tools,
            false,
            config.max_output_tokens,
            None,
            None,
        );
        let request = HttpRequest::post_json(endpoint.clone(), &body)
            .with_headers(config.headers.clone())
            .with_timeout_ms(config.request_timeout_ms);

        let response = transport.send(request).await?;
        if !response.is_success() {
            return Err(AiError::Http {
                status: response.status,
                message: response.text().trim().chars().take(400).collect(),
            });
        }
        let payload = response
            .json_value()
            .ok_or_else(|| AiError::InvalidResponse("completion response was not JSON".into()))?;

        let output = payload
            .get("output")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let calls = extract_function_calls(&output);
        if calls.is_empty() {
            let text = extract_output_text(&payload);
            return Ok(if text.is_empty() {
                NO_RESPONSE_MESSAGE.to_string()
            } else {
                text
            });
        }

        let mut continuation = sanitize_response_output(&output, config.provider);
        let outputs = run_tools(invoker, &config.catalog, &calls).await?;
        for (call, output) in calls.iter().zip(outputs) {
            continuation.push(serde_json::json!({
                "type": "function_call_output",
                "call_id": call.call_id.clone(),
                "output": output
            }));
        }
        input.extend(continuation);
    }

    Ok(TOO_MANY_TOOL_ROUNDS_MESSAGE.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::ReasoningParams;
    use crate::stream::{BuiltinTool, McpToolEntry, ToolInvocation};
    use crate::transport::{MockTransport, ReqwestTransport};
    use async_trait::async_trait;
    use covenant_core::models::ChatProviderId;
    use serde_json::json;

    fn config() -> CompletionConfig {
        CompletionConfig {
            provider: ChatProviderId::Openai,
            model: "gpt-6-luna".into(),
            base_url: "https://api.openai.com/v1".into(),
            headers: vec![("Authorization".into(), "Bearer sk-test".into())],
            params: ResponseParams {
                instructions: "sys".into(),
                reasoning: Some(ReasoningParams {
                    effort: "low".into(),
                    summary: "auto".into(),
                }),
                temperature: None,
            },
            tools: Vec::new(),
            catalog: ToolCatalog::new(
                vec![BuiltinTool::new("render_ui", "ui")],
                vec![McpToolEntry::new("mcp_files_read", "read", "Files", "s1")],
            ),
            max_output_tokens: None,
            request_timeout_ms: Some(1_000),
        }
    }

    struct EchoInvoker;

    #[async_trait]
    impl ToolInvoker for EchoInvoker {
        async fn invoke(&self, name: &str, _arguments: &str) -> Result<ToolInvocation, ToolError> {
            Ok(ToolInvocation::text(format!("{name} done")))
        }
    }

    fn input() -> Vec<Value> {
        vec![json!({ "role": "user", "content": "hello" })]
    }

    #[tokio::test]
    async fn returns_output_text_and_never_requests_streaming() {
        let transport = MockTransport::new();
        transport.enqueue_json(&json!({ "output_text": "  answer  ", "output": [] }));
        let text = complete_chat(&transport, &config(), input(), &EchoInvoker)
            .await
            .expect("completion");
        assert_eq!(text, "answer");
        let body = transport
            .last_request()
            .and_then(|request| request.json_body());
        let body = body.expect("body");
        assert!(body.get("stream").is_none());
        assert_eq!(body["input"][0]["role"], "user");
    }

    #[tokio::test]
    async fn falls_back_to_message_content_and_no_response_message() {
        let transport = MockTransport::new();
        transport.enqueue_json(&json!({
            "output": [{ "type": "message", "content": [{ "type": "output_text", "text": "from output" }] }]
        }));
        let text = complete_chat(&transport, &config(), input(), &EchoInvoker)
            .await
            .expect("completion");
        assert_eq!(text, "from output");

        let transport = MockTransport::new();
        transport.enqueue_json(&json!({ "output": [] }));
        let text = complete_chat(&transport, &config(), input(), &EchoInvoker)
            .await
            .expect("completion");
        assert_eq!(text, NO_RESPONSE_MESSAGE);
    }

    #[tokio::test]
    async fn executes_tool_rounds_and_appends_outputs() {
        let transport = MockTransport::new();
        transport.enqueue_json(&json!({
            "output": [{
                "type": "function_call",
                "id": "fc1",
                "call_id": "call1",
                "name": "mcp_files_read",
                "arguments": "{}"
            }]
        }));
        transport.enqueue_json(&json!({ "output_text": "finished", "output": [] }));

        let text = complete_chat(&transport, &config(), input(), &EchoInvoker)
            .await
            .expect("completion");
        assert_eq!(text, "finished");
        assert_eq!(transport.request_count(), 2);
        let body = transport
            .last_request()
            .and_then(|request| request.json_body());
        let input = body
            .and_then(|body| body["input"].as_array().cloned())
            .unwrap_or_default();
        assert!(input.iter().any(|item| {
            item["type"] == "function_call_output"
                && item["call_id"] == "call1"
                && item["output"] == "mcp_files_read done"
        }));
    }

    #[tokio::test]
    async fn reports_unavailable_tools_to_the_model() {
        let transport = MockTransport::new();
        transport.enqueue_json(&json!({
            "output": [{
                "type": "function_call",
                "id": "fc1",
                "call_id": "call1",
                "name": "ghost",
                "arguments": "{}"
            }]
        }));
        transport.enqueue_json(&json!({ "output_text": "ok", "output": [] }));
        let text = complete_chat(&transport, &config(), input(), &EchoInvoker)
            .await
            .expect("completion");
        assert_eq!(text, "ok");
        let body = transport
            .last_request()
            .and_then(|request| request.json_body());
        let input = body
            .and_then(|body| body["input"].as_array().cloned())
            .unwrap_or_default();
        assert!(input
            .iter()
            .any(|item| item["output"] == "Tool ghost is unavailable."));
    }

    #[tokio::test]
    async fn caps_the_tool_loop_at_five_attempts() {
        let transport = MockTransport::new();
        for _ in 0..MAX_MCP_TOOL_ROUNDS {
            transport.enqueue_json(&json!({
                "output": [{
                    "type": "function_call",
                    "id": "fc1",
                    "call_id": "call1",
                    "name": "mcp_files_read",
                    "arguments": "{}"
                }]
            }));
        }
        let text = complete_chat(&transport, &config(), input(), &EchoInvoker)
            .await
            .expect("completion");
        assert_eq!(text, TOO_MANY_TOOL_ROUNDS_MESSAGE);
        assert_eq!(transport.request_count(), MAX_MCP_TOOL_ROUNDS);
    }

    #[tokio::test]
    async fn surfaces_http_and_transport_errors() {
        let transport = MockTransport::new();
        transport.enqueue_text(429, "slow down");
        let error = complete_chat(&transport, &config(), input(), &EchoInvoker)
            .await
            .expect_err("http error");
        assert!(format!("{error}").contains("HTTP 429"));

        let transport = MockTransport::new();
        let error = complete_chat(&transport, &config(), input(), &EchoInvoker)
            .await
            .expect_err("transport error");
        assert!(matches!(error, AiError::Transport(_)));
    }

    #[test]
    fn reqwest_transport_still_builds_offline() {
        assert!(ReqwestTransport::new().is_ok());
    }
}
