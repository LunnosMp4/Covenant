//! Provider contract shared by [`crate::openai`] and [`crate::opencode`].
//!
//! A provider owns *one* model + credentials and turns a [`ChatRequest`] into
//! chat-stream events. Streaming events are coalesced through
//! [`covenant_core::stream::DeltaCoalescer`] (content and reasoning deltas are
//! merged; any non-delta event flushes the buffer first so ordering is
//! preserved), then handed to the [`ChatSink`].
//!
//! `stream` always emits a terminal `done` or `error` event and returns
//! `Ok(StreamSummary)`; `Err` is reserved for request-level failures detected
//! before anything was emitted (missing credentials, empty messages, ...).

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Map, Value};
use tokio_util::sync::CancellationToken;

use covenant_core::chat::{
    ChatMessage, ChatMessageImage, ChatRole, ChatStreamEvent, ChatStreamEventType, ChatUsage,
    Source, ToolStatus,
};
use covenant_core::models::{
    model_does_reasoning_for, model_supports_temperature_for, model_supports_web_search,
    resolve_reasoning_effort, AiModelOption, ChatProviderId, NativeApiFamily, WebSearchSupport,
    REASONING_EFFORT_OPTIONS,
};
use covenant_core::stream::{DeltaCoalescer, DeltaSink, CHAT_DELTA_FLUSH_MS};

use crate::error::AiError;

/// Base chat instructions (audit §5.3, verbatim).
pub const COVENANT_INSTRUCTIONS: &str = "You are Covenant, a helpful, concise AI assistant integrated into a user's operating system. Keep your answers brief and to the point.";

/// Conversation title model (`CONVERSATION_TITLE_MODEL`).
pub const CONVERSATION_TITLE_MODEL: &str = "gpt-6-luna";
/// Maximum tool-call rounds in one chat turn (`MAX_MCP_TOOL_ROUNDS`).
pub const MAX_TOOL_ROUNDS: usize = 5;
/// Tool results are displayed up to this length before truncation.
pub const MAX_TOOL_RESULT_DISPLAY_LENGTH: usize = 1_200;
/// Parallel independent tool calls per round (`MAX_PARALLEL_MCP_CALLS`).
pub const MAX_PARALLEL_TOOL_CALLS: usize = 4;
/// Temperature used for models that do not reason (`buildResponseParams`).
pub const DEFAULT_TEMPERATURE: f64 = 0.7;

/// `getOpenAIKey`: trimmed config key, then `OPENAI_API_KEY`.
pub fn get_openai_key(config: &covenant_core::config::AppConfig) -> String {
    let configured = config.api_key.trim();
    if !configured.is_empty() {
        return configured.to_string();
    }
    std::env::var("OPENAI_API_KEY")
        .map(|value| value.trim().to_string())
        .unwrap_or_default()
}

/// The actionable missing-key error for a provider (`providerKeyError`).
pub fn provider_key_error(provider: ChatProviderId) -> AiError {
    match provider {
        ChatProviderId::Opencode => AiError::MissingOpenCodeKey,
        ChatProviderId::Openai => AiError::MissingOpenAiKey,
    }
}

/// `ses_<uuid>`; keeps an existing `ses_` prefix.
pub fn normalize_session_id(value: Option<&str>) -> String {
    match value.map(str::trim).filter(|value| !value.is_empty()) {
        Some(id) if id.starts_with("ses_") => id.to_string(),
        Some(id) => format!("ses_{id}"),
        None => format!("ses_{}", uuid::Uuid::new_v4()),
    }
}

/// Which web-search integration the request should advertise to the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WebSearchMode {
    /// Web search disabled for this turn.
    #[default]
    Off,
    /// Provider-side search (`tools: [{ type: "web_search" }]`).
    Native,
    /// A `web_search` function tool the host executes.
    Tool,
}

impl WebSearchMode {
    pub const fn is_enabled(self) -> bool {
        !matches!(self, WebSearchMode::Off)
    }
}

/// Whether a tool is executed by the host (builtin) or through MCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolKind {
    /// Terminal / generative-UI / web-search handlers.
    #[default]
    Builtin,
    /// MCP server tools.
    Mcp,
}

/// One function tool exposed to the model.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub kind: ToolKind,
    /// UI tool type (`terminal`, `web_search`, `ui`, ...) shown on `tool-start`.
    pub tool_type: Option<String>,
    /// MCP server display name (enables `Server › tool` labels).
    pub server_name: Option<String>,
    /// MCP server id (persisted on the reasoning step).
    pub server_id: Option<String>,
}

impl ToolDefinition {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
        kind: ToolKind,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
            kind,
            tool_type: None,
            server_name: None,
            server_id: None,
        }
    }

    pub fn with_tool_type(mut self, tool_type: impl Into<String>) -> Self {
        self.tool_type = Some(tool_type.into());
        self
    }

    pub fn with_server(
        mut self,
        server_name: impl Into<String>,
        server_id: impl Into<String>,
    ) -> Self {
        self.server_name = Some(server_name.into());
        self.server_id = Some(server_id.into());
        self
    }

    /// Display label on the reasoning timeline.
    pub fn display_name(&self) -> String {
        match (&self.server_name, self.kind) {
            (Some(server), ToolKind::Mcp) => format!("{server} › {}", self.name),
            _ => self.name.clone(),
        }
    }

    /// `builtin.toolType ?? 'terminal'` / `'mcp'`.
    pub fn tool_type_label(&self) -> String {
        match self.tool_type.as_deref() {
            Some(tool_type) => tool_type.to_string(),
            None => match self.kind {
                ToolKind::Builtin => "terminal".to_string(),
                ToolKind::Mcp => "mcp".to_string(),
            },
        }
    }

    /// Responses API serialization: `{type:"function", name, description, parameters}`.
    pub fn to_responses_value(&self) -> Value {
        json!({
            "type": "function",
            "name": self.name,
            "description": self.description,
            "parameters": self.parameters,
        })
    }

    /// Chat Completions serialization (functions nested under `function`).
    pub fn to_chat_completions_value(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters,
            }
        })
    }
}

