//! OpenCode gateway provider.
//!
//! OpenCode exposes one OpenAI-compatible root per plan
//! (`/inference/go/openai/v1` or `/inference/openai/v1`) and routes each model
//! through the wire API declared by the live catalog (`api.responses`,
//! `api.chat-completions`, `api.messages`, `api.generate-content`). This module
//! implements:
//!
//! * `responses` — delegated to [`crate::openai::ResponsesClient`] (full parity:
//!   reasoning, tools, sources, usage);
//! * `chat-completions` — full parity, including `reasoning_content` deltas,
//!   tool calls and the tool loop;
//! * `messages` (Anthropic) — payload + text/thinking delta parsing. Tool
//!   calling is intentionally not implemented on this route: the gateway's
//!   tool schema differs from the Responses contract and no catalog model we
//!   ship needs it for chat.
//! * `generate-content` (Gemini) — payload + text/thought delta parsing. Tool
//!   calling is not implemented for the same reason.
//!
//! Endpoints assumed for the non-OpenAI routes (same gateway root):
//! `{base}/messages` and `{base}/models/{model}:streamGenerateContent?alt=sse`
//! (`:generateContent` when not streaming).

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use covenant_core::chat::{ChatMessage, ChatRole, ChatStreamEvent, ChatStreamEventType, ChatUsage};
use covenant_core::models::{
    get_chat_model, AiModelOption, ChatProviderId, NativeApiFamily, OpenCodePlan, WebSearchSupport,
};

use crate::error::AiError;
use crate::http::{
    extract_error_message, read_stream_body, with_cancellation, SseReader, DEFAULT_APP_VERSION,
    MAX_ERROR_BODY_BYTES,
};
use crate::openai::ResponsesClient;
use crate::provider::{
    chat_completions_messages, stream_event, ChatProvider, ChatRequest, ChatSink, EventEmitter,
    ResolvedModel, StreamSummary, ToolCall, ToolDefinition, ToolKind, WebSearchMode,
    MAX_TOOL_ROUNDS,
};
use crate::transport::{HttpMethod, HttpRequest, HttpTransport};

/// OpenCode origin.
pub const OPENCODE_ORIGIN: &str = "https://opencode.ai";
/// OpenAI-compatible root for the Go plan.
pub const OPENCODE_GO_BASE_URL: &str = "https://opencode.ai/inference/go/openai/v1";
/// OpenAI-compatible root for the pay-as-you-go plan.
pub const OPENCODE_PAYG_BASE_URL: &str = "https://opencode.ai/inference/openai/v1";
/// Provider label used in error messages.
pub const OPENCODE_LABEL: &str = "OpenCode";
/// Anthropic wire version header sent on the `messages` route.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";
/// Default `max_tokens` for the Anthropic route.
pub const DEFAULT_ANTHROPIC_MAX_TOKENS: u32 = 4_096;

/// Gateway root for a plan (`getOpenCodeBaseUrl`).
pub const fn base_url_for_plan(plan: OpenCodePlan) -> &'static str {
    match plan {
        OpenCodePlan::Go => OPENCODE_GO_BASE_URL,
        OpenCodePlan::Payg => OPENCODE_PAYG_BASE_URL,
    }
}

/// Permissive option used when a model id is not in the static catalog
/// (context 1M, tools on, temperature accepted, web search as a tool).
pub fn fallback_model_option(provider: ChatProviderId, model_id: &str) -> AiModelOption {
    AiModelOption {
        provider,
        id: model_id.to_string(),
        label: model_id.to_string(),
        max_context_tokens: 1_000_000,
        supports_extended_params: false,
        supports_tools: true,
        supports_reasoning: false,
        reasoning_efforts: Vec::new(),
        supports_temperature: true,
        supports_vision: false,
        web_search: WebSearchSupport::Tool,
        native_api: None,
        pricing: None,
    }
}

/// OpenCode chat provider.
pub struct OpenCodeProvider {
    transport: Arc<dyn HttpTransport>,
    api_key: String,
    plan: OpenCodePlan,
    model: String,
    session_id: String,
    model_option: AiModelOption,
    version: String,
}

