//! Streaming chat pipeline.
//!
//! Turns OpenAI Responses stream events into [`ChatStreamEvent`]s exactly like
//! `src/main/openai/streaming.ts` (audit §3.9): reasoning title extraction,
//! builtin/MCP tool rows, sources, usage mapping, `stopped` handling and the
//! 5-round tool loop. Tool execution is injected through [`ToolInvoker`];
//! builtin tools run sequentially in call order, MCP calls run with
//! concurrency [`MAX_PARALLEL_MCP_CALLS`].
//!
//! [`DeltaBatcher`] is the 50 ms coalescer. Its state machine is pure and can
//! be tested without sleeping; [`DeltaBatcher::next_deadline`] exposes the
//! tokio instant a host timer should await.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use covenant_core::chat::{ChatStreamEvent, ChatStreamEventType, ChatUsage, Source, ToolStatus};
use covenant_core::models::ChatProviderId;
use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::params::{
    build_responses_body_from_input, endpoint_url, RequestFamily, ResponseParams, ToolDefinition,
    MAX_MCP_TOOL_ROUNDS, MAX_PARALLEL_MCP_CALLS, MAX_TOOL_RESULT_DISPLAY_LENGTH,
    TOOL_RESULT_TRUNCATION_SUFFIX,
};
use crate::sse::{SseDecoder, SseEvent};
use crate::transport::{HttpRequest, HttpTransport};

/// Capacity of the event channel returned by [`start_chat_stream`].
pub const STREAM_CHANNEL_CAPACITY: usize = 256;
/// Coalescing window used by the Electron chat stream (`deltaSender`).
pub const DELTA_FLUSH_INTERVAL_MS: u64 = 50;
/// Fallback title for reasoning blocks without a `**Title**` header.
pub const REASONING_FALLBACK_TITLE: &str = "Thinking...";
/// Message emitted for a failed Responses call.
pub const FAILED_RESPONSE_MESSAGE: &str = "The model failed to complete the response.";
/// Message emitted when a function tool is not registered.
pub const UNAVAILABLE_TOOL_MESSAGE: &str = "Tool unavailable.";
/// Result returned when the model keeps calling tools past the round cap.
pub const TOO_MANY_TOOL_ROUNDS_MESSAGE: &str =
    "The model requested too many tool calls without finishing.";

// ---------------------------------------------------------------------------
// Cancellation
// ---------------------------------------------------------------------------

struct CancelInner {
    cancelled: AtomicBool,
    sender: watch::Sender<bool>,
}

/// Cloneable abort flag. `cancel()` wakes every reader awaiting
/// [`CancelFlag::cancelled`].
#[derive(Clone)]
pub struct CancelFlag {
    inner: Arc<CancelInner>,
}

impl Default for CancelFlag {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelFlag {
    pub fn new() -> Self {
        let (sender, _receiver) = watch::channel(false);
        Self {
            inner: Arc::new(CancelInner {
                cancelled: AtomicBool::new(false),
                sender,
            }),
        }
    }

    pub fn cancel(&self) {
        if !self.inner.cancelled.swap(true, Ordering::SeqCst) {
            let _ = self.inner.sender.send(true);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Resolves once the flag is set. Returns immediately if it already is.
    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let mut receiver = self.inner.sender.subscribe();
        loop {
            if *receiver.borrow_and_update() {
                return;
            }
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Delta batching
// ---------------------------------------------------------------------------

/// Coalesces `content` and `reasoning-delta` events.
///
/// The first pending delta sets a deadline (`now + 50 ms`); any non-delta event
/// flushes the buffers first so the consumer observes the unbatched order.
/// Content is always forwarded before reasoning entries, in first-seen order.
#[derive(Debug)]
pub struct DeltaBatcher {
    stream_id: String,
    interval: Duration,
    pending_content: String,
    pending_reasoning: Vec<(String, String)>,
    deadline: Option<tokio::time::Instant>,
}

impl DeltaBatcher {
    pub fn new(stream_id: impl Into<String>) -> Self {
        Self::with_interval(stream_id, Duration::from_millis(DELTA_FLUSH_INTERVAL_MS))
    }

    pub fn with_interval(stream_id: impl Into<String>, interval: Duration) -> Self {
        Self {
            stream_id: stream_id.into(),
            interval,
            pending_content: String::new(),
            pending_reasoning: Vec::new(),
            deadline: None,
        }
    }

    pub fn stream_id(&self) -> &str {
        &self.stream_id
    }

    pub fn flush_interval(&self) -> Duration {
        self.interval
    }

    pub fn has_pending(&self) -> bool {
        !self.pending_content.is_empty() || !self.pending_reasoning.is_empty()
    }

    /// Instant at which the host timer should call [`Self::flush`].
    pub fn next_deadline(&self) -> Option<tokio::time::Instant> {
        self.deadline
    }

    pub fn is_due(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| tokio::time::Instant::now() >= deadline)
    }

    fn schedule(&mut self) {
        if self.deadline.is_none() {
            self.deadline = Some(tokio::time::Instant::now() + self.interval);
        }
    }

    /// Buffers deltas and immediately forwards everything else (after flushing
    /// pending deltas).
    pub fn push(&mut self, event: ChatStreamEvent) -> Vec<ChatStreamEvent> {
        match event.event_type {
            ChatStreamEventType::Content => {
                if let Some(delta) = event.delta.as_deref() {
                    self.pending_content.push_str(delta);
                    self.schedule();
                    return Vec::new();
                }
            }
            ChatStreamEventType::ReasoningDelta => {
                if let (Some(item_id), Some(delta)) =
                    (event.item_id.as_deref(), event.delta.as_deref())
                {
                    match self
                        .pending_reasoning
                        .iter_mut()
                        .find(|(pending_id, _)| pending_id == item_id)
                    {
                        Some((_, pending)) => pending.push_str(delta),
                        None => self
                            .pending_reasoning
                            .push((item_id.to_string(), delta.to_string())),
                    }
                    self.schedule();
                    return Vec::new();
                }
            }
            _ => {}
        }

        let mut events = self.flush();
        events.push(event);
        events
    }

    /// Forwards buffered deltas now and clears the timer.
    pub fn flush(&mut self) -> Vec<ChatStreamEvent> {
        self.deadline = None;
        let mut events = Vec::new();

        if !self.pending_content.is_empty() {
            let delta = std::mem::take(&mut self.pending_content);
            events.push(ChatStreamEvent::content(self.stream_id.clone(), delta));
        }
        if !self.pending_reasoning.is_empty() {
            for (item_id, delta) in std::mem::take(&mut self.pending_reasoning) {
                events.push(ChatStreamEvent::reasoning_delta(
                    self.stream_id.clone(),
                    item_id,
                    delta,
                ));
            }
        }
        events
    }
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// A registered builtin tool (terminal, web search, generative UI, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinTool {
    pub name: String,
    pub tool_type: String,
}

impl BuiltinTool {
    pub fn new(name: impl Into<String>, tool_type: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            tool_type: tool_type.into(),
        }
    }
}

/// A qualified MCP tool exposed to the model as `mcp_<server>_<tool>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolEntry {
    pub qualified_name: String,
    pub tool_name: String,
    pub server_name: String,
    pub server_id: String,
}

impl McpToolEntry {
    pub fn new(
        qualified_name: impl Into<String>,
        tool_name: impl Into<String>,
        server_name: impl Into<String>,
        server_id: impl Into<String>,
    ) -> Self {
        Self {
            qualified_name: qualified_name.into(),
            tool_name: tool_name.into(),
            server_name: server_name.into(),
            server_id: server_id.into(),
        }
    }
}

/// Everything the mapper needs to label a `function_call` row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolCatalog {
    pub builtins: Vec<BuiltinTool>,
    pub mcp: Vec<McpToolEntry>,
}

impl ToolCatalog {
    pub fn new(builtins: Vec<BuiltinTool>, mcp: Vec<McpToolEntry>) -> Self {
        Self { builtins, mcp }
    }

    pub fn builtin(&self, name: &str) -> Option<&BuiltinTool> {
        self.builtins.iter().find(|tool| tool.name == name)
    }

    pub fn mcp(&self, name: &str) -> Option<&McpToolEntry> {
        self.mcp.iter().find(|tool| tool.qualified_name == name)
    }

    pub fn is_builtin(&self, name: &str) -> bool {
        self.builtin(name).is_some()
    }
}

/// Result of executing one tool call. `part` carries a generative-UI surface
/// that must be published before the tool row.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolInvocation {
    pub content: String,
    pub is_error: bool,
    pub query: Option<String>,
    pub sources: Vec<Source>,
    pub part: Option<Value>,
}

impl ToolInvocation {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            ..Self::default()
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            ..Self::default()
        }
    }
}

/// Tool execution failure, surfaced as `Error: <message>` to the model.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ToolError(pub String);

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Executes one builtin/MCP tool call. The app injects terminal, MCP and UI
/// implementations; tests inject fakes.
#[async_trait]
pub trait ToolInvoker: Send + Sync {
    async fn invoke(&self, name: &str, arguments: &str) -> Result<ToolInvocation, ToolError>;
}

/// Invoker used when no tools are registered: every call fails.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoToolInvoker;