/// A tool invocation requested by the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// Responses item id (or a synthesized id for other wire APIs).
    pub item_id: String,
    /// `call_id` used to append the output.
    pub call_id: String,
    pub name: String,
    pub arguments: String,
    pub kind: ToolKind,
}

/// Result of a tool invocation.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ToolOutcome {
    pub content: String,
    pub is_error: bool,
    pub query: Option<String>,
    pub sources: Vec<Source>,
    /// Validated generative-UI surface, emitted before the tool row.
    pub part: Option<Value>,
}

/// Executes tool calls for the provider's tool loop.
#[async_trait]
pub trait ToolInvoker: Send + Sync {
    async fn invoke(&self, call: &ToolCall, cancel: &CancellationToken) -> ToolOutcome;
}

/// Destination of coalesced chat-stream events.
pub trait ChatSink: Send {
    fn send(&mut self, event: ChatStreamEvent);
}

impl<F> ChatSink for F
where
    F: FnMut(ChatStreamEvent) + Send,
{
    fn send(&mut self, event: ChatStreamEvent) {
        self(event);
    }
}

impl ChatSink for Vec<ChatStreamEvent> {
    fn send(&mut self, event: ChatStreamEvent) {
        self.push(event);
    }
}

/// Outcome of one streamed turn (already forwarded to the sink).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamSummary {
    pub model: String,
    pub usage: Option<ChatUsage>,
    /// The user cancelled, or the model reported `incomplete`/`length`.
    pub stopped: bool,
    /// Set when the terminal event was `error`.
    pub error: Option<String>,
}

/// One chat turn.
///
/// `reasoning_effort = None` means "do not reason" (used by the title call);
/// callers usually pass `Some(config.reasoningEffort)`.
pub struct ChatRequest {
    pub stream_id: String,
    pub model: String,
    pub messages: Vec<ChatMessage>,
    /// Extra instructions appended after [`COVENANT_INSTRUCTIONS`], or used
    /// alone when [`ChatRequest::include_base_instructions`] is `false`.
    pub instructions: Option<String>,
    pub include_base_instructions: bool,
    pub reasoning_effort: Option<String>,
    pub temperature: Option<f64>,
    pub max_output_tokens: Option<u32>,
    pub tools: Vec<ToolDefinition>,
    pub web_search: WebSearchMode,
    /// Label shown on `tool-start` (e.g. `SearXNG`).
    pub web_search_provider_label: Option<String>,
    pub delta_flush_ms: u64,
    pub tool_rounds: usize,
    pub session_id: Option<String>,
    pub tool_invoker: Option<Arc<dyn ToolInvoker>>,
    pub cancel: Option<CancellationToken>,
}

impl fmt::Debug for ChatRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChatRequest")
            .field("stream_id", &self.stream_id)
            .field("model", &self.model)
            .field("messages", &self.messages.len())
            .field("instructions", &self.instructions)
            .field("include_base_instructions", &self.include_base_instructions)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("temperature", &self.temperature)
            .field("max_output_tokens", &self.max_output_tokens)
            .field("tools", &self.tools)
            .field("web_search", &self.web_search)
            .field("web_search_provider_label", &self.web_search_provider_label)
            .field("delta_flush_ms", &self.delta_flush_ms)
            .field("tool_rounds", &self.tool_rounds)
            .field("session_id", &self.session_id)
            .field("tool_invoker", &self.tool_invoker.is_some())
            .finish()
    }
}

impl ChatRequest {
    pub fn new(
        stream_id: impl Into<String>,
        model: impl Into<String>,
        messages: Vec<ChatMessage>,
    ) -> Self {
        Self {
            stream_id: stream_id.into(),
            model: model.into(),
            messages,
            instructions: None,
            include_base_instructions: true,
            reasoning_effort: None,
            temperature: None,
            max_output_tokens: None,
            tools: Vec::new(),
            web_search: WebSearchMode::Off,
            web_search_provider_label: None,
            delta_flush_ms: CHAT_DELTA_FLUSH_MS,
            tool_rounds: MAX_TOOL_ROUNDS,
            session_id: None,
            tool_invoker: None,
            cancel: None,
        }
    }

    pub fn with_global_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    /// Replaces the base instructions entirely (title generation).
    pub fn with_instructions_only(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self.include_base_instructions = false;
        self
    }

    pub fn with_reasoning_effort(mut self, effort: impl Into<String>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    pub fn with_temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }

    pub fn with_max_output_tokens(mut self, tokens: u32) -> Self {
        self.max_output_tokens = Some(tokens);
        self
    }

    pub fn with_tools(mut self, tools: Vec<ToolDefinition>) -> Self {
        self.tools = tools;
        self
    }

    pub fn with_web_search(mut self, mode: WebSearchMode) -> Self {
        self.web_search = mode;
        self
    }

