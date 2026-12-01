//! OpenAI Responses API client: payloads, SSE parsing and the tool loop.
//!
//! The same engine backs the OpenCode `responses` route, so every knob
//! (`base_url`, headers, provider label, model option) is configurable. Audit
//! references: §3.9 (stream events), §4.1 (endpoint/auth), §4.3 (timeouts),
//! §5.3 (prompts).
//!
//! `stream` never buffers the body: [`crate::http::SseReader`] yields events as
//! the socket delivers them, and text deltas are coalesced through
//! [`crate::provider::EventEmitter`] before reaching the sink.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use covenant_core::chat::{ChatStreamEvent, ChatStreamEventType, ChatUsage};
use covenant_core::config::AppConfig;
use covenant_core::models::{model_options_for_provider, AiModelOption, ChatProviderId};

use crate::error::AiError;
use crate::http::{
    extract_error_message, read_stream_body, with_cancellation, SseReader, DEFAULT_APP_VERSION,
    MAX_ERROR_BODY_BYTES,
};
use crate::provider::{
    collect_sources, extract_web_search_query, find_tool, get_openai_key, parse_reasoning_title,
    responses_input, responses_usage, sanitize_response_output_for_provider, stream_event,
    web_search_tool_definition, ChatProvider, ChatRequest, ChatSink, EventEmitter, ResolvedModel,
    StreamSummary, ToolCall, ToolDefinition, ToolKind, WebSearchMode, MAX_TOOL_ROUNDS,
};
use crate::transport::{HttpMethod, HttpRequest, HttpTransport};

/// Default gateway root.
pub const OPENAI_API_BASE: &str = "https://api.openai.com/v1";
/// `POST {base}/responses`.
pub const RESPONSES_PATH: &str = "/responses";
/// `POST {base}/chat/completions` (used by task evaluation and OpenCode).
pub const CHAT_COMPLETIONS_PATH: &str = "/chat/completions";
/// Provider label used in error messages.
pub const OPENAI_LABEL: &str = "OpenAI";

/// Everything that differs between the OpenAI gateway and an OpenCode route.
#[derive(Clone)]
pub struct ResponsesClient {
    transport: Arc<dyn HttpTransport>,
    api_key: Option<String>,
    base_url: String,
    label: String,
    extra_headers: Vec<(String, String)>,
    model_option: Option<AiModelOption>,
    provider: ChatProviderId,
    version: String,
}

impl ResponsesClient {
    pub fn new(transport: Arc<dyn HttpTransport>, api_key: impl Into<String>) -> Self {
        Self {
            transport,
            api_key: Some(api_key.into()).filter(|key| !key.trim().is_empty()),
            base_url: OPENAI_API_BASE.to_string(),
            label: OPENAI_LABEL.to_string(),
            extra_headers: Vec::new(),
            model_option: None,
            provider: ChatProviderId::Openai,
            version: DEFAULT_APP_VERSION.to_string(),
        }
    }

    /// Key-less client (tests and gateways without auth).
    pub fn anonymous(transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            api_key: None,
            ..Self::new(transport, "")
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    pub fn with_provider(mut self, provider: ChatProviderId) -> Self {
        self.provider = provider;
        self
    }

    pub fn with_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.extra_headers = headers;
        self
    }

    pub fn with_model_option(mut self, option: Option<AiModelOption>) -> Self {
        self.model_option = option;
        self
    }

    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn model_option(&self) -> Option<&AiModelOption> {
        self.model_option.as_ref()
    }

    pub fn transport(&self) -> &Arc<dyn HttpTransport> {
        &self.transport
    }

    /// `{base}/responses`.
    pub fn endpoint(&self) -> String {
        format!("{}{}", self.base_url.trim_end_matches('/'), RESPONSES_PATH)
    }