#[async_trait]
impl ToolInvoker for NoToolInvoker {
    async fn invoke(&self, name: &str, _arguments: &str) -> Result<ToolInvocation, ToolError> {
        Err(ToolError::new(format!("Tool {name} is unavailable.")))
    }
}

// ---------------------------------------------------------------------------
// Response output helpers
// ---------------------------------------------------------------------------

/// One `function_call` item from a completed response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionCall {
    pub item_id: String,
    pub call_id: String,
    pub name: String,
    pub arguments: String,
}

/// `output.filter(item => item.type === 'function_call' && item.call_id)`.
pub fn extract_function_calls(output: &[Value]) -> Vec<FunctionCall> {
    output
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("function_call"))
        .filter_map(|item| {
            let call_id = item.get("call_id").and_then(Value::as_str)?;
            Some(FunctionCall {
                item_id: item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                call_id: call_id.to_string(),
                name: item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                arguments: item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
        })
        .collect()
}

/// Strips `parsed_arguments` and nested `parsed` fields; OpenCode keeps only the
/// items its gateway can round-trip (`message` + `function_call`).
pub fn sanitize_response_output(output: &[Value], provider: ChatProviderId) -> Vec<Value> {
    let mut sanitized: Vec<Value> = output
        .iter()
        .filter_map(|item| {
            let object = item.as_object()?;
            let mut cleaned = object.clone();
            cleaned.remove("parsed_arguments");

            if cleaned.get("type").and_then(Value::as_str) == Some("message") {
                if let Some(Value::Array(parts)) = cleaned.get("content").cloned() {
                    let parts = parts
                        .into_iter()
                        .map(|part| match part {
                            Value::Object(mut object) => {
                                object.remove("parsed");
                                Value::Object(object)
                            }
                            other => other,
                        })
                        .collect();
                    cleaned.insert("content".to_string(), Value::Array(parts));
                }
            }
            Some(Value::Object(cleaned))
        })
        .collect();

    if provider == ChatProviderId::Opencode {
        sanitized.retain(|item| {
            matches!(
                item.get("type").and_then(Value::as_str),
                Some("message") | Some("function_call")
            )
        });
    }
    sanitized
}

/// `${trimmed content}` or its first 1 200 characters plus an ellipsis marker.
pub fn truncate_tool_result(content: &str) -> String {
    let trimmed = content.trim();
    if trimmed.chars().count() <= MAX_TOOL_RESULT_DISPLAY_LENGTH {
        return trimmed.to_string();
    }
    let prefix: String = trimmed
        .chars()
        .take(MAX_TOOL_RESULT_DISPLAY_LENGTH)
        .collect();
    format!("{prefix}{TOOL_RESULT_TRUNCATION_SUFFIX}")
}

/// `extractWebSearchQuery`: the first query, then `query`, `pattern`, `url`.
pub fn extract_web_search_query(action: Option<&Value>) -> String {
    let Some(action) = action else {
        return String::new();
    };
    if let Some(Value::Array(queries)) = action.get("queries") {
        if let Some(first) = queries.first() {
            let text = scalar_text(first);
            if !text.is_empty() {
                return text;
            }
        }
    }
    for key in ["query", "pattern", "url"] {
        if let Some(value) = action.get(key).and_then(Value::as_str) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(boolean) => boolean.to_string(),
        _ => String::new(),
    }
}

/// Collects citations from a `web_search_call` action, accepting both the
/// `sources[]` shape and the nested `results[].results[]` shape.
pub fn extract_web_search_sources(action: Option<&Value>) -> Vec<Source> {
    let Some(action) = action else {
        return Vec::new();
    };

    let mut raw: Vec<&Value> = Vec::new();
    if let Some(Value::Array(sources)) = action.get("sources") {
        raw.extend(sources);
    } else if let Some(Value::Array(results)) = action.get("results") {
        for entry in results {
            if let Some(Value::Array(nested)) = entry.get("results") {
                raw.extend(nested);
            } else if let Some(Value::Array(nested)) = entry.get("sources") {
                raw.extend(nested);
            }
        }
    }

    raw.into_iter()
        .filter_map(|source| {
            let title = source
                .get("title")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .or_else(|| {
                    source
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                })
                .unwrap_or_default();
            let url = ["url", "link", "href"]
                .iter()
                .find_map(|key| source.get(*key).and_then(Value::as_str))
                .unwrap_or_default();
            if url.is_empty() {
                return None;
            }
            Some(Source {
                title: title.to_string(),
                url: url.to_string(),
            })
        })
        .collect()
}

/// Splits `**Title**\n\nbody` out of a reasoning buffer.
///
/// Equivalent to `/^\*\*([^*\n]+)\*\*\n\n([\s\S]*)$/`: the title cannot contain
/// `*` or a newline, and the two newlines are mandatory.
pub fn split_reasoning_title(buffer: &str) -> Option<(&str, &str)> {
    let rest = buffer.strip_prefix("**")?;
    let end = rest.find("**")?;
    let title = &rest[..end];
    if title.is_empty() || title.contains('*') || title.contains('\n') {
        return None;
    }
    let body = rest[end + 2..].strip_prefix("\n\n")?;
    Some((title, body))
}

fn nested<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    (!current.is_null()).then_some(current)
}