    pub fn with_web_search_provider_label(mut self, label: impl Into<String>) -> Self {
        self.web_search_provider_label = Some(label.into());
        self
    }

    pub fn with_delta_flush_ms(mut self, flush_ms: u64) -> Self {
        self.delta_flush_ms = flush_ms;
        self
    }

    pub fn with_tool_rounds(mut self, rounds: usize) -> Self {
        self.tool_rounds = rounds;
        self
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    pub fn with_tool_invoker(mut self, invoker: Arc<dyn ToolInvoker>) -> Self {
        self.tool_invoker = Some(invoker);
        self
    }

    pub fn with_cancellation(mut self, cancel: CancellationToken) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Instructions actually sent to the model.
    pub fn instructions_text(&self) -> String {
        match (self.instructions.as_deref(), self.include_base_instructions) {
            (Some(extra), true) => {
                format!("{COVENANT_INSTRUCTIONS}\n\n{}", extra.trim())
            }
            (Some(text), false) => text.trim().to_string(),
            (None, true) => COVENANT_INSTRUCTIONS.to_string(),
            (None, false) => String::new(),
        }
    }

    /// Capabilities for the model this request targets.
    pub fn resolved_model<'a>(
        &'a self,
        provider: ChatProviderId,
        model_option: Option<&'a AiModelOption>,
    ) -> ResolvedModel<'a> {
        ResolvedModel::new(provider, &self.model, model_option)
    }

    pub fn cancel_token(&self) -> Option<&CancellationToken> {
        self.cancel.as_ref()
    }
}

/// Capability resolution for one model, with the catalog fallbacks the audit
/// requires (unknown OpenCode ids get a permissive option).
#[derive(Debug, Clone, Copy)]
pub struct ResolvedModel<'a> {
    pub provider: ChatProviderId,
    pub model_id: &'a str,
    pub option: Option<&'a AiModelOption>,
}

impl<'a> ResolvedModel<'a> {
    pub const fn new(
        provider: ChatProviderId,
        model_id: &'a str,
        option: Option<&'a AiModelOption>,
    ) -> Self {
        Self {
            provider,
            model_id,
            option,
        }
    }

    pub fn supports_reasoning(self) -> bool {
        match self.option {
            Some(option) => option.supports_reasoning,
            None => model_does_reasoning_for(self.provider, self.model_id),
        }
    }

    pub fn supports_temperature(self) -> bool {
        match self.option {
            Some(option) => option.supports_temperature,
            None => model_supports_temperature_for(self.provider, self.model_id),
        }
    }

    pub fn supports_tools(self) -> bool {
        self.option.is_none_or(|option| option.supports_tools)
    }

    pub fn supports_native_web_search(self) -> bool {
        match self.option {
            Some(option) => option.web_search == WebSearchSupport::Native,
            None => model_supports_web_search(self.model_id),
        }
    }

    pub fn native_api(self) -> NativeApiFamily {
        self.option
            .and_then(|option| option.native_api)
            .unwrap_or(NativeApiFamily::Responses)
    }

    /// Snaps the requested effort onto the levels the model offers. `None`
    /// means the payload must not carry a `reasoning` field.
    pub fn effective_effort(self, requested: Option<&str>) -> Option<String> {
        if !self.supports_reasoning() {
            return None;
        }
        let requested = requested?.trim();
        if requested.is_empty() {
            return None;
        }
        let supported: Vec<String> = match self.option {
            Some(option) => option.reasoning_efforts.clone(),
            None => REASONING_EFFORT_OPTIONS
                .iter()
                .map(|effort| (*effort).to_string())
                .collect(),
        };
        resolve_reasoning_effort(Some(requested), &supported)
    }

    /// `temperature` is only sent to models that accept it.
    pub fn effective_temperature(self, requested: Option<f64>) -> Option<f64> {
        if self.supports_temperature() {
            Some(requested.unwrap_or(DEFAULT_TEMPERATURE))
        } else {
            None
        }
    }
}

/// A provider for one model + credentials.
#[async_trait]
pub trait ChatProvider: Send + Sync {
    fn provider_id(&self) -> ChatProviderId;

    fn model(&self) -> &str;

    /// Catalog entry used for capabilities (may be `None` for unknown ids).
    fn model_option(&self) -> Option<&AiModelOption> {
        None
    }

    /// Model used for conversation titles.
    fn title_model(&self) -> String {
        CONVERSATION_TITLE_MODEL.to_string()
    }

    /// Streams one turn, emitting every event (including `done`/`error`).
    async fn stream(
        &self,
        request: ChatRequest,
        sink: &mut dyn ChatSink,
    ) -> Result<StreamSummary, AiError>;

    /// Non-streaming completion, returning the trimmed answer.
    async fn complete(&self, request: ChatRequest) -> Result<String, AiError>;

    /// Generates a conversation title (normalized, never empty).
    async fn title(&self, prompt: &str) -> Result<String, AiError>;
}

// ---------------------------------------------------------------------------
// Event emission
// ---------------------------------------------------------------------------

struct SinkForwarder<'a> {
    sink: &'a mut dyn ChatSink,
}

impl DeltaSink for SinkForwarder<'_> {
    fn forward(&mut self, event: &ChatStreamEvent) {
        self.sink.send(event.clone());
    }
}

/// Emits coalesced events to the caller's sink.
pub struct EventEmitter<'a> {
    coalescer: DeltaCoalescer<SinkForwarder<'a>>,
    flush_after: Duration,
    last_flush: Instant,
}