impl OpenCodeProvider {
    /// Builds a provider. `session_id` is normalized to `ses_<id>`.
    pub fn new(
        transport: Arc<dyn HttpTransport>,
        api_key: impl Into<String>,
        plan: OpenCodePlan,
        model: impl Into<String>,
        session_id: Option<&str>,
    ) -> Result<Self, AiError> {
        let api_key = api_key.into();
        if api_key.trim().is_empty() {
            return Err(AiError::MissingOpenCodeKey);
        }
        let raw_model = model.into();
        let model = if raw_model.trim().is_empty() {
            covenant_core::models::DEFAULT_OPENCODE_CHAT_MODEL.to_string()
        } else {
            raw_model.trim().to_string()
        };
        let model_option = get_chat_model(ChatProviderId::Opencode, &model)
            .unwrap_or_else(|| fallback_model_option(ChatProviderId::Opencode, &model));
        Ok(Self {
            transport,
            api_key,
            plan,
            model,
            session_id: crate::provider::normalize_session_id(session_id),
            model_option,
            version: DEFAULT_APP_VERSION.to_string(),
        })
    }

    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }

    pub fn with_model_option(mut self, option: AiModelOption) -> Self {
        self.model_option = option;
        self
    }

    pub fn plan(&self) -> OpenCodePlan {
        self.plan
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn base_url(&self) -> &'static str {
        base_url_for_plan(self.plan)
    }

    pub fn model_option(&self) -> &AiModelOption {
        &self.model_option
    }

    /// Wire API for a model id (chat model, or the title model).
    pub fn native_api_for(&self, model: &str) -> NativeApiFamily {
        if model == self.model {
            self.model_option
                .native_api
                .unwrap_or(NativeApiFamily::Responses)
        } else {
            get_chat_model(ChatProviderId::Opencode, model)
                .and_then(|option| option.native_api)
                .unwrap_or(NativeApiFamily::Responses)
        }
    }

    /// Model option used for `model` (falls back to the permissive option).
    pub fn model_option_for(&self, model: &str) -> AiModelOption {
        if model == self.model {
            self.model_option.clone()
        } else {
            get_chat_model(ChatProviderId::Opencode, model)
                .unwrap_or_else(|| fallback_model_option(ChatProviderId::Opencode, model))
        }
    }

    /// Responses client bound to this gateway, session and model.
    pub fn responses_client(&self, model: &str) -> ResponsesClient {
        ResponsesClient::new(self.transport.clone(), self.api_key.clone())
            .with_base_url(self.base_url())
            .with_label(OPENCODE_LABEL)
            .with_provider(ChatProviderId::Opencode)
            .with_version(self.version.clone())
            .with_model_option(Some(self.model_option_for(model)))
            .with_headers(self.session_headers())
    }

    fn session_headers(&self) -> Vec<(String, String)> {
        vec![
            ("x-opencode-session".to_string(), self.session_id.clone()),
            (
                "User-Agent".to_string(),
                crate::http::user_agent(&self.version),
            ),
        ]
    }

    fn headers(&self, stream: bool) -> Vec<(String, String)> {
        let mut headers = vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            (
                "Accept".to_string(),
                if stream {
                    "text/event-stream".to_string()
                } else {
                    "application/json".to_string()
                },
            ),
            (
                "Authorization".to_string(),
                format!("Bearer {}", self.api_key),
            ),
        ];
        headers.extend(self.session_headers());
        headers
    }

    fn request(&self, url: String, payload: &Value, stream: bool) -> HttpRequest {
        let body = match serde_json::to_vec(payload) {
            Ok(body) => body,
            Err(_) => b"null".to_vec(),
        };
        HttpRequest {
            method: HttpMethod::Post,
            url,
            headers: self.headers(stream),
            body: Some(body),
            timeout_ms: None,
        }
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.base_url().trim_end_matches('/'), path)
    }

    /// Wire payload for this provider's route (used by tests and diagnostics).
    pub fn build_payload(&self, request: &ChatRequest, stream: bool) -> Value {
        match self.native_api_for(&request.model) {
            NativeApiFamily::Responses => {
                let input = crate::provider::responses_input(&request.messages);
                self.responses_client(&request.model)
                    .build_payload(request, stream, &input)
            }
            NativeApiFamily::ChatCompletions => {
                self.build_chat_completions_payload(request, stream)
            }
            NativeApiFamily::Messages => self.build_messages_payload(request, stream),
            NativeApiFamily::GenerateContent => {
                self.build_generate_content_payload(request, stream)
            }
        }
    }

    /// Chat Completions payload (`{model, messages, stream, tools, ...}`).
    pub fn build_chat_completions_payload(&self, request: &ChatRequest, stream: bool) -> Value {
        let option = self.model_option_for(&request.model);
        let resolved = ResolvedModel::new(ChatProviderId::Opencode, &request.model, Some(&option));

        let mut payload = json!({
            "model": request.model,
            "messages": chat_completions_messages(&request.messages),
        });
        if stream {
            payload["stream"] = json!(true);
            payload["stream_options"] = json!({ "include_usage": true });
        }
        if let Some(effort) = resolved.effective_effort(request.reasoning_effort.as_deref()) {
            payload["reasoning_effort"] = json!(effort);
        } else if let Some(temperature) = resolved.effective_temperature(request.temperature) {
            payload["temperature"] = json!(temperature);
        }
        if let Some(max_output_tokens) = request.max_output_tokens {
            payload["max_tokens"] = json!(max_output_tokens);
        }

        let mut tools: Vec<Value> = request
            .tools
            .iter()
            .map(ToolDefinition::to_chat_completions_value)
            .collect();
        if request.web_search == WebSearchMode::Tool {
            // Chat Completions nests the function definition under `function`.
            let definition = crate::provider::web_search_tool_definition();
            tools.push(json!({
                "type": "function",
                "function": {
                    "name": definition["name"].clone(),
                    "description": definition["description"].clone(),
                    "parameters": definition["parameters"].clone(),
                }
            }));
        }
        if !tools.is_empty() {
            payload["tools"] = Value::Array(tools);
        }
        payload
    }

    /// Anthropic `messages` payload.
    pub fn build_messages_payload(&self, request: &ChatRequest, stream: bool) -> Value {
        let option = self.model_option_for(&request.model);
        let resolved = ResolvedModel::new(ChatProviderId::Opencode, &request.model, Some(&option));

        let mut payload = json!({
            "model": request.model,
            "max_tokens": request.max_output_tokens.unwrap_or(DEFAULT_ANTHROPIC_MAX_TOKENS),
            "messages": anthropic_messages(&request.messages),
        });
        if stream {
            payload["stream"] = json!(true);
        }
        let instructions = request.instructions_text();
        if !instructions.is_empty() {
            payload["system"] = json!(instructions);
        }
        if let Some(temperature) = resolved.effective_temperature(request.temperature) {
            payload["temperature"] = json!(temperature);
        }
        payload
    }

    /// Gemini `generateContent` payload.
    pub fn build_generate_content_payload(&self, request: &ChatRequest, _stream: bool) -> Value {
        let option = self.model_option_for(&request.model);
        let resolved = ResolvedModel::new(ChatProviderId::Opencode, &request.model, Some(&option));

        let mut generation_config = serde_json::Map::new();
        if let Some(max_output_tokens) = request.max_output_tokens {
            generation_config.insert("maxOutputTokens".to_string(), json!(max_output_tokens));
        }
        if let Some(temperature) = resolved.effective_temperature(request.temperature) {
            generation_config.insert("temperature".to_string(), json!(temperature));
        }

        let mut payload = json!({
            "contents": gemini_contents(&request.messages),
        });
        let instructions = request.instructions_text();
        if !instructions.is_empty() {
            payload["systemInstruction"] = json!({ "parts": [{ "text": instructions }] });
        }
        if !generation_config.is_empty() {
            payload["generationConfig"] = Value::Object(generation_config);
        }
        payload
    }

    fn gemini_url(&self, model: &str, stream: bool) -> String {
        if stream {
            self.endpoint(&format!("/models/{model}:streamGenerateContent?alt=sse"))
        } else {
            self.endpoint(&format!("/models/{model}:generateContent"))
        }
    }

    fn messages_url(&self) -> String {
        self.endpoint("/messages")
    }

    async fn stream_chat_completions(
        &self,
        request: &ChatRequest,
        sink: &mut dyn ChatSink,
    ) -> Result<StreamSummary, AiError> {
        let mut summary = StreamSummary {
            model: request.model.clone(),
            ..StreamSummary::default()
        };
        let mut emitter =
            EventEmitter::new(request.stream_id.clone(), request.delta_flush_ms, sink);
        let mut messages = chat_completions_messages(&request.messages);
        let round_limit = request.tool_rounds.min(MAX_TOOL_ROUNDS);
        let cancel = request.cancel.as_ref();

        for round in 0..=round_limit {
            if cancel.is_some_and(|token| token.is_cancelled()) {
                summary.stopped = true;
                crate::provider::emit_done(&mut emitter, request, &summary, true);
                return Ok(summary);
            }

            let payload = {
                let mut payload = self.build_chat_completions_payload(request, true);
                payload["messages"] = Value::Array(messages.clone());
                payload
            };
            let url = self.endpoint(crate::openai::CHAT_COMPLETIONS_PATH);
            let http = self.request(url, &payload, true);
            let response = match with_cancellation(cancel, async {
                self.transport
                    .send_stream(http)
                    .await
                    .map_err(|error| error.into_ai(OPENCODE_LABEL))
            })
            .await
            {
                Ok(response) => response,
                Err(AiError::Cancelled) => {
                    summary.stopped = true;
                    crate::provider::emit_done(&mut emitter, request, &summary, true);
                    return Ok(summary);
                }
                Err(error) => return Ok(fail_stream(&mut emitter, request, summary, error)),
            };

            if !response.is_success() {
                let status = response.status;
                let body = read_stream_body(response.body, MAX_ERROR_BODY_BYTES).await;
                let detail = extract_error_message(&body)
                    .map(|message| format!(": {message}"))
                    .unwrap_or_default();
                let error = AiError::http(OPENCODE_LABEL, status, detail);
                return Ok(fail_stream(&mut emitter, request, summary, error));
            }

            let mut state = ChatRoundState::default();
            let mut reader = SseReader::new(response.body);
            while let Some(item) = reader.next().await {
                if cancel.is_some_and(|token| token.is_cancelled()) {
                    summary.stopped = true;
                    crate::provider::emit_done(&mut emitter, request, &summary, true);
                    return Ok(summary);
                }
                let sse = match item {
                    Ok(sse) => sse,
                    Err(error) => {
                        let error = error.into_ai(OPENCODE_LABEL);
                        return Ok(fail_stream(&mut emitter, request, summary, error));
                    }
                };
                if sse.is_done() {
                    break;
                }
                let Some(payload) = sse.json() else {
                    continue;
                };
                if let Some(model) = payload.get("model").and_then(Value::as_str) {
                    summary.model = model.to_string();
                }
                if let Some(usage) = crate::provider::chat_completions_usage(payload.get("usage")) {
                    state.usage = Some(usage);
                }
                let Some(choice) = payload
                    .get("choices")
                    .and_then(Value::as_array)
                    .and_then(|choices| choices.first())
                else {
                    continue;
                };
                if let Some(delta) = choice.get("delta") {
                    if let Some(text) = delta.get("content").and_then(Value::as_str) {
                        if !text.is_empty() {
                            state.content.push_str(text);
                            emitter.send(ChatStreamEvent::content(&request.stream_id, text));
                        }
                    }
                    for key in ["reasoning_content", "reasoning"] {
                        if let Some(reasoning) = delta.get(key).and_then(Value::as_str) {
                            if !reasoning.is_empty() {
                                state.start_reasoning(&request.stream_id, &mut emitter);
                                emitter.send(ChatStreamEvent::reasoning_delta(
                                    &request.stream_id,
                                    REASONING_ITEM_ID,
                                    reasoning,
                                ));
                            }
                        }
                    }
                    if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                        state.merge_tool_call_deltas(request, tool_calls, &mut emitter);
                    }
                }
                if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                    state.finish_reason = Some(reason.to_string());
                }
            }

            state.finish_reasoning(&request.stream_id, &mut emitter);
            summary.usage = state.usage.clone().or(summary.usage);

            let calls = state.tool_calls(request);
            if calls.is_empty() {
                summary.stopped = state.finish_reason.as_deref() == Some("length");
                crate::provider::emit_done(&mut emitter, request, &summary, summary.stopped);
                return Ok(summary);
            }

            let Some(invoker) = request.tool_invoker.clone() else {
                for call in &calls {
                    crate::provider::emit_tool_result(
                        &mut emitter,
                        request,
                        call,
                        covenant_core::chat::ToolStatus::Error,
                        "Tool execution is not available.",
                    );
                }
                crate::provider::emit_done(&mut emitter, request, &summary, false);
                return Ok(summary);
            };

            if round >= round_limit {
                summary.stopped = true;
                crate::provider::emit_done(&mut emitter, request, &summary, true);
                return Ok(summary);
            }

            for call in &calls {
                let query = if call.kind == ToolKind::Builtin {
                    builtin_query(&call.arguments).unwrap_or_else(|| call.name.clone())
                } else {
                    call.name.clone()
                };
                let mut event = stream_event(&request.stream_id, ChatStreamEventType::ToolQuery);
                event.item_id = Some(call.item_id.clone());
                event.query = Some(query);
                emitter.send(event);
            }

            let outcomes = crate::provider::execute_tool_calls(
                request,
                &calls,
                invoker.as_ref(),
                &mut emitter,
            )
            .await;

            let mut assistant_tool_calls = Vec::with_capacity(calls.len());
            for call in &calls {
                assistant_tool_calls.push(json!({
                    "id": call.call_id,
                    "type": "function",
                    "function": { "name": call.name, "arguments": call.arguments },
                }));
            }
            messages.push(json!({
                "role": "assistant",
                "content": if state.content.is_empty() { Value::Null } else { json!(state.content) },
                "tool_calls": assistant_tool_calls,
            }));
            for (call, outcome) in calls.iter().zip(outcomes) {
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call.call_id,
                    "content": outcome.content,
                }));
            }
        }

        summary.stopped = true;
        crate::provider::emit_done(&mut emitter, request, &summary, true);
        Ok(summary)
    }

    async fn stream_messages(
        &self,
        request: &ChatRequest,
        sink: &mut dyn ChatSink,
    ) -> Result<StreamSummary, AiError> {
        let mut summary = StreamSummary {
            model: request.model.clone(),
            ..StreamSummary::default()
        };
        let mut emitter =
            EventEmitter::new(request.stream_id.clone(), request.delta_flush_ms, sink);
        let payload = self.build_messages_payload(request, true);

        let mut headers = self.headers(true);
        headers.push((
            "anthropic-version".to_string(),
            ANTHROPIC_VERSION.to_string(),
        ));
        let http = HttpRequest {
            method: HttpMethod::Post,
            url: self.messages_url(),
            headers,
            body: Some(serde_json::to_vec(&payload).unwrap_or_else(|_| b"null".to_vec())),
            timeout_ms: None,
        };
        let response = with_cancellation(request.cancel.as_ref(), async {
            self.transport
                .send_stream(http)
                .await
                .map_err(|error| error.into_ai(OPENCODE_LABEL))
        })
        .await;

        let response = match response {
            Ok(response) => response,
            Err(AiError::Cancelled) => {
                summary.stopped = true;
                crate::provider::emit_done(&mut emitter, request, &summary, true);
                return Ok(summary);
            }
            Err(error) => return Ok(fail_stream(&mut emitter, request, summary, error)),
        };

        if !response.is_success() {
            let status = response.status;
            let body = read_stream_body(response.body, MAX_ERROR_BODY_BYTES).await;
            let detail = extract_error_message(&body)
                .map(|message| format!(": {message}"))
                .unwrap_or_default();
            let error = AiError::http(OPENCODE_LABEL, status, detail);
            return Ok(fail_stream(&mut emitter, request, summary, error));
        }

        let mut usage = ChatUsage::default();
        let mut reasoning_started = false;
        let mut reader = SseReader::new(response.body);
        while let Some(item) = reader.next().await {
            if request
                .cancel
                .as_ref()
                .is_some_and(|token| token.is_cancelled())
            {
                summary.stopped = true;
                crate::provider::emit_done(&mut emitter, request, &summary, true);
                return Ok(summary);
            }
            let sse = match item {
                Ok(sse) => sse,
                Err(error) => {
                    let error = error.into_ai(OPENCODE_LABEL);
                    return Ok(fail_stream(&mut emitter, request, summary, error));
                }
            };
            if sse.is_done() {
                break;
            }
            let Some(payload) = sse.json() else {
                continue;
            };
            let event_type = payload
                .get("type")
                .and_then(Value::as_str)
                .or(sse.event.as_deref())
                .unwrap_or_default();

            match event_type {
                "message_start" => {
                    if let Some(message) = payload.get("message") {
                        if let Some(model) = message.get("model").and_then(Value::as_str) {
                            summary.model = model.to_string();
                        }
                        if let Some(usage_value) = message.get("usage") {
                            apply_anthropic_usage(&mut usage, usage_value, false);
                        }
                    }
                }
                "content_block_delta" => {
                    if let Some(delta) = payload.get("delta") {
                        match delta.get("type").and_then(Value::as_str) {
                            Some("text_delta") => {
                                if let Some(text) = delta.get("text").and_then(Value::as_str) {
                                    if !text.is_empty() {
                                        emitter.send(ChatStreamEvent::content(
                                            &request.stream_id,
                                            text,
                                        ));
                                    }
                                }
                            }
                            Some("thinking_delta") => {
                                if let Some(text) = delta.get("thinking").and_then(Value::as_str) {
                                    if !text.is_empty() {
                                        if !reasoning_started {
                                            reasoning_started = true;
                                            emit_reasoning_start(&request.stream_id, &mut emitter);
                                        }
                                        emitter.send(ChatStreamEvent::reasoning_delta(
                                            &request.stream_id,
                                            REASONING_ITEM_ID,
                                            text,
                                        ));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "message_delta" => {
                    if let Some(usage_value) = payload.get("usage") {
                        apply_anthropic_usage(&mut usage, usage_value, true);
                    }
                    if let Some(reason) = payload
                        .get("delta")
                        .and_then(|delta| delta.get("stop_reason"))
                        .and_then(Value::as_str)
                    {
                        if reason == "max_tokens" {
                            summary.stopped = true;
                        }
                    }
                }
                "error" => {
                    let message = payload
                        .get("error")
                        .and_then(|error| error.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("The model failed to complete the response.")
                        .to_string();
                    crate::provider::emit_error(&mut emitter, request, &message);
                    summary.error = Some(message);
                    return Ok(summary);
                }
                _ => {}
            }
        }

        if reasoning_started {
            emit_reasoning_end(&request.stream_id, &mut emitter);
        }
        if let (Some(prompt), Some(completion)) = (usage.prompt_tokens, usage.completion_tokens) {
            usage.total_tokens = Some(prompt + completion);
        }
        if !usage.is_empty() {
            summary.usage = Some(usage);
        }
        crate::provider::emit_done(&mut emitter, request, &summary, summary.stopped);
        Ok(summary)
    }

    async fn stream_generate_content(
        &self,
        request: &ChatRequest,
        sink: &mut dyn ChatSink,
    ) -> Result<StreamSummary, AiError> {
        let mut summary = StreamSummary {
            model: request.model.clone(),
            ..StreamSummary::default()
        };
        let mut emitter =
            EventEmitter::new(request.stream_id.clone(), request.delta_flush_ms, sink);
        let payload = self.build_generate_content_payload(request, true);
        let url = self.gemini_url(&request.model, true);

        let http = self.request(url, &payload, true);
        let response = match with_cancellation(request.cancel.as_ref(), async {
            self.transport
                .send_stream(http)
                .await
                .map_err(|error| error.into_ai(OPENCODE_LABEL))
        })
        .await
        {
            Ok(response) => response,
            Err(AiError::Cancelled) => {
                summary.stopped = true;
                crate::provider::emit_done(&mut emitter, request, &summary, true);
                return Ok(summary);
            }
            Err(error) => return Ok(fail_stream(&mut emitter, request, summary, error)),
        };

        if !response.is_success() {
            let status = response.status;
            let body = read_stream_body(response.body, MAX_ERROR_BODY_BYTES).await;
            let detail = extract_error_message(&body)
                .map(|message| format!(": {message}"))
                .unwrap_or_default();
            let error = AiError::http(OPENCODE_LABEL, status, detail);
            return Ok(fail_stream(&mut emitter, request, summary, error));
        }

        let mut reasoning_started = false;
        let mut usage = ChatUsage::default();
        let mut reader = SseReader::new(response.body);
        while let Some(item) = reader.next().await {
            if request
                .cancel
                .as_ref()
                .is_some_and(|token| token.is_cancelled())
            {
                summary.stopped = true;
                crate::provider::emit_done(&mut emitter, request, &summary, true);
                return Ok(summary);
            }
            let sse = match item {
                Ok(sse) => sse,
                Err(error) => {
                    let error = error.into_ai(OPENCODE_LABEL);
                    return Ok(fail_stream(&mut emitter, request, summary, error));
                }
            };
            if sse.is_done() {
                break;
            }
            let Some(payload) = sse.json() else {
                continue;
            };

            if let Some(block) = payload
                .get("promptFeedback")
                .and_then(|feedback| feedback.get("blockReason"))
                .and_then(Value::as_str)
            {
                let message = format!("The prompt was blocked ({block}).");
                crate::provider::emit_error(&mut emitter, request, &message);
                summary.error = Some(message);
                return Ok(summary);
            }

            if let Some(metadata) = payload.get("usageMetadata") {
                apply_gemini_usage(&mut usage, metadata);
            }

            let Some(candidate) = payload
                .get("candidates")
                .and_then(Value::as_array)
                .and_then(|candidates| candidates.first())
            else {
                continue;
            };

            if let Some(parts) = candidate
                .get("content")
                .and_then(|content| content.get("parts"))
                .and_then(Value::as_array)
            {
                for part in parts {
                    let Some(text) = part.get("text").and_then(Value::as_str) else {
                        continue;
                    };
                    if text.is_empty() {
                        continue;
                    }
                    if part.get("thought").and_then(Value::as_bool) == Some(true) {
                        if !reasoning_started {
                            reasoning_started = true;
                            emit_reasoning_start(&request.stream_id, &mut emitter);
                        }
                        emitter.send(ChatStreamEvent::reasoning_delta(
                            &request.stream_id,
                            REASONING_ITEM_ID,
                            text,
                        ));
                    } else {
                        emitter.send(ChatStreamEvent::content(&request.stream_id, text));
                    }
                }
            }

            if candidate.get("finishReason").and_then(Value::as_str) == Some("MAX_TOKENS") {
                summary.stopped = true;
            }
        }

        if reasoning_started {
            emit_reasoning_end(&request.stream_id, &mut emitter);
        }
        if !usage.is_empty() {
            summary.usage = Some(usage);
        }
        crate::provider::emit_done(&mut emitter, request, &summary, summary.stopped);
        Ok(summary)
    }

    async fn complete_chat_completions(&self, request: &ChatRequest) -> Result<String, AiError> {
        let payload = self.build_chat_completions_payload(request, false);
        let url = self.endpoint(crate::openai::CHAT_COMPLETIONS_PATH);
        let http = self.request(url, &payload, false);
        let response = with_cancellation(request.cancel.as_ref(), async {
            self.transport
                .send(http)
                .await
                .map_err(|error| error.into_ai(OPENCODE_LABEL))
        })
        .await?;
        if !response.is_success() {
            return Err(http_error(response.status, &response.text()));
        }
        let value = response
            .json_value()
            .ok_or_else(|| AiError::Provider("OpenCode returned an invalid JSON body.".into()))?;
        Ok(chat_completion_text(&value))
    }

    async fn complete_messages(&self, request: &ChatRequest) -> Result<String, AiError> {
        let payload = self.build_messages_payload(request, false);
        let mut headers = self.headers(false);
        headers.push((
            "anthropic-version".to_string(),
            ANTHROPIC_VERSION.to_string(),
        ));
        let http = HttpRequest {
            method: HttpMethod::Post,
            url: self.messages_url(),
            headers,
            body: Some(serde_json::to_vec(&payload).unwrap_or_else(|_| b"null".to_vec())),
            timeout_ms: None,
        };
        let response = with_cancellation(request.cancel.as_ref(), async {
            self.transport
                .send(http)
                .await
                .map_err(|error| error.into_ai(OPENCODE_LABEL))
        })
        .await?;
        if !response.is_success() {
            return Err(http_error(response.status, &response.text()));
        }
        let value = response
            .json_value()
            .ok_or_else(|| AiError::Provider("OpenCode returned an invalid JSON body.".into()))?;
        Ok(anthropic_text(&value))
    }

    async fn complete_generate_content(&self, request: &ChatRequest) -> Result<String, AiError> {
        let payload = self.build_generate_content_payload(request, false);
        let url = self.gemini_url(&request.model, false);
        let http = self.request(url, &payload, false);
        let response = with_cancellation(request.cancel.as_ref(), async {
            self.transport
                .send(http)
                .await
                .map_err(|error| error.into_ai(OPENCODE_LABEL))
        })
        .await?;
        if !response.is_success() {
            return Err(http_error(response.status, &response.text()));
        }
        let value = response
            .json_value()
            .ok_or_else(|| AiError::Provider("OpenCode returned an invalid JSON body.".into()))?;
        Ok(gemini_text(&value))
    }
}

#[async_trait]
impl ChatProvider for OpenCodeProvider {
    fn provider_id(&self) -> ChatProviderId {
        ChatProviderId::Opencode
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn model_option(&self) -> Option<&AiModelOption> {
        Some(&self.model_option)
    }

    async fn stream(
        &self,
        request: ChatRequest,
        sink: &mut dyn ChatSink,
    ) -> Result<StreamSummary, AiError> {
        match self.native_api_for(&request.model) {
            NativeApiFamily::Responses => {
                self.responses_client(&request.model)
                    .stream(&request, sink)
                    .await
            }
            NativeApiFamily::ChatCompletions => self.stream_chat_completions(&request, sink).await,
            NativeApiFamily::Messages => self.stream_messages(&request, sink).await,
            NativeApiFamily::GenerateContent => self.stream_generate_content(&request, sink).await,
        }
    }

    async fn complete(&self, request: ChatRequest) -> Result<String, AiError> {
        match self.native_api_for(&request.model) {
            NativeApiFamily::Responses => {
                self.responses_client(&request.model)
                    .complete(&request)
                    .await
            }
            NativeApiFamily::ChatCompletions => self.complete_chat_completions(&request).await,
            NativeApiFamily::Messages => self.complete_messages(&request).await,
            NativeApiFamily::GenerateContent => self.complete_generate_content(&request).await,
        }
    }

    async fn title(&self, prompt: &str) -> Result<String, AiError> {
        crate::title::generate(self, prompt).await
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

const REASONING_ITEM_ID: &str = "reasoning";

fn fail_stream(
    emitter: &mut EventEmitter<'_>,
    request: &ChatRequest,
    mut summary: StreamSummary,
    error: AiError,
) -> StreamSummary {
    let message = error.to_string();
    tracing::warn!(error = %message, "OpenCode stream request failed");
    crate::provider::emit_error(emitter, request, &message);
    summary.error = Some(message);
    summary
}

fn http_error(status: u16, body: &str) -> AiError {
    let detail = extract_error_message(body)
        .map(|message| format!(": {message}"))
        .unwrap_or_default();
    tracing::warn!(status, "OpenCode completion failed");
    AiError::http(OPENCODE_LABEL, status, detail)
}

fn builtin_query(arguments: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(arguments).ok()?;
    for key in ["command", "query"] {
        if let Some(text) = parsed.get(key).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn emit_reasoning_start(stream_id: &str, emitter: &mut EventEmitter<'_>) {
    let mut start = stream_event(stream_id, ChatStreamEventType::ReasoningStart);
    start.item_id = Some(REASONING_ITEM_ID.to_string());
    emitter.send(start);

    let mut title = stream_event(stream_id, ChatStreamEventType::ReasoningTitle);
    title.item_id = Some(REASONING_ITEM_ID.to_string());
    title.title = Some("Thinking...".to_string());
    emitter.send(title);
}

fn emit_reasoning_end(stream_id: &str, emitter: &mut EventEmitter<'_>) {
    let mut end = stream_event(stream_id, ChatStreamEventType::ReasoningEnd);
    end.item_id = Some(REASONING_ITEM_ID.to_string());
    end.title = Some("Thinking...".to_string());
    emitter.send(end);
}

/// Streaming state for one Chat Completions round.
#[derive(Debug, Default)]
struct ChatRoundState {
    content: String,
    usage: Option<ChatUsage>,
    finish_reason: Option<String>,
    reasoning_started: bool,
    tool_calls: BTreeMap<usize, ChatToolCall>,
}

#[derive(Debug, Default)]
struct ChatToolCall {
    id: Option<String>,
    name: String,
    arguments: String,
    announced: bool,
}

impl ChatRoundState {
    fn start_reasoning(&mut self, stream_id: &str, emitter: &mut EventEmitter<'_>) {
        if !self.reasoning_started {
            self.reasoning_started = true;
            emit_reasoning_start(stream_id, emitter);
        }
    }

    fn finish_reasoning(&mut self, stream_id: &str, emitter: &mut EventEmitter<'_>) {
        if self.reasoning_started {
            emit_reasoning_end(stream_id, emitter);
        }
    }

    fn merge_tool_call_deltas(
        &mut self,
        request: &ChatRequest,
        deltas: &[Value],
        emitter: &mut EventEmitter<'_>,
    ) {
        for delta in deltas {
            let index = delta
                .get("index")
                .and_then(Value::as_u64)
                .unwrap_or_default() as usize;
            let entry = self.tool_calls.entry(index).or_default();
            if let Some(id) = delta.get("id").and_then(Value::as_str) {
                if !id.trim().is_empty() {
                    entry.id = Some(id.to_string());
                }
            }
            if let Some(function) = delta.get("function") {
                if let Some(name) = function.get("name").and_then(Value::as_str) {
                    if !name.is_empty() {
                        entry.name = name.to_string();
                    }
                }
                if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                    entry.arguments.push_str(arguments);
                }
            }

            if !entry.announced && !entry.name.is_empty() {
                entry.announced = true;
                let definition = crate::provider::find_tool(&request.tools, &entry.name);
                let kind = definition.map_or(ToolKind::Mcp, |tool| tool.kind);
                let item_id = format!("call_{index}");
                let mut event = stream_event(&request.stream_id, ChatStreamEventType::ToolStart);
                event.item_id = Some(item_id);
                event.tool_type = Some(
                    definition
                        .map(ToolDefinition::tool_type_label)
                        .unwrap_or_else(|| match kind {
                            ToolKind::Builtin => "terminal".to_string(),
                            ToolKind::Mcp => "mcp".to_string(),
                        }),
                );
                event.tool_name = Some(
                    definition.map_or_else(|| entry.name.clone(), ToolDefinition::display_name),
                );
                if let Some(definition) = definition {
                    event.provider = if definition.tool_type_label() == "web_search" {
                        request.web_search_provider_label.clone()
                    } else {
                        None
                    };
                    event.server_name = definition.server_name.clone();
                    event.server_id = definition.server_id.clone();
                }
                event.query = match kind {
                    ToolKind::Builtin => None,
                    ToolKind::Mcp => Some(entry.name.clone()),
                };
                event.action_type = Some("call".to_string());
                emitter.send(event);
            }
        }
    }

    fn tool_calls(&self, request: &ChatRequest) -> Vec<ToolCall> {
        self.tool_calls
            .iter()
            .filter(|(_, call)| !call.name.is_empty())
            .map(|(index, call)| {
                let item_id = format!("call_{index}");
                let kind = crate::provider::find_tool(&request.tools, &call.name)
                    .map_or(ToolKind::Mcp, |tool| tool.kind);
                ToolCall {
                    call_id: call.id.clone().unwrap_or_else(|| item_id.clone()),
                    item_id,
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    kind,
                }
            })
            .collect()
    }
}

/// Anthropic messages: system turns are hoisted to the top-level `system`.
pub fn anthropic_messages(messages: &[ChatMessage]) -> Vec<Value> {
    messages
        .iter()
        .filter(|message| message.role != ChatRole::System)
        .filter_map(|message| {
            let role = match message.role {
                ChatRole::Assistant => "assistant",
                _ => "user",
            };
            let images = message.images.as_deref().unwrap_or_default();
            if message.content.is_empty() && images.is_empty() {
                return None;
            }

            let mut parts = Vec::with_capacity(images.len() + 1);
            if !message.content.is_empty() {
                parts.push(json!({ "type": "text", "text": message.content }));
            }
            for image in images {
                let (media_type, data) = split_data_url(image);
                parts.push(json!({
                    "type": "image",
                    "source": { "type": "base64", "media_type": media_type, "data": data },
                }));
            }
            Some(json!({ "role": role, "content": parts }))
        })
        .collect()
}

/// Gemini contents: system turns are skipped, assistant becomes `model`.
pub fn gemini_contents(messages: &[ChatMessage]) -> Vec<Value> {
    messages
        .iter()
        .filter(|message| message.role != ChatRole::System)
        .filter_map(|message| {
            let role = match message.role {
                ChatRole::Assistant => "model",
                _ => "user",
            };
            let images = message.images.as_deref().unwrap_or_default();
            if message.content.is_empty() && images.is_empty() {
                return None;
            }

            let mut parts = Vec::with_capacity(images.len() + 1);
            if !message.content.is_empty() {
                parts.push(json!({ "text": message.content }));
            }
            for image in images {
                let (mime_type, data) = split_data_url(image);
                parts.push(json!({
                    "inlineData": { "mimeType": mime_type, "data": data },
                }));
            }
            Some(json!({ "role": role, "parts": parts }))
        })
        .collect()
}

fn split_data_url(image: &covenant_core::chat::ChatMessageImage) -> (String, String) {
    let fallback_mime = if image.mime_type.is_empty() {
        "image/png".to_string()
    } else {
        image.mime_type.clone()
    };

    let Some(rest) = image.base64.strip_prefix("data:") else {
        return (fallback_mime, image.base64.clone());
    };
    let Some((header, data)) = rest.split_once(',') else {
        return (fallback_mime, image.base64.clone());
    };
    let mime = header
        .split(';')
        .next()
        .filter(|mime| !mime.is_empty())
        .unwrap_or(&fallback_mime)
        .to_string();
    (mime, data.to_string())
}

fn apply_anthropic_usage(usage: &mut ChatUsage, value: &Value, output_only: bool) {
    let read = |key: &str| value.get(key).and_then(Value::as_f64);
    if let Some(input) = read("input_tokens") {
        usage.prompt_tokens = Some(input);
    }
    if let Some(output) = read("output_tokens") {
        usage.completion_tokens = Some(output);
    }
    if let Some(cached) = read("cache_read_input_tokens") {
        usage.cached_prompt_tokens = Some(cached);
    }
    if let Some(write) = read("cache_creation_input_tokens") {
        usage.cache_write_prompt_tokens = Some(write);
    }
    if !output_only {
        usage.total_tokens = match (usage.prompt_tokens, usage.completion_tokens) {
            (Some(prompt), Some(completion)) => Some(prompt + completion),
            _ => usage.total_tokens,
        };
    }
}

fn apply_gemini_usage(usage: &mut ChatUsage, metadata: &Value) {
    let read = |key: &str| metadata.get(key).and_then(Value::as_f64);
    usage.prompt_tokens = read("promptTokenCount").or(usage.prompt_tokens);
    usage.completion_tokens = read("candidatesTokenCount").or(usage.completion_tokens);
    usage.total_tokens = read("totalTokenCount").or(usage.total_tokens);
    usage.cached_prompt_tokens = read("cachedContentTokenCount").or(usage.cached_prompt_tokens);
    usage.reasoning_tokens = read("thoughtsTokenCount").or(usage.reasoning_tokens);
}

fn chat_completion_text(value: &Value) -> String {
    let content = value
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"));

    let text = match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<String>(),
        _ => String::new(),
    };

    let trimmed = text.trim();
    if trimmed.is_empty() {
        "No response from model.".to_string()
    } else {
        trimmed.to_string()
    }
}

fn anthropic_text(value: &Value) -> String {
    let text = value
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<String>()
        })
        .unwrap_or_default();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        "No response from model.".to_string()
    } else {
        trimmed.to_string()
    }
}

fn gemini_text(value: &Value) -> String {
    let text = value
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|candidates| candidates.first())
        .and_then(|candidate| candidate.get("content"))
        .and_then(|content| content.get("parts"))
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|part| part.get("thought").and_then(Value::as_bool) != Some(true))
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<String>()
        })
        .unwrap_or_default();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        "No response from model.".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::stream_event;
    use crate::transport::{MockResponse, MockTransport};
    use covenant_core::chat::ChatMessage;

    fn user_message(content: &str) -> ChatMessage {
        ChatMessage {
            id: "u1".into(),
            role: ChatRole::User,
            content: content.into(),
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
        }
    }

    fn provider(
        transport: Arc<MockTransport>,
        plan: OpenCodePlan,
        model: &str,
    ) -> OpenCodeProvider {
        OpenCodeProvider::new(transport, "oc-test", plan, model, Some("session-1"))
            .expect("provider")
    }

    #[test]
    fn base_urls_follow_the_plan() {
        assert_eq!(
            base_url_for_plan(OpenCodePlan::Go),
            "https://opencode.ai/inference/go/openai/v1"
        );
        assert_eq!(
            base_url_for_plan(OpenCodePlan::Payg),
            "https://opencode.ai/inference/openai/v1"
        );
    }

    #[test]
    fn session_ids_are_prefixed() {
        let transport = Arc::new(MockTransport::new());
        let provider = OpenCodeProvider::new(
            transport,
            "oc-test",
            OpenCodePlan::Go,
            "deepseek-v4.1-flash",
            Some("abc"),
        )
        .expect("provider");
        assert_eq!(provider.session_id(), "ses_abc");
        assert_eq!(
            provider.native_api_for("deepseek-v4.1-flash"),
            NativeApiFamily::ChatCompletions
        );
        assert_eq!(
            provider.native_api_for("gpt-6-luna"),
            NativeApiFamily::Responses
        );
        assert_eq!(
            provider.native_api_for("claude-haiku-5-5"),
            NativeApiFamily::Messages
        );
    }

    #[test]
    fn empty_keys_are_rejected() {
        let transport = Arc::new(MockTransport::new());
        let error = OpenCodeProvider::new(transport, "  ", OpenCodePlan::Go, "gpt-6-luna", None)
            .err()
            .expect("missing key");
        assert_eq!(error, AiError::MissingOpenCodeKey);
    }

    #[test]
    fn chat_completions_payload_is_exact() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport, OpenCodePlan::Go, "deepseek-v4.1-flash");
        let request = ChatRequest::new("s1", "deepseek-v4.1-flash", vec![user_message("hi")])
            .with_reasoning_effort("high")
            .with_max_output_tokens(128)
            .with_web_search(WebSearchMode::Tool);
        let payload = provider.build_chat_completions_payload(&request, true);

        assert_eq!(
            payload,
            json!({
                "model": "deepseek-v4.1-flash",
                "messages": [{ "role": "user", "content": "hi" }],
                "stream": true,
                "stream_options": { "include_usage": true },
                "reasoning_effort": "high",
                "max_tokens": 128,
                "tools": [{
                    "type": "function",
                    "function": {
                        "name": "web_search",
                        "description": "Search the web for current information. Use this when the answer depends on recent events, live data, or facts you are not confident about. Returns a short summary and source links.",
                        "parameters": {
                            "type": "object",
                            "properties": { "query": { "type": "string", "description": "The search query." } },
                            "required": ["query"],
                            "additionalProperties": false
                        }
                    }
                }]
            })
        );
        assert!(payload.get("temperature").is_none());
    }

    #[test]
    fn chat_completions_payload_uses_temperature_when_not_reasoning() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport, OpenCodePlan::Go, "deepseek-v4.1-flash");
        let request = ChatRequest::new("s1", "deepseek-v4.1-flash", vec![user_message("hi")]);
        let payload = provider.build_chat_completions_payload(&request, false);
        assert_eq!(payload["temperature"], json!(0.7));
        assert!(payload.get("stream").is_none());
    }

    #[tokio::test]
    async fn chat_completions_streams_text_reasoning_and_usage() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone(), OpenCodePlan::Go, "deepseek-v4.1-flash");
        transport.enqueue(MockResponse::chunks(
            200,
            vec![
                b"data: {\"model\":\"deepseek-v4.1-flash\",\"choices\":[{\"delta\":{\"reasoning_content\":\"think\"}}]}\n\n".to_vec(),
                b"data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n".to_vec(),
                b"data: {\"choices\":[{\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n".to_vec(),
                b"data: [DONE]\n\n".to_vec(),
            ],
        ));

        let request = ChatRequest::new("s1", "deepseek-v4.1-flash", vec![user_message("hi")])
            .with_delta_flush_ms(60_000);
        let mut events: Vec<ChatStreamEvent> = Vec::new();
        let summary = provider.stream(request, &mut events).await.expect("stream");

        let kinds: Vec<_> = events.iter().map(|event| event.event_type).collect();
        assert_eq!(
            kinds,
            vec![
                ChatStreamEventType::ReasoningStart,
                ChatStreamEventType::ReasoningTitle,
                ChatStreamEventType::Content,
                ChatStreamEventType::ReasoningDelta,
                ChatStreamEventType::ReasoningEnd,
                ChatStreamEventType::Done,
            ]
        );
        let content = events
            .iter()
            .find(|event| event.event_type == ChatStreamEventType::Content)
            .and_then(|event| event.delta.clone());
        assert_eq!(content.as_deref(), Some("Hello"));
        assert_eq!(
            summary.usage.as_ref().and_then(|u| u.total_tokens),
            Some(7.0)
        );
        assert_eq!(summary.model, "deepseek-v4.1-flash");
    }

    #[tokio::test]
    async fn chat_completions_runs_tool_calls() {
        struct Invoker;
        #[async_trait]
        impl crate::provider::ToolInvoker for Invoker {
            async fn invoke(
                &self,
                _call: &ToolCall,
                _cancel: &tokio_util::sync::CancellationToken,
            ) -> crate::provider::ToolOutcome {
                crate::provider::ToolOutcome {
                    content: "ok".into(),
                    ..Default::default()
                }
            }
        }

        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone(), OpenCodePlan::Go, "deepseek-v4.1-flash");
        transport.enqueue(MockResponse::chunks(
            200,
            vec![
                b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"terminal_run\",\"arguments\":\"{\\\"command\\\":\"}}]}}]}\n\n".to_vec(),
                b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"ls\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n".to_vec(),
                b"data: [DONE]\n\n".to_vec(),
            ],
        ));
        transport.enqueue(MockResponse::chunks(
            200,
            vec![
                b"data: {\"choices\":[{\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\n".to_vec(),
                b"data: [DONE]\n\n".to_vec(),
            ],
        ));

        let request = ChatRequest::new("s1", "deepseek-v4.1-flash", vec![user_message("hi")])
            .with_tools(vec![ToolDefinition::new(
                "terminal_run",
                "Run",
                json!({ "type": "object" }),
                ToolKind::Builtin,
            )])
            .with_tool_invoker(Arc::new(Invoker))
            .with_delta_flush_ms(60_000);
        let mut events: Vec<ChatStreamEvent> = Vec::new();
        provider.stream(request, &mut events).await.expect("stream");

        assert!(events
            .iter()
            .any(|event| event.event_type == ChatStreamEventType::ToolStart));
        assert!(events
            .iter()
            .any(|event| event.event_type == ChatStreamEventType::ToolResult));

        let second = transport.last_request().expect("second request");
        let body = second.json_body().expect("json");
        let messages = body["messages"].as_array().expect("messages");
        assert_eq!(
            messages.last().expect("tool message")["role"],
            json!("tool")
        );
        assert_eq!(
            messages.last().expect("tool message")["content"],
            json!("ok")
        );
    }

    #[test]
    fn messages_payload_hoists_the_system_prompt() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport, OpenCodePlan::Go, "claude-haiku-5-5");
        let mut system = user_message("rules");
        system.role = ChatRole::System;
        let request = ChatRequest::new("s1", "claude-haiku-5-5", vec![system, user_message("hi")])
            .with_instructions_only("base")
            .with_max_output_tokens(256);
        let payload = provider.build_messages_payload(&request, true);

        assert_eq!(payload["model"], json!("claude-haiku-5-5"));
        assert_eq!(payload["max_tokens"], json!(256));
        assert_eq!(payload["system"], json!("base"));
        assert_eq!(payload["stream"], json!(true));
        assert_eq!(payload["messages"].as_array().map(Vec::len), Some(1));
        assert_eq!(payload["messages"][0]["role"], json!("user"));
        assert_eq!(
            payload["messages"][0]["content"][0],
            json!({ "type": "text", "text": "hi" })
        );
        assert!(payload.get("temperature").is_none());
    }

    #[tokio::test]
    async fn messages_stream_parses_text_and_thinking_deltas() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone(), OpenCodePlan::Go, "claude-haiku-5-5");
        transport.enqueue(MockResponse::chunks(
            200,
            vec![
                b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-haiku-5-5\",\"usage\":{\"input_tokens\":9,\"output_tokens\":0}}}\n\n".to_vec(),
                b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm\"}}\n\n".to_vec(),
                b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n".to_vec(),
                b"event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n".to_vec(),
                b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n".to_vec(),
            ],
        ));

        let request = ChatRequest::new("s1", "claude-haiku-5-5", vec![user_message("hi")])
            .with_delta_flush_ms(60_000);
        let mut events: Vec<ChatStreamEvent> = Vec::new();
        let summary = provider.stream(request, &mut events).await.expect("stream");

        assert!(events
            .iter()
            .any(|event| event.event_type == ChatStreamEventType::ReasoningDelta));
        assert!(events
            .iter()
            .any(|event| event.event_type == ChatStreamEventType::Content));
        assert_eq!(
            summary.usage.as_ref().and_then(|u| u.prompt_tokens),
            Some(9.0)
        );
        assert_eq!(
            summary.usage.as_ref().and_then(|u| u.completion_tokens),
            Some(3.0)
        );
        assert_eq!(summary.model, "claude-haiku-5-5");
    }

    #[test]
    fn generate_content_payload_uses_gemini_shapes() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport, OpenCodePlan::Go, "gemini-4-argon");
        let mut system = user_message("rules");
        system.role = ChatRole::System;
        let request = ChatRequest::new("s1", "gemini-4-argon", vec![system, user_message("hi")])
            .with_instructions_only("base")
            .with_max_output_tokens(64);
        let payload = provider.build_generate_content_payload(&request, true);

        assert_eq!(
            payload["systemInstruction"]["parts"][0]["text"],
            json!("base")
        );
        assert_eq!(payload["contents"].as_array().map(Vec::len), Some(1));
        assert_eq!(payload["contents"][0]["role"], json!("user"));
        assert_eq!(payload["contents"][0]["parts"][0]["text"], json!("hi"));
        assert_eq!(payload["generationConfig"]["maxOutputTokens"], json!(64));
    }

    #[tokio::test]
    async fn generate_content_stream_parses_candidates() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone(), OpenCodePlan::Go, "gemini-4-argon");
        transport.enqueue(MockResponse::chunks(
            200,
            vec![
                b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hi\"}]}}]}\n\n".to_vec(),
                b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\" there\",\"thought\":true}]},\"finishReason\":\"MAX_TOKENS\"}],\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":2,\"totalTokenCount\":5}}\n\n".to_vec(),
            ],
        ));

        let request = ChatRequest::new("s1", "gemini-4-argon", vec![user_message("hi")])
            .with_delta_flush_ms(60_000);
        let mut events: Vec<ChatStreamEvent> = Vec::new();
        let summary = provider.stream(request, &mut events).await.expect("stream");

        assert!(events
            .iter()
            .any(|event| event.event_type == ChatStreamEventType::Content));
        assert!(events
            .iter()
            .any(|event| event.event_type == ChatStreamEventType::ReasoningDelta));
        assert!(summary.stopped);
        assert_eq!(
            summary.usage.as_ref().and_then(|u| u.total_tokens),
            Some(5.0)
        );
    }

    #[tokio::test]
    async fn responses_route_uses_the_shared_engine() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone(), OpenCodePlan::Go, "gpt-6-luna");
        transport.enqueue(MockResponse::chunks(
            200,
            vec![
                b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hey\"}\n\n".to_vec(),
                b"data: {\"type\":\"response.completed\",\"response\":{\"output\":[]}}\n\n"
                    .to_vec(),
            ],
        ));

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")])
            .with_delta_flush_ms(60_000);
        let mut events: Vec<ChatStreamEvent> = Vec::new();
        provider.stream(request, &mut events).await.expect("stream");

        assert!(events
            .iter()
            .any(|event| event.event_type == ChatStreamEventType::Content));
        let sent = transport.last_request().expect("request");
        assert!(sent
            .url
            .starts_with("https://opencode.ai/inference/go/openai/v1/responses"));
        assert_eq!(sent.header("x-opencode-session"), Some("ses_session-1"));
    }

    #[tokio::test]
    async fn complete_chat_completions_returns_the_message_content() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone(), OpenCodePlan::Go, "deepseek-v4.1-flash");
        transport.enqueue_json(&json!({
            "choices": [{ "message": { "role": "assistant", "content": "  hello  " } }]
        }));
        let request = ChatRequest::new("s1", "deepseek-v4.1-flash", vec![user_message("hi")]);
        assert_eq!(provider.complete(request).await.expect("complete"), "hello");
    }

    #[test]
    fn anthropic_and_gemini_messages_skip_system_turns() {
        let mut system = user_message("rules");
        system.role = ChatRole::System;
        let messages = vec![system, user_message("hi")];
        assert_eq!(anthropic_messages(&messages).len(), 1);
        assert_eq!(gemini_contents(&messages).len(), 1);
    }

    #[test]
    fn data_urls_are_split_for_image_parts() {
        let image = covenant_core::chat::ChatMessageImage {
            base64: "data:image/webp;base64,AAAA".into(),
            file_name: "a.webp".into(),
            mime_type: "image/webp".into(),
        };
        assert_eq!(
            split_data_url(&image),
            ("image/webp".to_string(), "AAAA".to_string())
        );

        let raw = covenant_core::chat::ChatMessageImage {
            base64: "BBBB".into(),
            file_name: "b.png".into(),
            mime_type: "image/png".into(),
        };
        assert_eq!(
            split_data_url(&raw),
            ("image/png".to_string(), "BBBB".to_string())
        );
    }

    #[test]
    fn helper_parsers_return_fallback_text() {
        assert_eq!(chat_completion_text(&json!({})), "No response from model.");
        assert_eq!(
            anthropic_text(&json!({ "content": [] })),
            "No response from model."
        );
        assert_eq!(gemini_text(&json!({})), "No response from model.");
        assert_eq!(builtin_query("{\"command\":\"ls\"}").as_deref(), Some("ls"));
        let _ = stream_event("s", ChatStreamEventType::Done);
    }
}