fn nested_number(value: &Value, path: &[&str]) -> Option<f64> {
    nested(value, path)
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

fn number_or_else(value: &Value, first: &[&str], alternatives: &[&[&str]]) -> Option<f64> {
    nested_number(value, first).or_else(|| {
        alternatives
            .iter()
            .find_map(|path| nested_number(value, path))
    })
}

/// Maps a Responses `usage` object (including OpenCode's `opencode` block).
pub fn map_stream_usage(usage: &Value) -> Option<ChatUsage> {
    let mapped = ChatUsage {
        prompt_tokens: nested_number(usage, &["input_tokens"]),
        cached_prompt_tokens: nested_number(usage, &["input_tokens_details", "cached_tokens"]),
        cache_write_prompt_tokens: number_or_else(
            usage,
            &["input_tokens_details", "cache_creation_tokens"],
            &[&["cache_creation_input_tokens"], &["cache_write_tokens"]],
        ),
        completion_tokens: nested_number(usage, &["output_tokens"]),
        total_tokens: nested_number(usage, &["total_tokens"]),
        reasoning_tokens: nested_number(usage, &["output_tokens_details", "reasoning_tokens"]),
        cost: nested_number(usage, &["cost"]),
        list_cost: nested_number(usage, &["opencode", "list_cost"]),
        allowance: nested_number(usage, &["opencode", "allowance"]),
        billing_source: usage
            .get("opencode")
            .and_then(|opencode| opencode.get("billing_source"))
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    if mapped.is_empty() {
        None
    } else {
        Some(mapped)
    }
}

// ---------------------------------------------------------------------------
// Event mapper
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct FunctionMeta {
    name: String,
    builtin: bool,
}

/// Pure state machine mapping Responses stream events to chat events. The
/// async pipeline owns transport/tool execution; keeping the mapping pure makes
/// every branch testable without I/O.
#[derive(Debug)]
pub struct StreamMapper {
    stream_id: String,
    model: String,
    catalog: ToolCatalog,
    web_search_provider_label: Option<String>,
    reasoning_buffers: HashMap<String, String>,
    reasoning_titles: HashMap<String, String>,
    reasoning_title_parsed: HashSet<String>,
    function_args: HashMap<String, String>,
    function_meta: HashMap<String, FunctionMeta>,
    usage: Option<ChatUsage>,
    final_output: Vec<Value>,
    accumulated_output: Vec<Value>,
    failed: bool,
    incomplete: bool,
    finished: bool,
}

impl StreamMapper {
    pub fn new(
        stream_id: impl Into<String>,
        model: impl Into<String>,
        catalog: ToolCatalog,
        web_search_provider_label: Option<String>,
    ) -> Self {
        Self {
            stream_id: stream_id.into(),
            model: model.into(),
            catalog,
            web_search_provider_label,
            reasoning_buffers: HashMap::new(),
            reasoning_titles: HashMap::new(),
            reasoning_title_parsed: HashSet::new(),
            function_args: HashMap::new(),
            function_meta: HashMap::new(),
            usage: None,
            final_output: Vec::new(),
            accumulated_output: Vec::new(),
            failed: false,
            incomplete: false,
            finished: false,
        }
    }

    pub fn usage(&self) -> Option<&ChatUsage> {
        self.usage.as_ref()
    }

    pub fn is_failed(&self) -> bool {
        self.failed
    }

    pub fn is_incomplete(&self) -> bool {
        self.incomplete
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Prefers the completed response's output; falls back to the items seen in
    /// `response.output_item.done` when a gateway omits it.
    pub fn take_final_output(&mut self) -> Vec<Value> {
        if !self.final_output.is_empty() {
            std::mem::take(&mut self.final_output)
        } else {
            std::mem::take(&mut self.accumulated_output)
        }
    }

    fn event(&self, event_type: ChatStreamEventType) -> ChatStreamEvent {
        ChatStreamEvent::new(self.stream_id.clone(), event_type)
    }

    /// Handles one parsed SSE payload.
    pub fn handle(&mut self, event: &Value) -> Vec<ChatStreamEvent> {
        let event_type = match event.get("type").and_then(Value::as_str) {
            Some(event_type) => event_type,
            None => return Vec::new(),
        };

        match event_type {
            "response.output_item.added" => self.on_output_item_added(event),
            "response.function_call_arguments.delta" => {
                if let (Some(item_id), Some(delta)) = (
                    event.get("item_id").and_then(Value::as_str),
                    event.get("delta").and_then(Value::as_str),
                ) {
                    self.function_args
                        .entry(item_id.to_string())
                        .or_default()
                        .push_str(delta);
                }
                Vec::new()
            }
            "response.function_call_arguments.done" => self.on_function_arguments_done(event),
            "response.reasoning_summary_text.delta" => self.on_reasoning_summary_delta(event),
            "response.reasoning_text.delta" => self.on_reasoning_text_delta(event),
            "response.output_item.done" => self.on_output_item_done(event),
            "response.failed" => {
                let message = event
                    .get("response")
                    .and_then(|response| response.get("error"))
                    .and_then(|error| error.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| FAILED_RESPONSE_MESSAGE.to_string());
                let mut chat_event = self.event(ChatStreamEventType::Error);
                chat_event.error = Some(message);
                self.failed = true;
                self.finished = true;
                vec![chat_event]
            }
            "response.incomplete" => {
                let mut chat_event = self.event(ChatStreamEventType::Done);
                chat_event.usage = self.usage.clone();
                chat_event.model = Some(self.model.clone());
                chat_event.stopped = Some(true);
                self.incomplete = true;
                self.finished = true;
                vec![chat_event]
            }
            "response.output_text.delta" => {
                let delta = event
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if delta.is_empty() {
                    return Vec::new();
                }
                let mut chat_event = self.event(ChatStreamEventType::Content);
                chat_event.delta = Some(delta.to_string());
                vec![chat_event]
            }
            "response.completed" => {
                let response = event.get("response").unwrap_or(event);
                if let Some(usage) = response.get("usage") {
                    self.usage = map_stream_usage(usage);
                }
                if let Some(Value::Array(output)) = response.get("output") {
                    if !output.is_empty() {
                        self.final_output = output.clone();
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn on_output_item_added(&mut self, event: &Value) -> Vec<ChatStreamEvent> {
        let item = match event.get("item") {
            Some(item) => item,
            None => return Vec::new(),
        };
        match item.get("type").and_then(Value::as_str) {
            Some("reasoning") => {
                let Some(item_id) = item.get("id").and_then(Value::as_str) else {
                    return Vec::new();
                };
                self.reasoning_buffers
                    .insert(item_id.to_string(), String::new());
                let mut chat_event = self.event(ChatStreamEventType::ReasoningStart);
                chat_event.item_id = Some(item_id.to_string());
                vec![chat_event]
            }
            Some("web_search_call") => {
                let action = item.get("action");
                let mut chat_event = self.event(ChatStreamEventType::ToolStart);
                chat_event.item_id = item.get("id").and_then(Value::as_str).map(str::to_string);
                chat_event.tool_type = Some("web_search".into());
                chat_event.tool_name = Some("Web Search".into());
                chat_event.provider = self.web_search_provider_label.clone();
                chat_event.action_type = Some(
                    action
                        .and_then(|action| action.get("type"))
                        .and_then(Value::as_str)
                        .unwrap_or("search")
                        .to_string(),
                );
                chat_event.query = Some(extract_web_search_query(action));
                vec![chat_event]
            }
            Some("function_call") => {
                let Some(item_id) = item.get("id").and_then(Value::as_str) else {
                    return Vec::new();
                };
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let builtin = self.catalog.builtin(&name).cloned();
                let mcp = self.catalog.mcp(&name).cloned();
                self.function_args
                    .insert(item_id.to_string(), String::new());
                self.function_meta.insert(
                    item_id.to_string(),
                    FunctionMeta {
                        name: name.clone(),
                        builtin: builtin.is_some(),
                    },
                );

                let mut chat_event = self.event(ChatStreamEventType::ToolStart);
                chat_event.item_id = Some(item_id.to_string());
                chat_event.tool_type = Some(
                    builtin
                        .as_ref()
                        .map(|tool| tool.tool_type.clone())
                        .unwrap_or_else(|| "mcp".to_string()),
                );
                chat_event.tool_name = Some(match &mcp {
                    Some(entry) => format!("{} › {}", entry.server_name, entry.tool_name),
                    None => name.clone(),
                });
                chat_event.provider = builtin
                    .as_ref()
                    .filter(|tool| tool.tool_type == "web_search")
                    .and_then(|_| self.web_search_provider_label.clone());
                chat_event.server_name = mcp.as_ref().map(|entry| entry.server_name.clone());
                chat_event.server_id = mcp.as_ref().map(|entry| entry.server_id.clone());
                chat_event.query = if builtin.is_some() { None } else { Some(name) };
                chat_event.action_type = Some("call".into());
                vec![chat_event]
            }
            _ => Vec::new(),
        }
    }

    fn on_function_arguments_done(&mut self, event: &Value) -> Vec<ChatStreamEvent> {
        let Some(item_id) = event.get("item_id").and_then(Value::as_str) else {
            return Vec::new();
        };
        let arguments = event
            .get("arguments")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| self.function_args.get(item_id).cloned())
            .unwrap_or_default();
        let Some(meta) = self.function_meta.get(item_id).cloned() else {
            return Vec::new();
        };
        self.function_args
            .insert(item_id.to_string(), arguments.clone());

        let mut query = meta.name.clone();
        if meta.builtin {
            if let Ok(parsed) = serde_json::from_str::<Value>(&arguments) {
                if let Some(command) = parsed.get("command").and_then(Value::as_str) {
                    if !command.trim().is_empty() {
                        query = command.trim().to_string();
                    }
                } else if let Some(value) = parsed.get("query").and_then(Value::as_str) {
                    if !value.trim().is_empty() {
                        query = value.trim().to_string();
                    }
                }
            }
        }

        let mut chat_event = self.event(ChatStreamEventType::ToolQuery);
        chat_event.item_id = Some(item_id.to_string());
        chat_event.query = Some(query);
        vec![chat_event]
    }

    fn on_reasoning_summary_delta(&mut self, event: &Value) -> Vec<ChatStreamEvent> {
        let (Some(item_id), Some(delta)) = (
            event.get("item_id").and_then(Value::as_str),
            event.get("delta").and_then(Value::as_str),
        ) else {
            return Vec::new();
        };
        if delta.is_empty() {
            return Vec::new();
        }
        if self.reasoning_title_parsed.contains(item_id) {
            let mut chat_event = self.event(ChatStreamEventType::ReasoningDelta);
            chat_event.item_id = Some(item_id.to_string());
            chat_event.delta = Some(delta.to_string());
            return vec![chat_event];
        }

        let buffer = self
            .reasoning_buffers
            .entry(item_id.to_string())
            .or_default();
        buffer.push_str(delta);
        if buffer.len() >= 2 && !buffer.starts_with("**") {
            return Vec::new();
        }
        let Some((title, body)) = split_reasoning_title(buffer) else {
            return Vec::new();
        };
        let title = title.to_string();
        let body = body.to_string();
        self.reasoning_title_parsed.insert(item_id.to_string());
        self.reasoning_titles
            .insert(item_id.to_string(), title.clone());
        // Stop growing the buffer once the title is out.
        self.reasoning_buffers.remove(item_id);

        let mut events = Vec::new();
        let mut title_event = self.event(ChatStreamEventType::ReasoningTitle);
        title_event.item_id = Some(item_id.to_string());
        title_event.title = Some(title);
        events.push(title_event);
        if !body.is_empty() {
            let mut delta_event = self.event(ChatStreamEventType::ReasoningDelta);
            delta_event.item_id = Some(item_id.to_string());
            delta_event.delta = Some(body);
            events.push(delta_event);
        }
        events
    }

    fn on_reasoning_text_delta(&mut self, event: &Value) -> Vec<ChatStreamEvent> {
        let (Some(item_id), Some(delta)) = (
            event.get("item_id").and_then(Value::as_str),
            event.get("delta").and_then(Value::as_str),
        ) else {
            return Vec::new();
        };
        if delta.is_empty() {
            return Vec::new();
        }
        let mut events = Vec::new();
        if self.reasoning_title_parsed.insert(item_id.to_string()) {
            self.reasoning_titles
                .insert(item_id.to_string(), REASONING_FALLBACK_TITLE.to_string());
            let mut title_event = self.event(ChatStreamEventType::ReasoningTitle);
            title_event.item_id = Some(item_id.to_string());
            title_event.title = Some(REASONING_FALLBACK_TITLE.to_string());
            events.push(title_event);
        }
        let mut delta_event = self.event(ChatStreamEventType::ReasoningDelta);
        delta_event.item_id = Some(item_id.to_string());
        delta_event.delta = Some(delta.to_string());
        events.push(delta_event);
        events
    }

    fn on_output_item_done(&mut self, event: &Value) -> Vec<ChatStreamEvent> {
        let Some(item) = event.get("item") else {
            return Vec::new();
        };
        let item_type = item.get("type").and_then(Value::as_str);
        if item_type == Some("function_call") {
            if let Some(item_id) = item.get("id").and_then(Value::as_str) {
                if let Some(arguments) = item.get("arguments").and_then(Value::as_str) {
                    self.function_args
                        .insert(item_id.to_string(), arguments.to_string());
                }
            }
        }
        if item.is_object() {
            self.accumulated_output.push(item.clone());
        }

        match item_type {
            Some("reasoning") => self.on_reasoning_item_done(item),
            Some("web_search_call") => self.on_web_search_done(item),
            _ => Vec::new(),
        }
    }

    fn on_reasoning_item_done(&mut self, item: &Value) -> Vec<ChatStreamEvent> {
        let Some(item_id) = item.get("id").and_then(Value::as_str) else {
            return Vec::new();
        };
        let mut events = Vec::new();

        if !self.reasoning_title_parsed.contains(item_id) {
            let buffer = self.reasoning_buffers.remove(item_id).unwrap_or_default();
            let matched = split_reasoning_title(&buffer)
                .map(|(title, body)| (title.to_string(), body.to_string()));
            let title = matched
                .as_ref()
                .map(|(title, _)| title.clone())
                .unwrap_or_else(|| REASONING_FALLBACK_TITLE.to_string());
            self.reasoning_title_parsed.insert(item_id.to_string());
            self.reasoning_titles
                .insert(item_id.to_string(), title.clone());

            let mut title_event = self.event(ChatStreamEventType::ReasoningTitle);
            title_event.item_id = Some(item_id.to_string());
            title_event.title = Some(title);
            events.push(title_event);

            match matched {
                Some((_, body)) if !body.is_empty() => {
                    let mut delta_event = self.event(ChatStreamEventType::ReasoningDelta);
                    delta_event.item_id = Some(item_id.to_string());
                    delta_event.delta = Some(body);
                    events.push(delta_event);
                }
                None if !buffer.is_empty() => {
                    let mut delta_event = self.event(ChatStreamEventType::ReasoningDelta);
                    delta_event.item_id = Some(item_id.to_string());
                    delta_event.delta = Some(buffer);
                    events.push(delta_event);
                }
                _ => {}
            }
        }

        let mut end_event = self.event(ChatStreamEventType::ReasoningEnd);
        end_event.item_id = Some(item_id.to_string());
        end_event.title = Some(
            self.reasoning_titles
                .get(item_id)
                .cloned()
                .unwrap_or_else(|| REASONING_FALLBACK_TITLE.to_string()),
        );
        events.push(end_event);
        events
    }

    fn on_web_search_done(&mut self, item: &Value) -> Vec<ChatStreamEvent> {
        let action = item.get("action");
        let query = extract_web_search_query(action);
        let mut events = Vec::new();

        let mut query_event = self.event(ChatStreamEventType::ToolQuery);
        query_event.item_id = item.get("id").and_then(Value::as_str).map(str::to_string);
        query_event.query = Some(query.clone());
        events.push(query_event);

        let sources = extract_web_search_sources(action);
        if !sources.is_empty() {
            let mut sources_event = self.event(ChatStreamEventType::Sources);
            sources_event.item_id = item.get("id").and_then(Value::as_str).map(str::to_string);
            sources_event.sources = Some(sources);
            sources_event.query = Some(query);
            events.push(sources_event);
        }
        events
    }

    /// `tool-result { status: running }` emitted for every call before execution.
    pub fn running_event(&self, call: &FunctionCall) -> ChatStreamEvent {
        let builtin = self.catalog.builtin(&call.name);
        let mcp = self.catalog.mcp(&call.name);
        let mut chat_event = self.event(ChatStreamEventType::ToolResult);
        chat_event.item_id = (!call.item_id.is_empty()).then(|| call.item_id.clone());
        chat_event.tool_type = Some(
            builtin
                .map(|tool| tool.tool_type.clone())
                .unwrap_or_else(|| "mcp".to_string()),
        );
        chat_event.tool_name = Some(call.name.clone());
        chat_event.server_name = mcp.map(|entry| entry.server_name.clone());
        chat_event.status = Some(ToolStatus::Running);
        chat_event
    }

    /// Whether any call in the round is a builtin (forces sequential execution).
    pub fn round_has_builtin(&self, calls: &[FunctionCall]) -> bool {
        calls
            .iter()
            .any(|call| self.catalog.builtin(&call.name).is_some())
    }
}

// ---------------------------------------------------------------------------
// Streaming pipeline
// ---------------------------------------------------------------------------

/// Everything the streaming loop needs for one conversation turn.
#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub stream_id: String,
    pub provider: ChatProviderId,
    pub model: String,
    pub base_url: String,
    pub headers: Vec<(String, String)>,
    pub params: ResponseParams,
    pub tools: Vec<ToolDefinition>,
    pub catalog: ToolCatalog,
    pub web_search_provider_label: Option<String>,
    pub max_output_tokens: Option<u64>,
    pub parallel_tool_calls: Option<bool>,
    pub truncation: Option<String>,
    pub request_timeout_ms: Option<u64>,
}

async fn dispatch(
    tx: &mpsc::Sender<ChatStreamEvent>,
    batcher: &mut DeltaBatcher,
    events: impl IntoIterator<Item = ChatStreamEvent>,
) -> bool {
    for event in events {
        for outgoing in batcher.push(event) {
            if tx.send(outgoing).await.is_err() {
                return false;
            }
        }
    }
    true
}

async fn flush(tx: &mpsc::Sender<ChatStreamEvent>, batcher: &mut DeltaBatcher) -> bool {
    for event in batcher.flush() {
        if tx.send(event).await.is_err() {
            return false;
        }
    }
    true
}

async fn emit_done(
    tx: &mpsc::Sender<ChatStreamEvent>,
    batcher: &mut DeltaBatcher,
    config: &StreamConfig,
    usage: Option<ChatUsage>,
    stopped: bool,
) -> bool {
    let mut done = ChatStreamEvent::new(config.stream_id.clone(), ChatStreamEventType::Done);
    done.usage = usage;
    done.model = Some(config.model.clone());
    if stopped {
        done.stopped = Some(true);
    }
    dispatch(tx, batcher, [done]).await
}

async fn emit_error(
    tx: &mpsc::Sender<ChatStreamEvent>,
    batcher: &mut DeltaBatcher,
    config: &StreamConfig,
    message: impl Into<String>,
) -> bool {
    let mut event = ChatStreamEvent::new(config.stream_id.clone(), ChatStreamEventType::Error);
    event.error = Some(message.into());
    dispatch(tx, batcher, [event]).await
}

fn sse_payload(event: &SseEvent) -> Option<Value> {
    let parsed: Value = serde_json::from_str(&event.data).ok()?;
    let mut parsed = parsed;
    if let (Some(name), Some(object)) = (event.event.as_deref(), parsed.as_object_mut()) {
        if !object.contains_key("type") {
            object.insert("type".to_string(), Value::String(name.to_string()));
        }
    }
    Some(parsed)
}

async fn read_error_body(stream: &mut crate::transport::HttpResponseStream) -> String {
    const LIMIT: usize = 2_000;
    let mut bytes = Vec::new();
    while let Some(Ok(chunk)) = stream.body.next().await {
        bytes.extend_from_slice(&chunk);
        if bytes.len() >= LIMIT {
            break;
        }
    }
    String::from_utf8_lossy(&bytes)
        .trim()
        .chars()
        .take(LIMIT)
        .collect()
}

#[derive(Debug, Clone)]
struct CallPlan {
    call: FunctionCall,
    tool_type: String,
    server_name: Option<String>,
    invocable: bool,
}

async fn invoke_plan(
    invoker: &dyn ToolInvoker,
    plan: &CallPlan,
) -> Option<Result<ToolInvocation, ToolError>> {
    if !plan.invocable {
        return None;
    }
    Some(invoker.invoke(&plan.call.name, &plan.call.arguments).await)
}

async fn emit_tool_outcome(
    tx: &mpsc::Sender<ChatStreamEvent>,
    batcher: &mut DeltaBatcher,
    config: &StreamConfig,
    plan: &CallPlan,
    outcome: Option<Result<ToolInvocation, ToolError>>,
) -> (bool, String) {
    let mut result =
        ChatStreamEvent::new(config.stream_id.clone(), ChatStreamEventType::ToolResult);
    result.item_id = (!plan.call.item_id.is_empty()).then(|| plan.call.item_id.clone());
    result.tool_type = Some(plan.tool_type.clone());
    result.tool_name = Some(plan.call.name.clone());
    result.server_name = plan.server_name.clone();

    let output = match outcome {
        None => {
            result.status = Some(ToolStatus::Error);
            result.content = Some(UNAVAILABLE_TOOL_MESSAGE.to_string());
            let sent = dispatch(tx, batcher, [result]).await;
            (sent, format!("Tool {} is unavailable.", plan.call.name))
        }
        Some(Ok(invocation)) => {
            if let Some(part) = invocation.part.clone() {
                let mut surface =
                    ChatStreamEvent::new(config.stream_id.clone(), ChatStreamEventType::UiSurface);
                surface.part = Some(part);
                if !dispatch(tx, batcher, [surface]).await {
                    return (false, invocation.content);
                }
            }
            result.status = Some(if invocation.is_error {
                ToolStatus::Error
            } else {
                ToolStatus::Done
            });
            result.content = Some(truncate_tool_result(&invocation.content));
            let mut sent = dispatch(tx, batcher, [result]).await;

            if let Some(query) = invocation.query.clone() {
                let mut query_event =
                    ChatStreamEvent::new(config.stream_id.clone(), ChatStreamEventType::ToolQuery);
                query_event.item_id =
                    (!plan.call.item_id.is_empty()).then(|| plan.call.item_id.clone());
                query_event.query = Some(query);
                sent = sent && dispatch(tx, batcher, [query_event]).await;
            }
            if !invocation.sources.is_empty() {
                let mut sources_event =
                    ChatStreamEvent::new(config.stream_id.clone(), ChatStreamEventType::Sources);
                sources_event.item_id =
                    (!plan.call.item_id.is_empty()).then(|| plan.call.item_id.clone());
                sources_event.query = invocation.query.clone();
                sources_event.sources = Some(invocation.sources);
                sent = sent && dispatch(tx, batcher, [sources_event]).await;
            }
            (sent, invocation.content)
        }
        Some(Err(error)) => {
            let message = error.to_string();
            result.status = Some(ToolStatus::Error);
            result.content = Some(message.clone());
            let sent = dispatch(tx, batcher, [result]).await;
            (sent, format!("Error: {message}"))
        }
    };
    (output.0, output.1)
}

fn build_call_plans(calls: &[FunctionCall], catalog: &ToolCatalog) -> Vec<CallPlan> {
    calls
        .iter()
        .map(|call| {
            let builtin = catalog.builtin(&call.name);
            let mcp = catalog.mcp(&call.name);
            CallPlan {
                call: call.clone(),
                tool_type: builtin
                    .map(|tool| tool.tool_type.clone())
                    .unwrap_or_else(|| "mcp".to_string()),
                server_name: mcp.map(|entry| entry.server_name.clone()),
                invocable: builtin.is_some() || mcp.is_some(),
            }
        })
        .collect()
}

/// Runs the full streamed turn, sending every event to `tx`.
pub async fn run_streaming_chat(
    transport: &dyn HttpTransport,
    config: &StreamConfig,
    initial_input: Vec<Value>,
    invoker: &dyn ToolInvoker,
    cancel: &CancelFlag,
    tx: &mpsc::Sender<ChatStreamEvent>,
) {
    let mut batcher = DeltaBatcher::new(config.stream_id.clone());
    let mut current_input = initial_input;
    let endpoint = endpoint_url(&config.base_url, RequestFamily::Responses);

    for _round in 0..=MAX_MCP_TOOL_ROUNDS {
        if cancel.is_cancelled() {
            let _ = emit_done(tx, &mut batcher, config, None, true).await;
            let _ = flush(tx, &mut batcher).await;
            return;
        }

        let body = build_responses_body_from_input(
            &config.model,
            &current_input,
            &config.params,
            &config.tools,
            true,
            config.max_output_tokens,
            config.parallel_tool_calls,
            config.truncation.as_deref(),
        );
        let request = HttpRequest::post_json(endpoint.clone(), &body)
            .with_headers(config.headers.clone())
            .with_timeout_ms(config.request_timeout_ms);

        let mut stream = match transport.send_stream(request).await {
            Ok(stream) => stream,
            Err(error) => {
                if cancel.is_cancelled() {
                    let _ = emit_done(tx, &mut batcher, config, None, true).await;
                } else {
                    let _ = emit_error(
                        tx,
                        &mut batcher,
                        config,
                        format!("Unable to fetch AI response: {error}"),
                    )
                    .await;
                }
                let _ = flush(tx, &mut batcher).await;
                return;
            }
        };

        if !stream.is_success() {
            let status = stream.status;
            let detail = read_error_body(&mut stream).await;
            let message = if detail.is_empty() {
                format!("The model returned HTTP {status}.")
            } else {
                format!("The model returned HTTP {status}: {detail}")
            };
            let _ = emit_error(tx, &mut batcher, config, message).await;
            let _ = flush(tx, &mut batcher).await;
            return;
        }

        let mut decoder = SseDecoder::new();
        let mut mapper = StreamMapper::new(
            config.stream_id.clone(),
            config.model.clone(),
            config.catalog.clone(),
            config.web_search_provider_label.clone(),
        );
        let mut aborted = false;
        let mut stream_ended = false;

        while !stream_ended {
            if cancel.is_cancelled() {
                aborted = true;
                break;
            }
            let next_item = tokio::select! {
                _ = cancel.cancelled() => {
                    aborted = true;
                    break;
                }
                item = stream.body.next() => item,
            };

            match next_item {
                None => break,
                Some(Err(error)) => {
                    if !cancel.is_cancelled() {
                        let _ = emit_error(
                            tx,
                            &mut batcher,
                            config,
                            format!("Unable to fetch AI response: {error}"),
                        )
                        .await;
                    }
                    let _ = flush(tx, &mut batcher).await;
                    return;
                }
                Some(Ok(chunk)) => {
                    for sse_event in decoder.push(&chunk) {
                        if sse_event.is_done() {
                            stream_ended = true;
                            break;
                        }
                        if let Some(payload) = sse_payload(&sse_event) {
                            let events = mapper.handle(&payload);
                            if !dispatch(tx, &mut batcher, events).await {
                                return;
                            }
                            if mapper.is_finished() {
                                stream_ended = true;
                                break;
                            }
                        }
                    }
                }
            }
        }

        if !stream_ended {
            for sse_event in decoder.finish() {
                if sse_event.is_done() {
                    break;
                }
                if let Some(payload) = sse_payload(&sse_event) {
                    let events = mapper.handle(&payload);
                    if !dispatch(tx, &mut batcher, events).await {
                        return;
                    }
                    if mapper.is_finished() {
                        break;
                    }
                }
            }
        }

        if aborted || cancel.is_cancelled() {
            let _ = emit_done(tx, &mut batcher, config, None, true).await;
            let _ = flush(tx, &mut batcher).await;
            return;
        }
        if mapper.is_failed() || mapper.is_incomplete() {
            let _ = flush(tx, &mut batcher).await;
            return;
        }

        let usage = mapper.usage().cloned();
        let output = mapper.take_final_output();
        let calls = extract_function_calls(&output);
        if calls.is_empty() {
            let _ = emit_done(tx, &mut batcher, config, usage, false).await;
            let _ = flush(tx, &mut batcher).await;
            return;
        }

        let mut continuation = sanitize_response_output(&output, config.provider);
        for call in &calls {
            if !dispatch(tx, &mut batcher, [mapper.running_event(call)]).await {
                return;
            }
        }

        let plans = build_call_plans(&calls, &config.catalog);
        let sequential = mapper.round_has_builtin(&calls);

        let outcomes: Vec<(usize, Option<Result<ToolInvocation, ToolError>>)> = if sequential {
            let mut outcomes = Vec::with_capacity(plans.len());
            for (index, plan) in plans.iter().enumerate() {
                if cancel.is_cancelled() {
                    break;
                }
                outcomes.push((index, invoke_plan(invoker, plan).await));
            }
            outcomes
        } else {
            let owned_plans: Vec<(usize, CallPlan)> = plans
                .iter()
                .cloned()
                .enumerate()
                .collect();
            let futures = owned_plans.into_iter().map(|(index, plan)| async move {
                (index, invoke_plan(invoker, &plan).await)
            });
            futures_util::stream::iter(futures)
                .buffer_unordered(MAX_PARALLEL_MCP_CALLS)
                .collect()
                .await
        };

        let mut outputs: Vec<Option<String>> = vec![None; plans.len()];
        for (index, outcome) in outcomes {
            let Some(plan) = plans.get(index) else {
                continue;
            };
            let (sent, output) = emit_tool_outcome(tx, &mut batcher, config, plan, outcome).await;
            if !sent {
                return;
            }
            if let Some(slot) = outputs.get_mut(index) {
                *slot = Some(output);
            }
        }

        if cancel.is_cancelled() {
            let _ = emit_done(tx, &mut batcher, config, None, true).await;
            let _ = flush(tx, &mut batcher).await;
            return;
        }

        for (plan, output) in plans.iter().zip(outputs) {
            if let Some(output) = output {
                continuation.push(serde_json::json!({
                    "type": "function_call_output",
                    "call_id": plan.call.call_id.clone(),
                    "output": output
                }));
            }
        }

        current_input.extend(continuation);
    }

    // Round cap reached with the model still asking for tools.
    let _ = emit_done(tx, &mut batcher, config, None, true).await;
    let _ = flush(tx, &mut batcher).await;
}

// ---------------------------------------------------------------------------
// Chat stream handle
// ---------------------------------------------------------------------------

/// A running chat stream. Drop or [`ChatStream::cancel`] aborts the task.
pub struct ChatStream {
    id: String,
    receiver: mpsc::Receiver<ChatStreamEvent>,
    cancel: CancelFlag,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ChatStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ChatStream")
            .field("id", &self.id)
            .field("cancelled", &self.cancel.is_cancelled())
            .finish_non_exhaustive()
    }
}

impl ChatStream {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Next event, or `None` once the pipeline finished.
    pub async fn recv(&mut self) -> Option<ChatStreamEvent> {
        self.receiver.recv().await
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Waits for the pipeline task to finish (events may still be queued).
    pub async fn wait(mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for ChatStream {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// Spawns [`run_streaming_chat`] on the current tokio runtime.
pub fn start_chat_stream(
    transport: Arc<dyn HttpTransport>,
    invoker: Arc<dyn ToolInvoker>,
    config: StreamConfig,
    initial_input: Vec<Value>,
) -> ChatStream {
    let cancel = CancelFlag::new();
    let (tx, receiver) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
    let task_cancel = cancel.clone();
    let stream_id = config.stream_id.clone();
    let handle = tokio::spawn(async move {
        run_streaming_chat(
            transport.as_ref(),
            &config,
            initial_input,
            invoker.as_ref(),
            &task_cancel,
            &tx,
        )
        .await;
    });

    ChatStream {
        id: stream_id,
        receiver,
        cancel,
        handle: Some(handle),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{MockResponse, MockTransport};
    use serde_json::json;

    fn config(transport_label: Option<&str>) -> StreamConfig {
        StreamConfig {
            stream_id: "stream-1".into(),
            provider: ChatProviderId::Openai,
            model: "gpt-6-luna".into(),
            base_url: "https://api.openai.com/v1".into(),
            headers: vec![("Authorization".into(), "Bearer sk-test".into())],
            params: ResponseParams {
                instructions: "sys".into(),
                reasoning: Some(crate::params::ReasoningParams {
                    effort: "low".into(),
                    summary: "auto".into(),
                }),
                temperature: None,
            },
            tools: Vec::new(),
            catalog: ToolCatalog::default(),
            web_search_provider_label: transport_label.map(str::to_string),
            max_output_tokens: None,
            parallel_tool_calls: None,
            truncation: None,
            request_timeout_ms: Some(5_000),
        }
    }

    fn sse_response(events: &[Value]) -> MockResponse {
        let mut chunks = Vec::new();
        for event in events {
            chunks.push(format!("data: {}\n\n", event).into_bytes());
        }
        chunks.push(b"data: [DONE]\n\n".to_vec());
        MockResponse::chunks(200, chunks)
    }

    fn drain(receiver: &mut mpsc::Receiver<ChatStreamEvent>) -> Vec<ChatStreamEvent> {
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            events.push(event);
        }
        events
    }

    fn types(events: &[ChatStreamEvent]) -> Vec<ChatStreamEventType> {
        events.iter().map(|event| event.event_type).collect()
    }

    #[test]
    fn split_reasoning_title_requires_the_exact_shape() {
        assert_eq!(
            split_reasoning_title("**Plan**\n\nStep one"),
            Some(("Plan", "Step one"))
        );
        assert_eq!(split_reasoning_title("**Plan**\n\n"), Some(("Plan", "")));
        assert_eq!(split_reasoning_title("**Pl*an**\n\nbody"), None);
        assert_eq!(split_reasoning_title("**Plan\n\nbody"), None);
        assert_eq!(split_reasoning_title("**Plan**\nbody"), None);
        assert_eq!(split_reasoning_title("plain"), None);
        assert_eq!(split_reasoning_title("**\n\nbody"), None);
    }

    #[test]
    fn truncate_tool_result_keeps_short_text_and_marks_long_text() {
        assert_eq!(truncate_tool_result("  hello  "), "hello");
        let long = "x".repeat(MAX_TOOL_RESULT_DISPLAY_LENGTH + 10);
        let truncated = truncate_tool_result(&long);
        assert!(truncated.ends_with(TOOL_RESULT_TRUNCATION_SUFFIX));
        assert_eq!(
            truncated.chars().count(),
            MAX_TOOL_RESULT_DISPLAY_LENGTH + TOOL_RESULT_TRUNCATION_SUFFIX.chars().count()
        );
    }

    #[test]
    fn mapper_emits_content_deltas() {
        let mut mapper = StreamMapper::new("s", "m", ToolCatalog::default(), None);
        let events = mapper.handle(&json!({ "type": "response.output_text.delta", "delta": "hi" }));
        assert_eq!(types(&events), vec![ChatStreamEventType::Content]);
        assert_eq!(events[0].delta.as_deref(), Some("hi"));
    }

    #[test]
    fn mapper_extracts_the_reasoning_title_across_deltas() {
        let mut mapper = StreamMapper::new("s", "m", ToolCatalog::default(), None);
        assert_eq!(
            types(&mapper.handle(&json!({
                "type": "response.output_item.added",
                "item": { "id": "r1", "type": "reasoning" }
            }))),
            vec![ChatStreamEventType::ReasoningStart]
        );
        assert!(mapper
            .handle(&json!({
                "type": "response.reasoning_summary_text.delta",
                "item_id": "r1",
                "delta": "**Pla"
            }))
            .is_empty());
        let events = mapper.handle(&json!({
            "type": "response.reasoning_summary_text.delta",
            "item_id": "r1",
            "delta": "n**\n\nStep one"
        }));
        assert_eq!(
            types(&events),
            vec![
                ChatStreamEventType::ReasoningTitle,
                ChatStreamEventType::ReasoningDelta
            ]
        );
        assert_eq!(events[0].title.as_deref(), Some("Plan"));
        assert_eq!(events[1].delta.as_deref(), Some("Step one"));

        let forwarded = mapper.handle(&json!({
            "type": "response.reasoning_summary_text.delta",
            "item_id": "r1",
            "delta": " and two"
        }));
        assert_eq!(types(&forwarded), vec![ChatStreamEventType::ReasoningDelta]);
        assert_eq!(forwarded[0].delta.as_deref(), Some(" and two"));
    }

    #[test]
    fn mapper_falls_back_to_thinking_when_the_buffer_never_matches() {
        let mut mapper = StreamMapper::new("s", "m", ToolCatalog::default(), None);
        mapper.handle(&json!({
            "type": "response.output_item.added",
            "item": { "id": "r1", "type": "reasoning" }
        }));
        mapper.handle(&json!({
            "type": "response.reasoning_summary_text.delta",
            "item_id": "r1",
            "delta": "no title here"
        }));
        let events = mapper.handle(&json!({
            "type": "response.output_item.done",
            "item": { "id": "r1", "type": "reasoning" }
        }));
        assert_eq!(
            types(&events),
            vec![
                ChatStreamEventType::ReasoningTitle,
                ChatStreamEventType::ReasoningDelta,
                ChatStreamEventType::ReasoningEnd
            ]
        );
        assert_eq!(events[0].title.as_deref(), Some(REASONING_FALLBACK_TITLE));
        assert_eq!(events[1].delta.as_deref(), Some("no title here"));
        assert_eq!(events[2].title.as_deref(), Some(REASONING_FALLBACK_TITLE));
    }

    #[test]
    fn mapper_reasoning_text_uses_the_thinking_title_once() {
        let mut mapper = StreamMapper::new("s", "m", ToolCatalog::default(), None);
        let first = mapper.handle(&json!({
            "type": "response.reasoning_text.delta",
            "item_id": "r1",
            "delta": "a"
        }));
        assert_eq!(
            types(&first),
            vec![
                ChatStreamEventType::ReasoningTitle,
                ChatStreamEventType::ReasoningDelta
            ]
        );
        assert_eq!(first[0].title.as_deref(), Some("Thinking..."));
        let second = mapper.handle(&json!({
            "type": "response.reasoning_text.delta",
            "item_id": "r1",
            "delta": "b"
        }));
        assert_eq!(types(&second), vec![ChatStreamEventType::ReasoningDelta]);
    }

    #[test]
    fn mapper_labels_builtin_and_mcp_tool_starts() {
        let catalog = ToolCatalog::new(
            vec![BuiltinTool::new("terminal_run", "terminal")],
            vec![McpToolEntry::new(
                "mcp_files_read_file",
                "read_file",
                "Files",
                "server-1",
            )],
        );
        let mut mapper = StreamMapper::new("s", "m", catalog, None);

        let builtin = mapper.handle(&json!({
            "type": "response.output_item.added",
            "item": { "id": "c1", "type": "function_call", "call_id": "call1", "name": "terminal_run" }
        }));
        assert_eq!(builtin[0].event_type, ChatStreamEventType::ToolStart);
        assert_eq!(builtin[0].tool_type.as_deref(), Some("terminal"));
        assert_eq!(builtin[0].tool_name.as_deref(), Some("terminal_run"));
        assert_eq!(builtin[0].query, None);
        assert_eq!(builtin[0].action_type.as_deref(), Some("call"));

        let mcp = mapper.handle(&json!({
            "type": "response.output_item.added",
            "item": { "id": "c2", "type": "function_call", "call_id": "call2", "name": "mcp_files_read_file" }
        }));
        assert_eq!(mcp[0].tool_type.as_deref(), Some("mcp"));
        assert_eq!(mcp[0].tool_name.as_deref(), Some("Files › read_file"));
        assert_eq!(mcp[0].server_name.as_deref(), Some("Files"));
        assert_eq!(mcp[0].server_id.as_deref(), Some("server-1"));
        assert_eq!(mcp[0].query.as_deref(), Some("mcp_files_read_file"));
    }

    #[test]
    fn mapper_builtin_query_uses_command_or_query_arguments() {
        let catalog = ToolCatalog::new(vec![BuiltinTool::new("terminal_run", "terminal")], vec![]);
        let mut mapper = StreamMapper::new("s", "m", catalog, None);
        mapper.handle(&json!({
            "type": "response.output_item.added",
            "item": { "id": "c1", "type": "function_call", "call_id": "call1", "name": "terminal_run" }
        }));
        let events = mapper.handle(&json!({
            "type": "response.function_call_arguments.done",
            "item_id": "c1",
            "arguments": "{\"command\":\" ls -la \"}"
        }));
        assert_eq!(types(&events), vec![ChatStreamEventType::ToolQuery]);
        assert_eq!(events[0].query.as_deref(), Some("ls -la"));
    }

    #[test]
    fn mapper_web_search_start_and_done_produce_sources() {
        let mut mapper = StreamMapper::new("s", "m", ToolCatalog::default(), Some("SearXNG".to_string()));
        let start = mapper.handle(&json!({
            "type": "response.output_item.added",
            "item": {
                "id": "ws1",
                "type": "web_search_call",
                "action": { "type": "search", "query": "rust sse" }
            }
        }));
        assert_eq!(start[0].tool_type.as_deref(), Some("web_search"));
        assert_eq!(start[0].tool_name.as_deref(), Some("Web Search"));
        assert_eq!(start[0].provider.as_deref(), Some("SearXNG"));
        assert_eq!(start[0].query.as_deref(), Some("rust sse"));

        let done = mapper.handle(&json!({
            "type": "response.output_item.done",
            "item": {
                "id": "ws1",
                "type": "web_search_call",
                "action": {
                    "query": "rust sse",
                    "results": [
                        { "results": [
                            { "title": "A", "url": "https://a.test" },
                            { "name": "B", "link": "https://b.test" },
                            { "title": "no url" }
                        ] }
                    ]
                }
            }
        }));
        assert_eq!(
            types(&done),
            vec![ChatStreamEventType::ToolQuery, ChatStreamEventType::Sources]
        );
        let sources = done[1].sources.clone().unwrap_or_default();
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].title, "A");
        assert_eq!(sources[1].url, "https://b.test");
    }

    #[test]
    fn mapper_failed_and_incomplete_set_terminal_flags() {
        let mut failed = StreamMapper::new("s", "m", ToolCatalog::default(), None);
        let events = failed.handle(&json!({
            "type": "response.failed",
            "response": { "error": { "message": "boom" } }
        }));
        assert_eq!(types(&events), vec![ChatStreamEventType::Error]);
        assert_eq!(events[0].error.as_deref(), Some("boom"));
        assert!(failed.is_failed() && failed.is_finished());

        let mut incomplete = StreamMapper::new("s", "m", ToolCatalog::default(), None);
        let events = incomplete.handle(&json!({ "type": "response.incomplete" }));
        assert_eq!(types(&events), vec![ChatStreamEventType::Done]);
        assert_eq!(events[0].stopped, Some(true));
        assert!(incomplete.is_incomplete());
    }

    #[test]
    fn mapper_maps_usage_including_opencode_fields() {
        let mut mapper = StreamMapper::new("s", "m", ToolCatalog::default(), None);
        assert!(mapper
            .handle(&json!({
                "type": "response.completed",
                "response": {
                    "usage": {
                        "input_tokens": 10,
                        "output_tokens": 4,
                        "total_tokens": 14,
                        "input_tokens_details": { "cached_tokens": 3, "cache_creation_tokens": 2 },
                        "output_tokens_details": { "reasoning_tokens": 1 },
                        "cost": 0.5,
                        "opencode": { "list_cost": 0.6, "allowance": 0.4, "billing_source": "go" }
                    }
                }
            }))
            .is_empty());
        let usage = mapper.usage().cloned().unwrap_or_default();
        assert_eq!(usage.prompt_tokens, Some(10.0));
        assert_eq!(usage.cached_prompt_tokens, Some(3.0));
        assert_eq!(usage.cache_write_prompt_tokens, Some(2.0));
        assert_eq!(usage.completion_tokens, Some(4.0));
        assert_eq!(usage.total_tokens, Some(14.0));
        assert_eq!(usage.reasoning_tokens, Some(1.0));
        assert_eq!(usage.cost, Some(0.5));
        assert_eq!(usage.list_cost, Some(0.6));
        assert_eq!(usage.allowance, Some(0.4));
        assert_eq!(usage.billing_source.as_deref(), Some("go"));
    }

    #[test]
    fn sanitize_response_output_filters_for_opencode() {
        let output = vec![
            json!({
                "type": "message",
                "parsed_arguments": "x",
                "content": [{ "type": "text", "text": "hi", "parsed": "y" }]
            }),
            json!({ "type": "reasoning", "id": "r" }),
            json!({ "type": "function_call", "call_id": "c", "parsed_arguments": "z" }),
        ];
        let openai = sanitize_response_output(&output, ChatProviderId::Openai);
        assert_eq!(openai.len(), 3);
        assert!(openai[0].get("parsed_arguments").is_none());
        assert!(openai[0]["content"][0].get("parsed").is_none());

        let opencode = sanitize_response_output(&output, ChatProviderId::Opencode);
        assert_eq!(opencode.len(), 2);
        assert_eq!(opencode[0]["type"], "message");
        assert_eq!(opencode[1]["type"], "function_call");
    }

    #[test]
    fn delta_batcher_coalesces_and_preserves_order() {
        let mut batcher = DeltaBatcher::new("s");
        assert!(batcher.push(ChatStreamEvent::content("s", "he")).is_empty());
        assert!(batcher
            .push(ChatStreamEvent::content("s", "llo"))
            .is_empty());
        assert!(batcher
            .push(ChatStreamEvent::reasoning_delta("s", "r1", "a"))
            .is_empty());
        assert!(batcher.has_pending());

        let events = batcher.flush();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event_type, ChatStreamEventType::Content);
        assert_eq!(events[0].delta.as_deref(), Some("hello"));
        assert_eq!(events[1].event_type, ChatStreamEventType::ReasoningDelta);
        assert_eq!(events[1].item_id.as_deref(), Some("r1"));
        assert!(!batcher.has_pending());
        assert!(batcher.next_deadline().is_none());
        assert!(batcher.flush().is_empty());
    }

    #[test]
    fn delta_batcher_flushes_before_non_delta_events() {
        let mut batcher = DeltaBatcher::new("s");
        batcher.push(ChatStreamEvent::content("s", "text"));
        batcher.push(ChatStreamEvent::reasoning_delta("s", "r1", "why"));
        let events = batcher.push(ChatStreamEvent::new("s", ChatStreamEventType::ReasoningEnd));
        assert_eq!(
            types(&events),
            vec![
                ChatStreamEventType::Content,
                ChatStreamEventType::ReasoningDelta,
                ChatStreamEventType::ReasoningEnd
            ]
        );
        assert_eq!(events[0].delta.as_deref(), Some("text"));
        assert_eq!(events[1].delta.as_deref(), Some("why"));
    }

    #[test]
    fn delta_batcher_orders_reasoning_by_first_seen_item() {
        let mut batcher = DeltaBatcher::new("s");
        batcher.push(ChatStreamEvent::reasoning_delta("s", "a", "1"));
        batcher.push(ChatStreamEvent::reasoning_delta("s", "b", "2"));
        batcher.push(ChatStreamEvent::reasoning_delta("s", "a", "3"));
        let events = batcher.flush();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].item_id.as_deref(), Some("a"));
        assert_eq!(events[0].delta.as_deref(), Some("13"));
        assert_eq!(events[1].item_id.as_deref(), Some("b"));
        assert_eq!(events[1].delta.as_deref(), Some("2"));
    }

    #[test]
    fn delta_batcher_sets_a_50ms_deadline() {
        let mut batcher = DeltaBatcher::new("s");
        assert!(batcher.next_deadline().is_none());
        batcher.push(ChatStreamEvent::content("s", "x"));
        assert!(batcher.next_deadline().is_some());
        assert_eq!(batcher.flush_interval(), Duration::from_millis(50));
        let _ = batcher.flush();
        assert!(batcher.next_deadline().is_none());
    }

    struct EchoInvoker;

    #[async_trait]
    impl ToolInvoker for EchoInvoker {
        async fn invoke(&self, name: &str, arguments: &str) -> Result<ToolInvocation, ToolError> {
            Ok(ToolInvocation::text(format!("{name}:{arguments}")))
        }
    }

    struct FailingInvoker;

    #[async_trait]
    impl ToolInvoker for FailingInvoker {
        async fn invoke(&self, _name: &str, _arguments: &str) -> Result<ToolInvocation, ToolError> {
            Err(ToolError::new("kaboom"))
        }
    }

    fn initial_input() -> Vec<Value> {
        vec![json!({ "role": "user", "content": "hello" })]
    }

    #[tokio::test]
    async fn pipeline_streams_content_and_done() {
        let transport = MockTransport::new();
        transport.enqueue(sse_response(&[
            json!({ "type": "response.output_text.delta", "delta": "Hello" }),
            json!({ "type": "response.output_text.delta", "delta": " world" }),
            json!({
                "type": "response.completed",
                "response": { "output": [], "usage": { "input_tokens": 3, "output_tokens": 2, "total_tokens": 5 } }
            }),
        ]));
        let (tx, mut rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        run_streaming_chat(
            &transport,
            &config(None),
            initial_input(),
            &NoToolInvoker,
            &CancelFlag::new(),
            &tx,
        )
        .await;
        drop(tx);
        let events = drain(&mut rx);
        assert_eq!(
            types(&events),
            vec![ChatStreamEventType::Content, ChatStreamEventType::Done]
        );
        assert_eq!(events[0].delta.as_deref(), Some("Hello world"));
        assert_eq!(events[1].stopped, None);
        assert_eq!(
            events[1]
                .usage
                .as_ref()
                .and_then(|usage| usage.total_tokens),
            Some(5.0)
        );
        assert_eq!(transport.request_count(), 1);
    }

    #[tokio::test]
    async fn pipeline_executes_mcp_tools_and_continues() {
        let transport = MockTransport::new();
        transport.enqueue(sse_response(&[
            json!({
                "type": "response.output_item.added",
                "item": { "id": "fc1", "type": "function_call", "call_id": "call1", "name": "mcp_files_read_file" }
            }),
            json!({
                "type": "response.function_call_arguments.done",
                "item_id": "fc1",
                "arguments": "{\"path\":\"a\"}"
            }),
            json!({
                "type": "response.completed",
                "response": {
                    "output": [{
                        "type": "function_call",
                        "id": "fc1",
                        "call_id": "call1",
                        "name": "mcp_files_read_file",
                        "arguments": "{\"path\":\"a\"}"
                    }]
                }
            }),
        ]));
        transport.enqueue(sse_response(&[
            json!({ "type": "response.output_text.delta", "delta": "done" }),
            json!({ "type": "response.completed", "response": { "output": [] } }),
        ]));

        let mut stream_config = config(None);
        stream_config.catalog = ToolCatalog::new(
            vec![],
            vec![McpToolEntry::new(
                "mcp_files_read_file",
                "read_file",
                "Files",
                "s1",
            )],
        );

        let (tx, mut rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        run_streaming_chat(
            &transport,
            &stream_config,
            initial_input(),
            &EchoInvoker,
            &CancelFlag::new(),
            &tx,
        )
        .await;
        drop(tx);
        let events = drain(&mut rx);

        let result_events: Vec<&ChatStreamEvent> = events
            .iter()
            .filter(|event| event.event_type == ChatStreamEventType::ToolResult)
            .collect();
        assert_eq!(result_events.len(), 2);
        assert_eq!(result_events[0].status, Some(ToolStatus::Running));
        assert_eq!(result_events[1].status, Some(ToolStatus::Done));
        assert_eq!(
            result_events[1].content.as_deref(),
            Some("mcp_files_read_file:{\"path\":\"a\"}")
        );
        assert_eq!(
            events.last().map(|event| event.event_type),
            Some(ChatStreamEventType::Done)
        );
        assert_eq!(transport.request_count(), 2);

        let second = transport.last_request().expect("second request");
        let body = second.json_body().expect("json body");
        let input = body["input"].as_array().cloned().unwrap_or_default();
        assert!(input.iter().any(|item| {
            item["type"] == "function_call_output"
                && item["call_id"] == "call1"
                && item["output"] == "mcp_files_read_file:{\"path\":\"a\"}"
        }));
    }

    #[tokio::test]
    async fn pipeline_reports_unavailable_tools_to_the_model() {
        let transport = MockTransport::new();
        transport.enqueue(sse_response(&[
            json!({
                "type": "response.output_item.added",
                "item": { "id": "fc1", "type": "function_call", "call_id": "call1", "name": "ghost" }
            }),
            json!({
                "type": "response.completed",
                "response": {
                    "output": [{ "type": "function_call", "id": "fc1", "call_id": "call1", "name": "ghost", "arguments": "{}" }]
                }
            }),
        ]));
        transport.enqueue(sse_response(&[
            json!({ "type": "response.completed", "response": { "output": [] } }),
        ]));
        let (tx, mut rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        run_streaming_chat(
            &transport,
            &config(None),
            initial_input(),
            &EchoInvoker,
            &CancelFlag::new(),
            &tx,
        )
        .await;
        drop(tx);
        let events = drain(&mut rx);
        let error_row = events
            .iter()
            .filter(|event| event.event_type == ChatStreamEventType::ToolResult)
            .find(|event| event.status == Some(ToolStatus::Error))
            .cloned();
        let error_row = error_row.expect("error tool row");
        assert_eq!(error_row.content.as_deref(), Some(UNAVAILABLE_TOOL_MESSAGE));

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
    async fn pipeline_maps_tool_errors() {
        let transport = MockTransport::new();
        transport.enqueue(sse_response(&[
            json!({
                "type": "response.completed",
                "response": {
                    "output": [{ "type": "function_call", "id": "fc1", "call_id": "call1", "name": "anything", "arguments": "{}" }]
                }
            }),
        ]));
        transport.enqueue(sse_response(&[
            json!({ "type": "response.completed", "response": { "output": [] } }),
        ]));
        let mut stream_config = config(None);
        stream_config.catalog =
            ToolCatalog::new(vec![BuiltinTool::new("anything", "terminal")], vec![]);
        let (tx, mut rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        run_streaming_chat(
            &transport,
            &stream_config,
            initial_input(),
            &FailingInvoker,
            &CancelFlag::new(),
            &tx,
        )
        .await;
        drop(tx);
        let events = drain(&mut rx);
        let error_row = events
            .iter()
            .filter(|event| event.event_type == ChatStreamEventType::ToolResult)
            .find(|event| event.status == Some(ToolStatus::Error))
            .cloned()
            .expect("error row");
        assert_eq!(error_row.content.as_deref(), Some("kaboom"));
        let body = transport
            .last_request()
            .and_then(|request| request.json_body());
        let input = body
            .and_then(|body| body["input"].as_array().cloned())
            .unwrap_or_default();
        assert!(input.iter().any(|item| item["output"] == "Error: kaboom"));
    }

    #[tokio::test]
    async fn pipeline_stops_on_abort_before_the_first_round() {
        let transport = MockTransport::new();
        let cancel = CancelFlag::new();
        cancel.cancel();
        let (tx, mut rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        run_streaming_chat(
            &transport,
            &config(None),
            initial_input(),
            &NoToolInvoker,
            &cancel,
            &tx,
        )
        .await;
        drop(tx);
        let events = drain(&mut rx);
        assert_eq!(types(&events), vec![ChatStreamEventType::Done]);
        assert_eq!(events[0].stopped, Some(true));
        assert_eq!(transport.request_count(), 0);
    }

    #[tokio::test]
    async fn pipeline_reports_http_status_failures() {
        let transport = MockTransport::new();
        transport.enqueue(MockResponse::new(500, b"upstream exploded".to_vec()));
        let (tx, mut rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        run_streaming_chat(
            &transport,
            &config(None),
            initial_input(),
            &NoToolInvoker,
            &CancelFlag::new(),
            &tx,
        )
        .await;
        drop(tx);
        let events = drain(&mut rx);
        assert_eq!(types(&events), vec![ChatStreamEventType::Error]);
        let message = events[0].error.clone().unwrap_or_default();
        assert!(message.contains("HTTP 500"));
        assert!(message.contains("upstream exploded"));
    }

    #[tokio::test]
    async fn pipeline_reports_transport_failures() {
        let transport = MockTransport::new();
        let (tx, mut rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        run_streaming_chat(
            &transport,
            &config(None),
            initial_input(),
            &NoToolInvoker,
            &CancelFlag::new(),
            &tx,
        )
        .await;
        drop(tx);
        let events = drain(&mut rx);
        assert_eq!(types(&events), vec![ChatStreamEventType::Error]);
        assert!(events[0]
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("Unable to fetch AI response"));
    }

    #[tokio::test]
    async fn pipeline_handles_a_response_split_between_chunks() {
        let transport = MockTransport::new();
        transport.enqueue(MockResponse::chunks(
            200,
            vec![
                b"data: {\"type\":\"response.output_text.del".to_vec(),
                b"ta\",\"delta\":\"hi\"}\n\n".to_vec(),
                b"data: [DONE]\n\n".to_vec(),
            ],
        ));
        let (tx, mut rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        run_streaming_chat(
            &transport,
            &config(None),
            initial_input(),
            &NoToolInvoker,
            &CancelFlag::new(),
            &tx,
        )
        .await;
        drop(tx);
        let events = drain(&mut rx);
        assert_eq!(events[0].delta.as_deref(), Some("hi"));
        assert_eq!(events[1].event_type, ChatStreamEventType::Done);
    }

    #[tokio::test]
    async fn cancel_flag_wakes_waiters() {
        let cancel = CancelFlag::new();
        assert!(!cancel.is_cancelled());
        let clone = cancel.clone();
        let waiter = tokio::spawn(async move {
            clone.cancelled().await;
        });
        cancel.cancel();
        assert!(cancel.is_cancelled());
        waiter.await.expect("waiter joined");
    }
}