impl<'a> EventEmitter<'a> {
    pub fn new(stream_id: impl Into<String>, flush_ms: u64, sink: &'a mut dyn ChatSink) -> Self {
        Self {
            coalescer: DeltaCoalescer::new(stream_id, SinkForwarder { sink }),
            flush_after: Duration::from_millis(flush_ms),
            last_flush: Instant::now(),
        }
    }

    pub fn stream_id(&self) -> &str {
        self.coalescer.stream_id()
    }

    /// Buffers text deltas; forwards everything else (after flushing pending
    /// text, which preserves event order).
    pub fn send(&mut self, event: ChatStreamEvent) {
        self.coalescer.send(event);
        if !self.coalescer.has_pending() {
            self.last_flush = Instant::now();
            return;
        }
        if self.last_flush.elapsed() >= self.flush_after {
            self.flush();
        }
    }

    pub fn flush(&mut self) {
        self.coalescer.flush();
        self.last_flush = Instant::now();
    }
}

/// Builds an event of `event_type` for `stream_id`, with every payload field
/// unset.
pub fn stream_event(stream_id: &str, event_type: ChatStreamEventType) -> ChatStreamEvent {
    ChatStreamEvent::new(stream_id, event_type)
}

// ---------------------------------------------------------------------------
// Request conversion
// ---------------------------------------------------------------------------

/// Responses API input items. `system` maps to `developer`; content arrays are
/// passed through untouched (audit §6.3).
pub fn responses_input(messages: &[ChatMessage]) -> Vec<Value> {
    messages
        .iter()
        .filter_map(|message| {
            let role = match message.role {
                ChatRole::System => "developer",
                ChatRole::User => "user",
                ChatRole::Assistant => "assistant",
            };
            let images = message.images.as_deref().unwrap_or_default();
            if message.content.is_empty() && images.is_empty() {
                return None;
            }

            let content = if images.is_empty() {
                Value::String(message.content.clone())
            } else {
                let mut parts = Vec::with_capacity(images.len() + 1);
                if !message.content.is_empty() {
                    parts.push(json!({ "type": "input_text", "text": message.content }));
                }
                for image in images {
                    parts.push(json!({
                        "type": "input_image",
                        "image_url": image_data_url(image),
                    }));
                }
                Value::Array(parts)
            };

            Some(json!({ "role": role, "content": content }))
        })
        .collect()
}

/// Chat Completions messages (`role` + string or multimodal parts).
pub fn chat_completions_messages(messages: &[ChatMessage]) -> Vec<Value> {
    messages
        .iter()
        .filter_map(|message| {
            let role = match message.role {
                ChatRole::System => "system",
                ChatRole::User => "user",
                ChatRole::Assistant => "assistant",
            };
            let images = message.images.as_deref().unwrap_or_default();
            if message.content.is_empty() && images.is_empty() {
                return None;
            }

            let content = if images.is_empty() {
                Value::String(message.content.clone())
            } else {
                let mut parts = Vec::with_capacity(images.len() + 1);
                if !message.content.is_empty() {
                    parts.push(json!({ "type": "text", "text": message.content }));
                }
                for image in images {
                    parts.push(json!({
                        "type": "image_url",
                        "image_url": { "url": image_data_url(image) },
                    }));
                }
                Value::Array(parts)
            };

            Some(json!({ "role": role, "content": content }))
        })
        .collect()
}

/// `data:<mime>;base64,<payload>`; passes an existing data URL through.
pub fn image_data_url(image: &ChatMessageImage) -> String {
    if image.base64.starts_with("data:") {
        image.base64.clone()
    } else {
        let mime = if image.mime_type.is_empty() {
            "image/png"
        } else {
            image.mime_type.as_str()
        };
        format!("data:{mime};base64,{}", image.base64)
    }
}

/// The `web_search` function tool (verbatim from `messages.ts`).
pub fn web_search_tool_definition() -> Value {
    json!({
        "type": "function",
        "name": "web_search",
        "description": "Search the web for current information. Use this when the answer depends on recent events, live data, or facts you are not confident about. Returns a short summary and source links.",
        "parameters": {
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "The search query."
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }
    })
}

/// `extractWebSearchQuery`: first query, then `query`, `pattern`, `url`.
pub fn extract_web_search_query(action: Option<&Value>) -> String {
    let Some(action) = action else {
        return String::new();
    };
    if let Some(queries) = action.get("queries").and_then(Value::as_array) {
        if let Some(first) = queries.first() {
            if let Some(text) = first.as_str() {
                return text.to_string();
            }
        }
    }
    for key in ["query", "pattern", "url"] {
        if let Some(text) = action.get(key).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return text.to_string();
            }
        }
    }
    String::new()
}

/// Collects web-search sources from a `web_search_call` action.
pub fn collect_sources(action: Option<&Value>) -> Vec<Source> {
    let Some(action) = action else {
        return Vec::new();
    };

    let mut entries: Vec<&Value> = Vec::new();
    if let Some(sources) = action.get("sources").and_then(Value::as_array) {
        entries.extend(sources.iter());
    } else if let Some(results) = action.get("results").and_then(Value::as_array) {
        for entry in results {
            if let Some(nested) = entry.get("results").and_then(Value::as_array) {
                entries.extend(nested.iter());
            } else if let Some(nested) = entry.get("sources").and_then(Value::as_array) {
                entries.extend(nested.iter());
            }
        }
    }

    let mut sources = Vec::new();
    for entry in entries {
        let Some(object) = entry.as_object() else {
            continue;
        };
        let url = str_field(object, &["url", "link", "href"]);
        if url.is_empty() {
            continue;
        }
        let title = str_field(object, &["title", "name"]);
        sources.push(Source { title, url });
    }
    sources
}