    fn request_headers(&self, stream: bool) -> Vec<(String, String)> {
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
                "User-Agent".to_string(),
                crate::http::user_agent(&self.version),
            ),
        ];
        if let Some(api_key) = self.api_key.as_deref() {
            headers.push(("Authorization".to_string(), format!("Bearer {api_key}")));
        }
        headers.extend(self.extra_headers.iter().cloned());
        headers
    }

    fn http_request(&self, payload: &Value, stream: bool) -> HttpRequest {
        let body = match serde_json::to_vec(payload) {
            Ok(body) => body,
            // A `Value` always serializes; keep a valid JSON fallback anyway so
            // this never panics in release builds.
            Err(_) => b"null".to_vec(),
        };
        HttpRequest {
            method: HttpMethod::Post,
            url: self.endpoint(),
            headers: self.request_headers(stream),
            body: Some(body),
            timeout_ms: None,
        }
    }

    /// Builds the exact Responses payload. `input` is passed explicitly so the
    /// tool loop can append continuation items.
    pub fn build_payload(&self, request: &ChatRequest, stream: bool, input: &[Value]) -> Value {
        let resolved =
            ResolvedModel::new(self.provider, &request.model, self.model_option.as_ref());

        let mut payload = json!({ "model": request.model });
        payload["input"] = Value::Array(input.to_vec());

        let instructions = request.instructions_text();
        if !instructions.is_empty() {
            payload["instructions"] = json!(instructions);
        }
        if stream {
            payload["stream"] = json!(true);
        }

        if let Some(effort) = resolved.effective_effort(request.reasoning_effort.as_deref()) {
            // `summary: "auto"` is what produces the reasoning title deltas.
            payload["reasoning"] = json!({ "effort": effort, "summary": "auto" });
        } else if let Some(temperature) = resolved.effective_temperature(request.temperature) {
            payload["temperature"] = json!(temperature);
        }

        if let Some(max_output_tokens) = request.max_output_tokens {
            payload["max_output_tokens"] = json!(max_output_tokens);
        }

        let mut tools: Vec<Value> = Vec::new();
        if resolved.supports_tools() {
            tools.extend(request.tools.iter().map(ToolDefinition::to_responses_value));
            match request.web_search {
                WebSearchMode::Native if resolved.supports_native_web_search() => {
                    tools.push(json!({ "type": "web_search" }));
                }
                WebSearchMode::Tool => tools.push(web_search_tool_definition()),
                _ => {}
            }
        }
        if !tools.is_empty() {
            payload["tools"] = Value::Array(tools);
        }

        payload
    }

    /// Streams one Responses turn, emitting every chat-stream event.
    pub async fn stream(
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
        let mut input = responses_input(&request.messages);
        let round_limit = request.tool_rounds.min(MAX_TOOL_ROUNDS);
        let cancel = request.cancel.as_ref();

        for round in 0..=round_limit {
            if cancel.is_some_and(|token| token.is_cancelled()) {
                summary.stopped = true;
                crate::provider::emit_done(&mut emitter, request, &summary, true);
                return Ok(summary);
            }

            let payload = self.build_payload(request, true, &input);
            let http = self.http_request(&payload, true);
            let label = self.label.clone();
            let response = match with_cancellation(cancel, async {
                self.transport
                    .send_stream(http)
                    .await
                    .map_err(|error| error.into_ai(&label))
            })
            .await
            {
                Ok(response) => response,
                Err(AiError::Cancelled) => {
                    summary.stopped = true;
                    crate::provider::emit_done(&mut emitter, request, &summary, true);
                    return Ok(summary);
                }
                Err(error) => {
                    return Ok(fail_stream(&mut emitter, request, summary, error));
                }
            };

            if !response.is_success() {
                let status = response.status;
                let body = read_stream_body(response.body, MAX_ERROR_BODY_BYTES).await;
                let detail = extract_error_message(&body)
                    .map(|message| format!(": {message}"))
                    .unwrap_or_default();
                let error = AiError::http(self.label.clone(), status, detail);
                return Ok(fail_stream(&mut emitter, request, summary, error));
            }

            let mut state = RoundState::default();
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
                        let error = error.into_ai(&self.label);
                        return Ok(fail_stream(&mut emitter, request, summary, error));
                    }
                };
                if sse.is_done() {
                    break;
                }

                match self.process_event(request, &sse, &mut state, &mut emitter) {
                    EventAction::Continue => {}
                    EventAction::Incomplete => {
                        summary.usage = state.usage.clone();
                        summary.stopped = true;
                        crate::provider::emit_done(&mut emitter, request, &summary, true);
                        return Ok(summary);
                    }
                    EventAction::Failed(message) => {
                        crate::provider::emit_error(&mut emitter, request, &message);
                        summary.error = Some(message);
                        return Ok(summary);
                    }
                }
            }

            summary.usage = state.usage.clone().or(summary.usage);
            if let Some(model) = state.model.clone() {
                summary.model = model;
            }

            let calls = function_calls(&state.output, &request.tools);
            if calls.is_empty() {
                crate::provider::emit_done(&mut emitter, request, &summary, false);
                return Ok(summary);
            }

            let Some(invoker) = request.tool_invoker.clone() else {
                // No executor registered: report the calls and stop cleanly
                // instead of looping forever on an unanswerable tool request.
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

            let continuation = sanitize_response_output_for_provider(&state.output, self.provider);
            let outcomes = crate::provider::execute_tool_calls(
                request,
                &calls,
                invoker.as_ref(),
                &mut emitter,
            )
            .await;
            let mut outputs = Vec::with_capacity(outcomes.len());
            for (call, outcome) in calls.iter().zip(outcomes) {
                outputs.push(json!({
                    "type": "function_call_output",
                    "call_id": call.call_id,
                    "output": outcome.content,
                }));
            }
            input.extend(continuation);
            input.extend(outputs);
        }

        summary.stopped = true;
        crate::provider::emit_done(&mut emitter, request, &summary, true);
        Ok(summary)
    }

    /// Non-streaming completion (used by titles and summarization helpers).
    pub async fn complete(&self, request: &ChatRequest) -> Result<String, AiError> {
        let input = responses_input(&request.messages);
        let payload = self.build_payload(request, false, &input);
        let http = self.http_request(&payload, false);
        let label = self.label.clone();
        let response = match with_cancellation(request.cancel.as_ref(), async {
            self.transport
                .send(http)
                .await
                .map_err(|error| error.into_ai(&label))
        })
        .await
        {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(error = %error, "completion request failed");
                return Err(error);
            }
        };

        if !response.is_success() {
            let detail = extract_error_message(&response.text())
                .map(|message| format!(": {message}"))
                .unwrap_or_default();
            tracing::warn!(status = response.status, "completion request failed");
            return Err(AiError::http(self.label.clone(), response.status, detail));
        }

        let value = response.json_value().ok_or_else(|| {
            AiError::Provider(format!("{} returned an invalid JSON body.", self.label))
        })?;
        Ok(extract_output_text(&value)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "No response from model.".to_string()))
    }

    fn process_event(
        &self,
        request: &ChatRequest,
        sse: &crate::http::SseEvent,
        state: &mut RoundState,
        emitter: &mut EventEmitter<'_>,
    ) -> EventAction {
        let Some(payload) = sse.json() else {
            return EventAction::Continue;
        };
        let event_type = payload
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| sse.event.clone());
        let Some(event_type) = event_type else {
            return EventAction::Continue;
        };

        match event_type.as_str() {
            "response.output_item.added" => {
                let item = payload.get("item").unwrap_or(&Value::Null);
                let Some(item_type) = item.get("type").and_then(Value::as_str) else {
                    return EventAction::Continue;
                };
                let item_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();

                match item_type {
                    "reasoning" => {
                        state
                            .reasoning_buffers
                            .insert(item_id.clone(), String::new());
                        let mut event =
                            stream_event(&request.stream_id, ChatStreamEventType::ReasoningStart);
                        event.item_id = Some(item_id);
                        emitter.send(event);
                    }
                    "web_search_call" => {
                        let action = item.get("action");
                        let mut event =
                            stream_event(&request.stream_id, ChatStreamEventType::ToolStart);
                        event.item_id = Some(item_id);
                        event.tool_type = Some("web_search".to_string());
                        event.tool_name = Some("Web Search".to_string());
                        event.provider = request.web_search_provider_label.clone();
                        event.action_type = Some(
                            action
                                .and_then(|action| action.get("type"))
                                .and_then(Value::as_str)
                                .unwrap_or("search")
                                .to_string(),
                        );
                        event.query = Some(extract_web_search_query(action));
                        emitter.send(event);
                    }
                    "function_call" => {
                        let name = item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let definition = find_tool(&request.tools, &name);
                        let kind = definition.map_or(ToolKind::Mcp, |tool| tool.kind);
                        state.function_args.insert(item_id.clone(), String::new());
                        state.function_meta.insert(
                            item_id.clone(),
                            FunctionMeta {
                                name: name.clone(),
                                kind,
                            },
                        );

                        let mut event =
                            stream_event(&request.stream_id, ChatStreamEventType::ToolStart);
                        event.item_id = Some(item_id);
                        event.tool_type = Some(
                            definition
                                .map(ToolDefinition::tool_type_label)
                                .unwrap_or_else(|| "mcp".to_string()),
                        );
                        event.tool_name = Some(
                            definition.map_or_else(|| name.clone(), ToolDefinition::display_name),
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
                            ToolKind::Mcp => Some(name),
                        };
                        event.action_type = Some("call".to_string());
                        emitter.send(event);
                    }
                    _ => {}
                }
            }

            "response.function_call_arguments.delta" => {
                let Some(item_id) = payload.get("item_id").and_then(Value::as_str) else {
                    return EventAction::Continue;
                };
                let delta = payload
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                state
                    .function_args
                    .entry(item_id.to_string())
                    .or_default()
                    .push_str(delta);
            }

            "response.function_call_arguments.done" => {
                let Some(item_id) = payload.get("item_id").and_then(Value::as_str) else {
                    return EventAction::Continue;
                };
                let arguments = payload
                    .get("arguments")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| state.function_args.get(item_id).cloned())
                    .unwrap_or_default();
                state
                    .function_args
                    .insert(item_id.to_string(), arguments.clone());

                if let Some(meta) = state.function_meta.get(item_id) {
                    let query = if meta.kind == ToolKind::Builtin {
                        builtin_query(&arguments).unwrap_or_else(|| meta.name.clone())
                    } else {
                        meta.name.clone()
                    };
                    let mut event =
                        stream_event(&request.stream_id, ChatStreamEventType::ToolQuery);
                    event.item_id = Some(item_id.to_string());
                    event.query = Some(query);
                    emitter.send(event);
                }
            }

            "response.reasoning_summary_text.delta" => {
                let Some(item_id) = payload.get("item_id").and_then(Value::as_str) else {
                    return EventAction::Continue;
                };
                let delta = payload
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if delta.is_empty() {
                    return EventAction::Continue;
                }

                if state.parsed_titles.contains(item_id) {
                    emitter.send(ChatStreamEvent::reasoning_delta(
                        &request.stream_id,
                        item_id,
                        delta,
                    ));
                    return EventAction::Continue;
                }

                let buffer = format!(
                    "{}{}",
                    state
                        .reasoning_buffers
                        .get(item_id)
                        .cloned()
                        .unwrap_or_default(),
                    delta
                );
                state
                    .reasoning_buffers
                    .insert(item_id.to_string(), buffer.clone());

                // The title regex is anchored; once the buffer stops starting
                // with `**` it can never match, so stop scanning.
                if buffer.len() >= 2 && !buffer.starts_with("**") {
                    return EventAction::Continue;
                }

                if let Some((title, remainder)) = parse_reasoning_title(&buffer) {
                    state.parsed_titles.insert(item_id.to_string());
                    state
                        .reasoning_titles
                        .insert(item_id.to_string(), title.clone());
                    let mut event =
                        stream_event(&request.stream_id, ChatStreamEventType::ReasoningTitle);
                    event.item_id = Some(item_id.to_string());
                    event.title = Some(title);
                    emitter.send(event);
                    if !remainder.is_empty() {
                        emitter.send(ChatStreamEvent::reasoning_delta(
                            &request.stream_id,
                            item_id,
                            remainder,
                        ));
                    }
                }
            }

            "response.reasoning_text.delta" => {
                let Some(item_id) = payload.get("item_id").and_then(Value::as_str) else {
                    return EventAction::Continue;
                };
                let delta = payload
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if delta.is_empty() {
                    return EventAction::Continue;
                }
                if state.parsed_titles.insert(item_id.to_string()) {
                    state
                        .reasoning_titles
                        .insert(item_id.to_string(), "Thinking...".to_string());
                    let mut event =
                        stream_event(&request.stream_id, ChatStreamEventType::ReasoningTitle);
                    event.item_id = Some(item_id.to_string());
                    event.title = Some("Thinking...".to_string());
                    emitter.send(event);
                }
                emitter.send(ChatStreamEvent::reasoning_delta(
                    &request.stream_id,
                    item_id,
                    delta,
                ));
            }

            "response.output_item.done" => {
                let item = payload.get("item").unwrap_or(&Value::Null);
                let Some(item_type) = item.get("type").and_then(Value::as_str) else {
                    return EventAction::Continue;
                };
                let item_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();

                match item_type {
                    "reasoning" => {
                        if state.parsed_titles.insert(item_id.clone()) {
                            let buffer = state
                                .reasoning_buffers
                                .get(&item_id)
                                .cloned()
                                .unwrap_or_default();
                            let parsed = parse_reasoning_title(&buffer);
                            let title = parsed.as_ref().map_or_else(
                                || "Thinking...".to_string(),
                                |(title, _)| title.clone(),
                            );
                            state
                                .reasoning_titles
                                .insert(item_id.clone(), title.clone());
                            let mut event = stream_event(
                                &request.stream_id,
                                ChatStreamEventType::ReasoningTitle,
                            );
                            event.item_id = Some(item_id.clone());
                            event.title = Some(title);
                            emitter.send(event);

                            if let Some((_, remainder)) = parsed {
                                if !remainder.is_empty() {
                                    emitter.send(ChatStreamEvent::reasoning_delta(
                                        &request.stream_id,
                                        &item_id,
                                        remainder,
                                    ));
                                }
                            } else if !buffer.is_empty() {
                                emitter.send(ChatStreamEvent::reasoning_delta(
                                    &request.stream_id,
                                    &item_id,
                                    buffer,
                                ));
                            }
                        }

                        let mut event =
                            stream_event(&request.stream_id, ChatStreamEventType::ReasoningEnd);
                        event.item_id = Some(item_id.clone());
                        event.title = Some(
                            state
                                .reasoning_titles
                                .get(&item_id)
                                .cloned()
                                .unwrap_or_else(|| "Thinking...".to_string()),
                        );
                        emitter.send(event);
                    }
                    "web_search_call" => {
                        let action = item.get("action");
                        let query = extract_web_search_query(action);
                        let mut event =
                            stream_event(&request.stream_id, ChatStreamEventType::ToolQuery);
                        event.item_id = Some(item_id.clone());
                        event.query = Some(query.clone());
                        emitter.send(event);

                        let sources = collect_sources(action);
                        if !sources.is_empty() {
                            let mut event =
                                stream_event(&request.stream_id, ChatStreamEventType::Sources);
                            event.item_id = Some(item_id.clone());
                            event.sources = Some(sources);
                            event.query = Some(query);
                            emitter.send(event);
                        }
                    }
                    "function_call" => {
                        if let Some(arguments) = item.get("arguments").and_then(Value::as_str) {
                            state
                                .function_args
                                .insert(item_id.clone(), arguments.to_string());
                        }
                        if !item_id.is_empty()
                            && !state.output.iter().any(|existing| {
                                existing.get("id").and_then(Value::as_str) == Some(item_id.as_str())
                            })
                        {
                            state.output.push(item.clone());
                        }
                    }
                    _ => {}
                }
            }

            "response.failed" => {
                let message = payload
                    .get("response")
                    .and_then(|response| response.get("error"))
                    .and_then(|error| error.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| "The model failed to complete the response.".to_string());
                return EventAction::Failed(message);
            }

            "response.incomplete" => return EventAction::Incomplete,

            "response.output_text.delta" => {
                let delta = payload
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !delta.is_empty() {
                    emitter.send(ChatStreamEvent::content(&request.stream_id, delta));
                }
            }

            "response.completed" => {
                let response = payload.get("response").unwrap_or(&Value::Null);
                state.usage = responses_usage(response.get("usage"));
                if let Some(model) = response.get("model").and_then(Value::as_str) {
                    state.model = Some(model.to_string());
                }
                if let Some(output) = response.get("output").and_then(Value::as_array) {
                    if !output.is_empty() {
                        state.output = output.clone();
                    }
                }
            }

            _ => {}
        }

        EventAction::Continue
    }
}

/// Per-round streaming state.
#[derive(Debug, Default)]
struct RoundState {
    reasoning_buffers: HashMap<String, String>,
    reasoning_titles: HashMap<String, String>,
    parsed_titles: HashSet<String>,
    function_args: HashMap<String, String>,
    function_meta: HashMap<String, FunctionMeta>,
    output: Vec<Value>,
    usage: Option<ChatUsage>,
    model: Option<String>,
}

#[derive(Debug, Clone)]
struct FunctionMeta {
    name: String,
    kind: ToolKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EventAction {
    Continue,
    Incomplete,
    Failed(String),
}

fn fail_stream(
    emitter: &mut EventEmitter<'_>,
    request: &ChatRequest,
    mut summary: StreamSummary,
    error: AiError,
) -> StreamSummary {
    let message = error.to_string();
    tracing::warn!(error = %message, "stream request failed");
    crate::provider::emit_error(emitter, request, &message);
    summary.error = Some(message);
    summary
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

/// Tool calls requested by a Responses output array.
pub fn function_calls(output: &[Value], tools: &[ToolDefinition]) -> Vec<ToolCall> {
    output
        .iter()
        .filter_map(|item| {
            if item.get("type").and_then(Value::as_str) != Some("function_call") {
                return None;
            }
            let call_id = item.get("call_id").and_then(Value::as_str)?;
            let item_id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(call_id)
                .to_string();
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let arguments = item
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let kind = find_tool(tools, &name).map_or(ToolKind::Mcp, |tool| tool.kind);
            Some(ToolCall {
                item_id,
                call_id: call_id.to_string(),
                name,
                arguments,
                kind,
            })
        })
        .collect()
}

/// `output_text` when present, otherwise the concatenated `output_text` parts.
pub fn extract_output_text(response: &Value) -> Option<String> {
    if let Some(text) = response.get("output_text").and_then(Value::as_str) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    let mut collected = String::new();
    for item in response.get("output").and_then(Value::as_array)? {
        let Some(parts) = item.get("content").and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            if part.get("type").and_then(Value::as_str) != Some("output_text") {
                continue;
            }
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                collected.push_str(text);
            }
        }
    }
    let trimmed = collected.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

// ---------------------------------------------------------------------------
// OpenAiProvider
// ---------------------------------------------------------------------------

/// OpenAI chat provider (Responses API).
pub struct OpenAiProvider {
    client: ResponsesClient,
    model: String,
    model_option: Option<AiModelOption>,
}

impl OpenAiProvider {
    pub fn new(
        transport: Arc<dyn HttpTransport>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let model = model.into();
        let model_option = model_options_for_provider(ChatProviderId::Openai)
            .into_iter()
            .find(|option| option.id == model);
        Self {
            client: ResponsesClient::new(transport, api_key)
                .with_model_option(model_option.clone()),
            model,
            model_option,
        }
    }