fn str_field(object: &Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(text) = object.get(*key).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

/// `truncateMcpResult`: trims, then cuts at 1 200 chars with a marker.
pub fn truncate_tool_result(content: &str) -> String {
    let trimmed = content.trim();
    let characters: Vec<char> = trimmed.chars().collect();
    if characters.len() <= MAX_TOOL_RESULT_DISPLAY_LENGTH {
        return trimmed.to_string();
    }
    let mut truncated: String = characters[..MAX_TOOL_RESULT_DISPLAY_LENGTH]
        .iter()
        .collect();
    truncated.push_str("\n… (truncated)");
    truncated
}

/// Parses the `**Title**\n\nBody` reasoning summary prefix.
pub fn parse_reasoning_title(buffer: &str) -> Option<(String, String)> {
    let rest = buffer.strip_prefix("**")?;
    let end = rest.find('*')?;
    if !rest[end..].starts_with("**") {
        return None;
    }
    let title = &rest[..end];
    if title.is_empty() || title.contains('\n') {
        return None;
    }
    let remainder = rest[end + 2..].strip_prefix("\n\n")?;
    Some((title.to_string(), remainder.to_string()))
}

/// `sanitizeResponseOutputForProvider`: OpenCode only accepts `message` and
/// `function_call` continuation items.
pub fn sanitize_response_output_for_provider(
    output: &[Value],
    provider: ChatProviderId,
) -> Vec<Value> {
    output
        .iter()
        .filter(|item| {
            if provider == ChatProviderId::Opencode {
                matches!(
                    item.get("type").and_then(Value::as_str),
                    Some("message") | Some("function_call")
                )
            } else {
                true
            }
        })
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Usage mapping
// ---------------------------------------------------------------------------

fn finite(object: &Map<String, Value>, key: &str) -> Option<f64> {
    object
        .get(key)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
}

fn nested<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a Map<String, Value>> {
    object.get(key).and_then(Value::as_object)
}

/// Maps a Responses `usage` object onto [`ChatUsage`] (audit §3.9), including
/// the OpenCode `cost` / `opencode.*` billing fields.
pub fn responses_usage(usage: Option<&Value>) -> Option<ChatUsage> {
    let object = usage?.as_object()?;
    let details = nested(object, "input_tokens_details");
    let output_details = nested(object, "output_tokens_details");
    let opencode = nested(object, "opencode");

    let usage = ChatUsage {
        prompt_tokens: finite(object, "input_tokens"),
        cached_prompt_tokens: details.and_then(|details| finite(details, "cached_tokens")),
        cache_write_prompt_tokens: details
            .and_then(|details| finite(details, "cache_creation_tokens"))
            .or_else(|| finite(object, "cache_creation_input_tokens"))
            .or_else(|| finite(object, "cache_write_tokens")),
        completion_tokens: finite(object, "output_tokens"),
        total_tokens: finite(object, "total_tokens"),
        reasoning_tokens: output_details.and_then(|details| finite(details, "reasoning_tokens")),
        cost: finite(object, "cost"),
        list_cost: opencode.and_then(|opencode| finite(opencode, "list_cost")),
        allowance: opencode.and_then(|opencode| finite(opencode, "allowance")),
        billing_source: opencode
            .and_then(|opencode| opencode.get("billing_source"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    };

    if usage.is_empty() {
        None
    } else {
        Some(usage)
    }
}

/// Maps a Chat Completions `usage` chunk onto [`ChatUsage`].
pub fn chat_completions_usage(usage: Option<&Value>) -> Option<ChatUsage> {
    let object = usage?.as_object()?;
    let prompt_details = nested(object, "prompt_tokens_details");
    let completion_details = nested(object, "completion_tokens_details");
    let opencode = nested(object, "opencode");

    let usage = ChatUsage {
        prompt_tokens: finite(object, "prompt_tokens"),
        cached_prompt_tokens: prompt_details
            .and_then(|details| finite(details, "cached_tokens"))
            .or_else(|| finite(object, "prompt_cache_hit_tokens")),
        cache_write_prompt_tokens: finite(object, "cache_write_tokens"),
        completion_tokens: finite(object, "completion_tokens"),
        total_tokens: finite(object, "total_tokens"),
        reasoning_tokens: completion_details
            .and_then(|details| finite(details, "reasoning_tokens")),
        cost: finite(object, "cost"),
        list_cost: opencode.and_then(|opencode| finite(opencode, "list_cost")),
        allowance: opencode.and_then(|opencode| finite(opencode, "allowance")),
        billing_source: opencode
            .and_then(|opencode| opencode.get("billing_source"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    };

    if usage.is_empty() {
        None
    } else {
        Some(usage)
    }
}

// ---------------------------------------------------------------------------
// Terminal events and tool execution
// ---------------------------------------------------------------------------

/// Emits the terminal `done` event (`stopped` set only for user cancels and
/// incomplete responses, matching `chat:stream-event`).
pub fn emit_done(
    emitter: &mut EventEmitter<'_>,
    request: &ChatRequest,
    summary: &StreamSummary,
    stopped: bool,
) {
    let mut event = stream_event(&request.stream_id, ChatStreamEventType::Done);
    event.usage = summary.usage.clone();
    event.model = Some(summary.model.clone());
    if stopped {
        event.stopped = Some(true);
    }
    emitter.send(event);
}

/// Emits an `error` event with the user-facing message.
pub fn emit_error(emitter: &mut EventEmitter<'_>, request: &ChatRequest, message: &str) {
    let mut event = stream_event(&request.stream_id, ChatStreamEventType::Error);
    event.error = Some(message.to_string());
    emitter.send(event);
}

/// Looks a tool definition up by its model-facing name.
pub fn find_tool<'a>(tools: &'a [ToolDefinition], name: &str) -> Option<&'a ToolDefinition> {
    tools.iter().find(|tool| tool.name == name)
}

fn tool_type_label(call: &ToolCall, definition: Option<&ToolDefinition>) -> String {
    definition.map_or_else(
        || match call.kind {
            ToolKind::Builtin => "terminal".to_string(),
            ToolKind::Mcp => "mcp".to_string(),
        },
        ToolDefinition::tool_type_label,
    )
}

/// `tool-result` with `status: running`, sent before execution starts.
pub fn emit_tool_running(emitter: &mut EventEmitter<'_>, request: &ChatRequest, call: &ToolCall) {
    let definition = find_tool(&request.tools, &call.name);
    let mut event = stream_event(&request.stream_id, ChatStreamEventType::ToolResult);
    event.item_id = Some(call.item_id.clone());
    event.tool_type = Some(tool_type_label(call, definition));
    event.tool_name = Some(call.name.clone());
    event.server_name = definition.and_then(|tool| tool.server_name.clone());
    event.status = Some(ToolStatus::Running);
    emitter.send(event);
}

/// `tool-result` with a final status and the (already truncated) content.
pub fn emit_tool_result(
    emitter: &mut EventEmitter<'_>,
    request: &ChatRequest,
    call: &ToolCall,
    status: ToolStatus,
    content: &str,
) {
    let definition = find_tool(&request.tools, &call.name);
    let mut event = stream_event(&request.stream_id, ChatStreamEventType::ToolResult);
    event.item_id = Some(call.item_id.clone());
    event.tool_type = Some(tool_type_label(call, definition));
    event.tool_name = Some(call.name.clone());
    event.server_name = definition.and_then(|tool| tool.server_name.clone());
    event.status = Some(status);
    event.content = Some(content.to_string());
    emitter.send(event);
}

/// Emits the visual surface, the tool row, the query and any sources of one
/// completed invocation.
pub fn emit_tool_outcome(
    emitter: &mut EventEmitter<'_>,
    request: &ChatRequest,
    call: &ToolCall,
    outcome: &ToolOutcome,
) {
    if let Some(part) = outcome.part.clone() {
        let mut event = stream_event(&request.stream_id, ChatStreamEventType::UiSurface);
        event.part = Some(part);
        emitter.send(event);
    }

    emit_tool_result(
        emitter,
        request,
        call,
        if outcome.is_error {
            ToolStatus::Error
        } else {
            ToolStatus::Done
        },
        &truncate_tool_result(&outcome.content),
    );

    if let Some(query) = outcome.query.clone() {
        let mut event = stream_event(&request.stream_id, ChatStreamEventType::ToolQuery);
        event.item_id = Some(call.item_id.clone());
        event.query = Some(query.clone());
        emitter.send(event);

        if !outcome.sources.is_empty() {
            let mut event = stream_event(&request.stream_id, ChatStreamEventType::Sources);
            event.item_id = Some(call.item_id.clone());
            event.sources = Some(outcome.sources.clone());
            event.query = Some(query);
            emitter.send(event);
        }
    } else if !outcome.sources.is_empty() {
        let mut event = stream_event(&request.stream_id, ChatStreamEventType::Sources);
        event.item_id = Some(call.item_id.clone());
        event.sources = Some(outcome.sources.clone());
        emitter.send(event);
    }
}

/// Runs one round of tool calls and emits every related event.
///
/// Builtins run sequentially in their original order (terminal side effects
/// must interleave); independent MCP calls run [`MAX_PARALLEL_TOOL_CALLS`] at a
/// time. Results stay in the model's order.
pub async fn execute_tool_calls(
    request: &ChatRequest,
    calls: &[ToolCall],
    invoker: &dyn ToolInvoker,
    emitter: &mut EventEmitter<'_>,
) -> Vec<ToolOutcome> {
    let cancel = request.cancel.clone().unwrap_or_default();

    for call in calls {
        emit_tool_running(emitter, request, call);
    }

    let sequential = calls.iter().any(|call| call.kind == ToolKind::Builtin);
    let mut outcomes = Vec::with_capacity(calls.len());

    if sequential {
        for call in calls {
            let outcome = invoker.invoke(call, &cancel).await;
            emit_tool_outcome(emitter, request, call, &outcome);
            outcomes.push(outcome);
        }
    } else {
        for chunk in calls.chunks(MAX_PARALLEL_TOOL_CALLS) {
            let futures = chunk
                .iter()
                .map(|call| invoker.invoke(call, &cancel))
                .collect::<Vec<_>>();
            let batch = futures_util::future::join_all(futures).await;
            for (call, outcome) in chunk.iter().zip(batch) {
                emit_tool_outcome(emitter, request, call, &outcome);
                outcomes.push(outcome);
            }
        }
    }

    outcomes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: ChatRole, content: &str) -> ChatMessage {
        ChatMessage {
            id: "m1".into(),
            role,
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

    #[test]
    fn instructions_are_base_plus_global() {
        let request = ChatRequest::new("s", "gpt-6-luna", Vec::new());
        assert_eq!(request.instructions_text(), COVENANT_INSTRUCTIONS);

        let request = request.with_global_instructions("Be terse.");
        assert_eq!(
            request.instructions_text(),
            format!("{COVENANT_INSTRUCTIONS}\n\nBe terse.")
        );

        let request =
            ChatRequest::new("s", "gpt-6-luna", Vec::new()).with_instructions_only("Only this.");
        assert_eq!(request.instructions_text(), "Only this.");

        let request = ChatRequest::new("s", "gpt-6-luna", Vec::new()).with_instructions_only("");
        assert_eq!(request.instructions_text(), "");
    }

    #[test]
    fn responses_input_maps_system_to_developer_and_keeps_arrays() {
        let items = responses_input(&[
            message(ChatRole::System, "rules"),
            message(ChatRole::User, "hi"),
            message(ChatRole::Assistant, "hello"),
        ]);
        assert_eq!(
            items,
            vec![
                json!({ "role": "developer", "content": "rules" }),
                json!({ "role": "user", "content": "hi" }),
                json!({ "role": "assistant", "content": "hello" }),
            ]
        );
    }

    #[test]
    fn responses_input_attaches_images_as_input_image() {
        let mut user = message(ChatRole::User, "what is this?");
        user.images = Some(vec![ChatMessageImage {
            base64: "AAAA".into(),
            file_name: "a.png".into(),
            mime_type: "image/png".into(),
        }]);
        let items = responses_input(&[user]);
        assert_eq!(
            items,
            vec![json!({
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "what is this?" },
                    { "type": "input_image", "image_url": "data:image/png;base64,AAAA" }
                ]
            })]
        );
    }

    #[test]
    fn data_urls_are_not_double_prefixed() {
        let image = ChatMessageImage {
            base64: "data:image/jpeg;base64,BBBB".into(),
            file_name: "b.jpg".into(),
            mime_type: "image/jpeg".into(),
        };
        assert_eq!(image_data_url(&image), "data:image/jpeg;base64,BBBB");
    }

    #[test]
    fn empty_messages_are_dropped_from_the_input() {
        assert!(responses_input(&[message(ChatRole::User, "")]).is_empty());
        assert!(chat_completions_messages(&[message(ChatRole::User, "")]).is_empty());
    }

    #[test]
    fn chat_completions_messages_use_the_image_url_shape() {
        let mut user = message(ChatRole::User, "img");
        user.images = Some(vec![ChatMessageImage {
            base64: "CCCC".into(),
            file_name: "c.png".into(),
            mime_type: "image/png".into(),
        }]);
        assert_eq!(
            chat_completions_messages(&[user]),
            vec![json!({
                "role": "user",
                "content": [
                    { "type": "text", "text": "img" },
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,CCCC" } }
                ]
            })]
        );
    }

    #[test]
    fn tool_definitions_serialize_for_both_apis() {
        let tool = ToolDefinition::new(
            "terminal_run",
            "Run a command",
            json!({ "type": "object", "properties": { "command": { "type": "string" } } }),
            ToolKind::Builtin,
        );
        assert_eq!(
            tool.to_responses_value(),
            json!({
                "type": "function",
                "name": "terminal_run",
                "description": "Run a command",
                "parameters": { "type": "object", "properties": { "command": { "type": "string" } } }
            })
        );
        assert!(tool.to_chat_completions_value()["function"]["name"] == json!("terminal_run"));
    }

    #[test]
    fn web_search_tool_matches_the_prompt_definition() {
        let tool = web_search_tool_definition();
        assert_eq!(tool["name"], json!("web_search"));
        assert_eq!(tool["parameters"]["required"], json!(["query"]));
        assert_eq!(tool["parameters"]["additionalProperties"], json!(false));
    }

    #[test]
    fn web_search_queries_prefer_the_first_query() {
        assert_eq!(
            extract_web_search_query(Some(&json!({ "queries": ["a", "b"] }))),
            "a"
        );
        assert_eq!(
            extract_web_search_query(Some(&json!({ "query": " q " }))),
            " q ",
            "the TS helper returns the raw query"
        );
        assert_eq!(
            extract_web_search_query(Some(&json!({ "pattern": "p" }))),
            "p"
        );
        assert_eq!(
            extract_web_search_query(Some(&json!({ "url": "https://x" }))),
            "https://x"
        );
        assert_eq!(extract_web_search_query(Some(&json!({}))), "");
        assert_eq!(extract_web_search_query(None), "");
    }

    #[test]
    fn sources_are_extracted_and_deduplicated_by_shape() {
        let action = json!({
            "sources": [
                { "title": " A ", "url": "https://a" },
                { "name": "B", "link": "https://b" },
                { "title": "no url" }
            ]
        });
        assert_eq!(
            collect_sources(Some(&action)),
            vec![
                Source {
                    title: "A".into(),
                    url: "https://a".into()
                },
                Source {
                    title: "B".into(),
                    url: "https://b".into()
                },
            ]
        );

        let nested = json!({
            "results": [
                { "results": [{ "title": "C", "href": "https://c" }] },
                { "sources": [{ "title": "D", "url": "https://d" }] }
            ]
        });
        assert_eq!(collect_sources(Some(&nested)).len(), 2);
        assert!(collect_sources(None).is_empty());
    }

    #[test]
    fn tool_results_truncate_at_the_audit_limit() {
        assert_eq!(truncate_tool_result("  ok  "), "ok");
        let long = "x".repeat(MAX_TOOL_RESULT_DISPLAY_LENGTH + 10);
        let truncated = truncate_tool_result(&long);
        assert!(truncated.ends_with("\n… (truncated)"));
        assert_eq!(
            truncated.chars().count(),
            MAX_TOOL_RESULT_DISPLAY_LENGTH + "\n… (truncated)".chars().count()
        );
    }

    #[test]
    fn reasoning_titles_are_parsed_only_when_complete() {
        assert_eq!(parse_reasoning_title("**Plan**"), None);
        assert_eq!(
            parse_reasoning_title("**Plan**\n\nStep 1"),
            Some(("Plan".into(), "Step 1".into()))
        );
        assert_eq!(
            parse_reasoning_title("**Multi word**\n\n"),
            Some(("Multi word".into(), String::new()))
        );
        assert_eq!(parse_reasoning_title("no title"), None);
        assert_eq!(parse_reasoning_title("**bad\ntitle**\n\nbody"), None);
        assert_eq!(parse_reasoning_title("**single*\n\nbody"), None);
    }

    #[test]
    fn opencode_continuation_keeps_messages_and_function_calls() {
        let output = vec![
            json!({ "type": "reasoning", "id": "r1" }),
            json!({ "type": "message", "id": "m1" }),
            json!({ "type": "function_call", "id": "f1", "call_id": "c1" }),
        ];
        assert_eq!(
            sanitize_response_output_for_provider(&output, ChatProviderId::Opencode),
            vec![
                json!({ "type": "message", "id": "m1" }),
                json!({ "type": "function_call", "id": "f1", "call_id": "c1" }),
            ]
        );
        assert_eq!(
            sanitize_response_output_for_provider(&output, ChatProviderId::Openai),
            output
        );
    }

    #[test]
    fn responses_usage_maps_every_counter() {
        let usage = json!({
            "input_tokens": 100,
            "output_tokens": 40,
            "total_tokens": 140,
            "cost": 0.25,
            "input_tokens_details": { "cached_tokens": 60, "cache_creation_tokens": 10 },
            "output_tokens_details": { "reasoning_tokens": 12 },
            "opencode": { "list_cost": 0.3, "allowance": 0.5, "billing_source": "go" }
        });
        assert_eq!(
            responses_usage(Some(&usage)),
            Some(ChatUsage {
                prompt_tokens: Some(100.0),
                cached_prompt_tokens: Some(60.0),
                cache_write_prompt_tokens: Some(10.0),
                completion_tokens: Some(40.0),
                total_tokens: Some(140.0),
                reasoning_tokens: Some(12.0),
                cost: Some(0.25),
                list_cost: Some(0.3),
                allowance: Some(0.5),
                billing_source: Some("go".into()),
            })
        );
        assert_eq!(responses_usage(Some(&json!({}))), None);
        assert_eq!(responses_usage(None), None);
    }

    #[test]
    fn chat_completions_usage_supports_deepseek_cache_counters() {
        let usage = json!({
            "prompt_tokens": 10,
            "completion_tokens": 3,
            "total_tokens": 13,
            "prompt_cache_hit_tokens": 4
        });
        assert_eq!(
            chat_completions_usage(Some(&usage)),
            Some(ChatUsage {
                prompt_tokens: Some(10.0),
                cached_prompt_tokens: Some(4.0),
                completion_tokens: Some(3.0),
                total_tokens: Some(13.0),
                ..ChatUsage::default()
            })
        );
    }

    #[test]
    fn effective_effort_respects_capabilities_and_the_catalog() {
        let models = covenant_core::models::model_options_for_provider(ChatProviderId::Openai);
        let luna = &models[0];
        let resolved = ResolvedModel::new(ChatProviderId::Openai, "gpt-6-luna", Some(luna));
        assert_eq!(
            resolved.effective_effort(Some("medium")).as_deref(),
            Some("medium")
        );
        assert_eq!(resolved.effective_effort(None), None);
        assert_eq!(resolved.effective_temperature(None), None);

        let resolved = ResolvedModel::new(ChatProviderId::Openai, "gpt-4o", None);
        assert_eq!(resolved.effective_effort(Some("high")), None);
        assert_eq!(
            resolved.effective_temperature(None),
            Some(DEFAULT_TEMPERATURE)
        );
        assert!(resolved.supports_temperature());
        assert!(resolved.supports_native_web_search());
    }

    #[tokio::test]
    async fn emitter_coalesces_content_and_flushes_before_other_events() {
        let mut events: Vec<ChatStreamEvent> = Vec::new();
        {
            let mut emitter = EventEmitter::new("s", 60_000, &mut events);
            emitter.send(ChatStreamEvent::content("s", "Hel"));
            emitter.send(ChatStreamEvent::content("s", "lo"));
            emitter.send(ChatStreamEvent::new("s", ChatStreamEventType::Sources));
            emitter.send(ChatStreamEvent::content("s", "tail"));
            emitter.flush();
        }
        assert_eq!(
            events
                .iter()
                .map(|event| (event.event_type, event.delta.clone()))
                .collect::<Vec<_>>(),
            vec![
                (ChatStreamEventType::Content, Some("Hello".to_string())),
                (ChatStreamEventType::Sources, None),
                (ChatStreamEventType::Content, Some("tail".to_string())),
            ]
        );
    }
}