    /// Resolves the key (`api_key` then `OPENAI_API_KEY`) and the configured
    /// model; fails with the actionable key error when neither is set.
    pub fn from_config(
        config: &AppConfig,
        transport: Arc<dyn HttpTransport>,
        version: &str,
    ) -> Result<Self, AiError> {
        let api_key = get_openai_key(config);
        if api_key.is_empty() {
            return Err(AiError::MissingOpenAiKey);
        }
        let model = covenant_core::models::normalize_chat_model_id(Some(&config.chat_model));
        Ok(Self::new(transport, api_key, model).with_version(version))
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.client = self.client.with_base_url(base_url);
        self
    }

    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.client = self.client.with_version(version);
        self
    }

    pub fn with_model_option(mut self, option: AiModelOption) -> Self {
        self.client = self.client.clone().with_model_option(Some(option.clone()));
        self.model_option = Some(option);
        self
    }

    pub fn client(&self) -> &ResponsesClient {
        &self.client
    }
}

#[async_trait]
impl ChatProvider for OpenAiProvider {
    fn provider_id(&self) -> ChatProviderId {
        ChatProviderId::Openai
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn model_option(&self) -> Option<&AiModelOption> {
        self.model_option.as_ref()
    }

    async fn stream(
        &self,
        request: ChatRequest,
        sink: &mut dyn ChatSink,
    ) -> Result<StreamSummary, AiError> {
        self.client.stream(&request, sink).await
    }

    async fn complete(&self, request: ChatRequest) -> Result<String, AiError> {
        self.client.complete(&request).await
    }

    async fn title(&self, prompt: &str) -> Result<String, AiError> {
        crate::title::generate(self, prompt).await
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{MockResponse, MockTransport};
    use covenant_core::chat::{ChatMessage, ChatRole, Source};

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

    fn system_message(content: &str) -> ChatMessage {
        ChatMessage {
            role: ChatRole::System,
            id: "s1".into(),
            ..user_message(content)
        }
    }

    fn provider(transport: Arc<MockTransport>) -> OpenAiProvider {
        OpenAiProvider::new(transport, "sk-test", "gpt-6-luna")
    }

    fn sse(chunks: &[&str]) -> Vec<Vec<u8>> {
        chunks
            .iter()
            .map(|chunk| chunk.as_bytes().to_vec())
            .collect()
    }

    fn enqueue_sse(transport: &MockTransport, chunks: &[&str]) {
        transport.enqueue(MockResponse::chunks(200, sse(chunks)));
    }

    #[test]
    fn payload_matches_the_responses_contract() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport);
        let request = ChatRequest::new(
            "s1",
            "gpt-6-luna",
            vec![system_message("rules"), user_message("hi")],
        )
        .with_reasoning_effort("medium");
        let input = responses_input(&request.messages);

        let payload = provider.client().build_payload(&request, true, &input);
        assert_eq!(
            payload,
            json!({
                "model": "gpt-6-luna",
                "input": [
                    { "role": "developer", "content": "rules" },
                    { "role": "user", "content": "hi" }
                ],
                "instructions": crate::provider::COVENANT_INSTRUCTIONS,
                "stream": true,
                "reasoning": { "effort": "medium", "summary": "auto" }
            })
        );
        assert!(payload.get("temperature").is_none());
        assert!(payload.get("max_output_tokens").is_none());
        assert!(payload.get("tools").is_none());
    }

    #[test]
    fn payload_keeps_global_instructions_and_limits() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport);
        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")])
            .with_global_instructions("Answer in French.")
            .with_max_output_tokens(64)
            .with_tools(vec![ToolDefinition::new(
                "terminal_run",
                "Run",
                json!({ "type": "object" }),
                ToolKind::Builtin,
            )])
            .with_web_search(WebSearchMode::Native);
        let input = responses_input(&request.messages);
        let payload = provider.client().build_payload(&request, false, &input);

        assert_eq!(
            payload["instructions"],
            json!(format!(
                "{}\n\nAnswer in French.",
                crate::provider::COVENANT_INSTRUCTIONS
            ))
        );
        assert_eq!(payload["max_output_tokens"], json!(64));
        assert_eq!(payload["tools"].as_array().map(Vec::len), Some(2));
        assert_eq!(payload["tools"][0]["name"], json!("terminal_run"));
        assert_eq!(payload["tools"][1], json!({ "type": "web_search" }));
        assert!(payload.get("stream").is_none());
        assert!(payload.get("temperature").is_none());
    }

    #[test]
    fn payload_uses_temperature_only_for_non_reasoning_models() {
        let transport = Arc::new(MockTransport::new());
        let provider = OpenAiProvider::new(transport, "sk-test", "gpt-4o-mini");
        let request = ChatRequest::new("s1", "gpt-4o-mini", vec![user_message("hi")])
            .with_reasoning_effort("high");
        let input = responses_input(&request.messages);
        let payload = provider.client().build_payload(&request, true, &input);

        assert!(payload.get("reasoning").is_none());
        assert_eq!(payload["temperature"], json!(0.7));
    }

    #[test]
    fn payload_adds_the_web_search_function_tool_when_asked() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport);
        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")])
            .with_web_search(WebSearchMode::Tool);
        let input = responses_input(&request.messages);
        let payload = provider.client().build_payload(&request, true, &input);
        assert_eq!(payload["tools"][0]["name"], json!("web_search"));
    }

    #[tokio::test]
    async fn streaming_emits_reasoning_content_and_usage() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        enqueue_sse(
            &transport,
            &[
                "event: response.output_item.added\n",
                "data: {\"type\":\"response.output_item.added\",\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\"}}\n\n",
                "event: response.reasoning_summary_text.delta\ndata: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"delta\":\"**Plan**\\n\\nStep\"}\n\n",
                "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\"}}\n\n",
                "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello\"}\n\n",
                "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\" world\"}\n\n",
                "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"model\":\"gpt-6-luna\",\"usage\":{\"input_tokens\":10,\"output_tokens\":4,\"total_tokens\":14},\"output\":[]}}\n\n",
                "data: [DONE]\n\n",
            ],
        );

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")])
            .with_delta_flush_ms(60_000);
        let mut events: Vec<covenant_core::chat::ChatStreamEvent> = Vec::new();
        let summary = provider
            .stream(request, &mut events)
            .await
            .expect("stream runs");

        let kinds: Vec<_> = events.iter().map(|event| event.event_type).collect();
        assert_eq!(
            kinds,
            vec![
                ChatStreamEventType::ReasoningStart,
                ChatStreamEventType::ReasoningTitle,
                ChatStreamEventType::ReasoningDelta,
                ChatStreamEventType::ReasoningEnd,
                ChatStreamEventType::Content,
                ChatStreamEventType::Done,
            ]
        );
        assert_eq!(events[1].title.as_deref(), Some("Plan"));
        assert_eq!(events[2].delta.as_deref(), Some("Step"));
        assert_eq!(events[4].delta.as_deref(), Some("Hello world"));
        assert_eq!(
            events[5].usage.as_ref().and_then(|u| u.prompt_tokens),
            Some(10.0)
        );
        assert_eq!(events[5].model.as_deref(), Some("gpt-6-luna"));
        assert!(!summary.stopped);
        assert!(summary.error.is_none());
        assert_eq!(summary.model, "gpt-6-luna");
    }

    #[tokio::test]
    async fn streaming_parses_a_reasoning_title_split_across_deltas() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        enqueue_sse(
            &transport,
            &[
                "data: {\"type\":\"response.output_item.added\",\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\"}}\n\n",
                "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"delta\":\"**Plan\"}\n\n",
                "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"delta\":\"**\\n\\nbody\"}\n\n",
                "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"delta\":\" more\"}\n\n",
                "data: {\"type\":\"response.output_item.done\",\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\"}}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[]}}\n\n",
            ],
        );

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")])
            .with_delta_flush_ms(60_000);
        let mut events: Vec<ChatStreamEvent> = Vec::new();
        provider.stream(request, &mut events).await.expect("stream");

        assert_eq!(
            events
                .iter()
                .filter(|event| event.event_type == ChatStreamEventType::ReasoningDelta)
                .map(|event| event.delta.clone().unwrap_or_default())
                .collect::<String>(),
            "body more"
        );
        assert_eq!(
            events
                .iter()
                .find(|event| event.event_type == ChatStreamEventType::ReasoningTitle)
                .and_then(|event| event.title.clone())
                .as_deref(),
            Some("Plan")
        );
    }

    #[tokio::test]
    async fn streaming_falls_back_to_thinking_when_no_title_is_found() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        enqueue_sse(
            &transport,
            &[
                "data: {\"type\":\"response.output_item.added\",\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\"}}\n\n",
                "data: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_1\",\"delta\":\"plain thought\"}\n\n",
                "data: {\"type\":\"response.output_item.done\",\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\"}}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[]}}\n\n",
            ],
        );

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")])
            .with_delta_flush_ms(60_000);
        let mut events: Vec<ChatStreamEvent> = Vec::new();
        provider.stream(request, &mut events).await.expect("stream");

        assert_eq!(
            events
                .iter()
                .find(|event| event.event_type == ChatStreamEventType::ReasoningTitle)
                .and_then(|event| event.title.clone())
                .as_deref(),
            Some("Thinking...")
        );
        assert!(events.iter().any(|event| {
            event.event_type == ChatStreamEventType::ReasoningDelta
                && event.delta.as_deref() == Some("plain thought")
        }));
    }

    #[tokio::test]
    async fn streaming_reports_failed_responses_as_error_events() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        enqueue_sse(
            &transport,
            &["event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"boom\"}}}\n\n"],
        );

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")]);
        let mut events: Vec<covenant_core::chat::ChatStreamEvent> = Vec::new();
        let summary = provider.stream(request, &mut events).await.expect("stream");

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, ChatStreamEventType::Error);
        assert_eq!(events[0].error.as_deref(), Some("boom"));
        assert_eq!(summary.error.as_deref(), Some("boom"));
    }

    #[tokio::test]
    async fn failed_responses_without_a_message_use_the_default_text() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        enqueue_sse(
            &transport,
            &["data: {\"type\":\"response.failed\",\"response\":{}}\n\n"],
        );

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")]);
        let mut events: Vec<ChatStreamEvent> = Vec::new();
        provider.stream(request, &mut events).await.expect("stream");

        assert_eq!(
            events[0].error.as_deref(),
            Some("The model failed to complete the response.")
        );
    }

    #[tokio::test]
    async fn streaming_reports_incomplete_as_stopped_done() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        enqueue_sse(
            &transport,
            &["event: response.incomplete\ndata: {\"type\":\"response.incomplete\"}\n\n"],
        );

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")]);
        let mut events: Vec<covenant_core::chat::ChatStreamEvent> = Vec::new();
        let summary = provider.stream(request, &mut events).await.expect("stream");

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, ChatStreamEventType::Done);
        assert_eq!(events[0].stopped, Some(true));
        assert!(summary.stopped);
    }

    #[tokio::test]
    async fn streaming_handles_a_cancelled_token() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport);
        let token = tokio_util::sync::CancellationToken::new();
        token.cancel();

        let request =
            ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")]).with_cancellation(token);
        let mut events: Vec<covenant_core::chat::ChatStreamEvent> = Vec::new();
        let summary = provider.stream(request, &mut events).await.expect("stream");

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, ChatStreamEventType::Done);
        assert_eq!(events[0].stopped, Some(true));
        assert!(summary.stopped);
    }

    #[tokio::test]
    async fn streaming_maps_http_errors() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        transport.enqueue(MockResponse::new(
            401,
            b"{\"error\":{\"message\":\"bad key\"}}".to_vec(),
        ));

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")]);
        let mut events: Vec<covenant_core::chat::ChatStreamEvent> = Vec::new();
        let summary = provider.stream(request, &mut events).await.expect("stream");

        assert_eq!(events.len(), 1);
        assert!(events[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("bad key"));
        assert_eq!(
            summary.error.as_deref(),
            Some("OpenAI returned 401: bad key")
        );
    }

    #[tokio::test]
    async fn streaming_forwards_native_web_search_sources() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        enqueue_sse(
            &transport,
            &[
                "data: {\"type\":\"response.output_item.added\",\"item\":{\"id\":\"ws_1\",\"type\":\"web_search_call\",\"action\":{\"type\":\"search\",\"query\":\"rust\"}}}\n\n",
                "data: {\"type\":\"response.output_item.done\",\"item\":{\"id\":\"ws_1\",\"type\":\"web_search_call\",\"action\":{\"type\":\"search\",\"query\":\"rust\",\"sources\":[{\"title\":\"Rust\",\"url\":\"https://rust-lang.org\"}]}}}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[]}}\n\n",
            ],
        );

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")])
            .with_web_search(WebSearchMode::Native);
        let mut events: Vec<covenant_core::chat::ChatStreamEvent> = Vec::new();
        provider.stream(request, &mut events).await.expect("stream");

        let kinds: Vec<_> = events.iter().map(|event| event.event_type).collect();
        assert_eq!(
            kinds,
            vec![
                ChatStreamEventType::ToolStart,
                ChatStreamEventType::ToolQuery,
                ChatStreamEventType::Sources,
                ChatStreamEventType::Done,
            ]
        );
        assert_eq!(events[0].tool_type.as_deref(), Some("web_search"));
        assert_eq!(events[1].query.as_deref(), Some("rust"));
        assert_eq!(
            events[2].sources,
            Some(vec![Source {
                title: "Rust".into(),
                url: "https://rust-lang.org".into()
            }])
        );
    }

    #[tokio::test]
    async fn streaming_runs_the_tool_loop_with_an_invoker() {
        struct EchoInvoker;

        #[async_trait]
        impl crate::provider::ToolInvoker for EchoInvoker {
            async fn invoke(
                &self,
                call: &ToolCall,
                _cancel: &tokio_util::sync::CancellationToken,
            ) -> crate::provider::ToolOutcome {
                crate::provider::ToolOutcome {
                    content: format!("ran {}", call.name),
                    query: Some("ls".to_string()),
                    ..Default::default()
                }
            }
        }

        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        enqueue_sse(
            &transport,
            &[
                "data: {\"type\":\"response.output_item.added\",\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"terminal_run\"}}\n\n",
                "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"delta\":\"{\\\"command\\\":\\\"ls\\\"}\"}\n\n",
                "data: {\"type\":\"response.output_item.done\",\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"terminal_run\",\"arguments\":\"{\\\"command\\\":\\\"ls\\\"}\"}}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"terminal_run\",\"arguments\":\"{\\\"command\\\":\\\"ls\\\"}\"}]}}\n\n",
            ],
        );
        enqueue_sse(
            &transport,
            &[
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"done\"}\n\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[]}}\n\n",
            ],
        );

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")])
            .with_tools(vec![ToolDefinition::new(
                "terminal_run",
                "Run",
                json!({ "type": "object" }),
                ToolKind::Builtin,
            )])
            .with_tool_invoker(Arc::new(EchoInvoker));
        let mut events: Vec<covenant_core::chat::ChatStreamEvent> = Vec::new();
        provider.stream(request, &mut events).await.expect("stream");

        let kinds: Vec<_> = events.iter().map(|event| event.event_type).collect();
        assert!(kinds.contains(&ChatStreamEventType::ToolStart));
        assert!(kinds.contains(&ChatStreamEventType::ToolQuery));
        assert!(kinds.contains(&ChatStreamEventType::ToolResult));
        assert_eq!(
            events
                .iter()
                .rfind(|event| event.event_type == ChatStreamEventType::ToolResult)
                .and_then(|event| event.content.clone()),
            Some("ran terminal_run".to_string())
        );

        let second = transport.last_request().expect("second request");
        let body = second.json_body().expect("json body");
        let input = body["input"].as_array().expect("input array");
        assert!(input
            .iter()
            .any(|item| item["type"] == json!("function_call_output")
                && item["call_id"] == json!("call_1")
                && item["output"] == json!("ran terminal_run")));
    }

    #[tokio::test]
    async fn complete_returns_the_trimmed_output_text() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        transport.enqueue_json(&json!({ "output_text": "  a title  " }));

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")]);
        let text = provider.complete(request).await.expect("completion");
        assert_eq!(text, "a title");

        let sent = transport.last_request().expect("request");
        let body = sent.json_body().expect("json");
        assert!(body.get("stream").is_none());
    }

    #[tokio::test]
    async fn complete_falls_back_to_output_parts() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        transport.enqueue_json(&json!({
            "output": [{ "content": [{ "type": "output_text", "text": "hello" }, { "type": "output_text", "text": " world" }] }]
        }));

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")]);
        assert_eq!(
            provider.complete(request).await.expect("completion"),
            "hello world"
        );
    }

    #[tokio::test]
    async fn complete_reports_http_errors() {
        let transport = Arc::new(MockTransport::new());
        let provider = provider(transport.clone());
        transport.enqueue_text(429, "{\"error\":{\"message\":\"slow down\"}}");

        let request = ChatRequest::new("s1", "gpt-6-luna", vec![user_message("hi")]);
        let error = provider.complete(request).await.expect_err("rate limited");
        assert_eq!(
            error,
            AiError::http("OpenAI", 429, ": slow down".to_string())
        );
    }

    #[test]
    fn output_text_extraction_prefers_the_top_level_field() {
        assert_eq!(
            extract_output_text(&json!({ "output_text": " top " })).as_deref(),
            Some("top")
        );
        assert_eq!(
            extract_output_text(&json!({ "output": [{ "content": [] }] })),
            None
        );
    }

    #[test]
    fn function_calls_read_the_model_output() {
        let tools = vec![ToolDefinition::new(
            "web_search",
            "Search",
            json!({ "type": "object" }),
            ToolKind::Builtin,
        )];
        let output = vec![
            json!({ "type": "message" }),
            json!({ "type": "function_call", "id": "fc_1", "call_id": "c1", "name": "web_search", "arguments": "{\"query\":\"x\"}" }),
            json!({ "type": "function_call", "call_id": "c2", "name": "mcp_tool" }),
        ];
        let calls = function_calls(&output, &tools);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].kind, ToolKind::Builtin);
        assert_eq!(calls[0].item_id, "fc_1");
        assert_eq!(calls[1].kind, ToolKind::Mcp);
        assert_eq!(calls[1].item_id, "c2");
    }

    #[test]
    fn builtin_queries_prefer_the_command() {
        assert_eq!(
            builtin_query("{\"command\":\" ls \"}").as_deref(),
            Some("ls")
        );
        assert_eq!(
            builtin_query("{\"query\":\"rust\"}").as_deref(),
            Some("rust")
        );
        assert_eq!(builtin_query("not json"), None);
        assert_eq!(builtin_query("{\"command\":\"  \"}"), None);
    }
}
