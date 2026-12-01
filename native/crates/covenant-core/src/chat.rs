//! Chat domain, ported from `src/shared/chat/chat.ts`,
//! `src/shared/chat/chatNormalizers.ts` and `src/shared/chat/excalidraw.ts`.
//!
//! Everything here is pure: persisted shapes, the streaming-event union, the
//! trust gate applied to conversations read back from disk (or pushed by the
//! renderer), and the Excalidraw checkpoint helpers. Clock reads are injected
//! (`now_ms`) so normalization is deterministic in tests; ids are UUID v4,
//! matching `crypto.randomUUID()` in the Electron app.
//!
//! JSON field names mirror the TypeScript interfaces exactly (`camelCase`,
//! `snake_case` tag values such as `input_text`, kebab-case stream event
//! types). Optional fields are omitted when absent, never serialized as
//! `null`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

/// Conversations retained in the store (`features/conversations.ts`).
pub const MAX_CONVERSATIONS: usize = 20;
/// Title used when a stored conversation has no usable title.
pub const DEFAULT_CONVERSATION_TITLE: &str = "New chat";
/// `UI_LIMITS.maxSurfacesPerAnswer`: upper bound on persisted visual parts.
pub const MAX_CHAT_MESSAGE_PARTS: usize = 3;

/// Excalidraw tool name matched by [`is_excalidraw_create_view_step`].
pub const EXCALIDRAW_CREATE_VIEW_TOOL: &str = "create_view";
/// Excalidraw tool name used to restore a saved scene.
pub const EXCALIDRAW_READ_CHECKPOINT_TOOL: &str = "read_checkpoint";
/// Excalidraw tool name used by the export flow.
pub const EXCALIDRAW_EXPORT_TOOL: &str = "export_to_excalidraw";

/// Author of a chat message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

impl ChatRole {
    pub const ALL: [ChatRole; 3] = [ChatRole::System, ChatRole::User, ChatRole::Assistant];

    pub fn as_str(self) -> &'static str {
        match self {
            ChatRole::System => "system",
            ChatRole::User => "user",
            ChatRole::Assistant => "assistant",
        }
    }

    /// Exact, case-sensitive match after the caller trims the value, mirroring
    /// the `CHAT_ROLE_SET` membership check.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "system" => Some(ChatRole::System),
            "user" => Some(ChatRole::User),
            "assistant" => Some(ChatRole::Assistant),
            _ => None,
        }
    }
}

/// One part of a multimodal user turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum InputContent {
    #[serde(rename = "input_text")]
    InputText { text: String },
    #[serde(rename = "input_image")]
    InputImage { image_url: String },
}

impl InputContent {
    pub fn text(text: impl Into<String>) -> Self {
        InputContent::InputText { text: text.into() }
    }

    pub fn image(image_url: impl Into<String>) -> Self {
        InputContent::InputImage {
            image_url: image_url.into(),
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            InputContent::InputText { text } => Some(text),
            InputContent::InputImage { .. } => None,
        }
    }

    pub fn image_url(&self) -> Option<&str> {
        match self {
            InputContent::InputText { .. } => None,
            InputContent::InputImage { image_url } => Some(image_url),
        }
    }
}

/// An image attached to a user message. `base64` is a data URL expected by the
/// Responses API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessageImage {
    pub base64: String,
    pub file_name: String,
    pub mime_type: String,
}

/// A web-search citation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Source {
    pub title: String,
    pub url: String,
}

/// Progress of a provider-native web-search call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebSearchStatus {
    #[default]
    Searching,
    Done,
}

/// State of a tool invocation surfaced in the reasoning timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolStatus {
    #[default]
    Running,
    Done,
    Error,
}

/// One row of the reasoning timeline persisted with an assistant message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ReasoningStep {
    #[serde(rename = "reasoning")]
    Reasoning { text: String },
    #[serde(rename = "web_search")]
    WebSearch {
        id: String,
        query: String,
        #[serde(default)]
        status: WebSearchStatus,
        #[serde(default)]
        sources: Vec<Source>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
    },
    #[serde(rename = "tool")]
    Tool {
        id: String,
        name: String,
        #[serde(
            rename = "serverName",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        server_name: Option<String>,
        #[serde(rename = "serverId", default, skip_serializing_if = "Option::is_none")]
        server_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default)]
        status: ToolStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
    },
}

/// Token and billing counters reported for one assistant turn.
///
/// Numbers are `f64` on purpose: the TypeScript side only requires finite
/// numbers, and JavaScript numbers are IEEE-754 doubles. Integer values still
/// round-trip through `serde_json` (as `10.0`, which `JSON.parse` reads back as
/// `10`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_prompt_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_prompt_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing_source: Option<String>,
}

impl ChatUsage {
    pub fn is_empty(&self) -> bool {
        self.prompt_tokens.is_none()
            && self.cached_prompt_tokens.is_none()
            && self.cache_write_prompt_tokens.is_none()
            && self.completion_tokens.is_none()
            && self.total_tokens.is_none()
            && self.reasoning_tokens.is_none()
            && self.cost.is_none()
            && self.list_cost.is_none()
            && self.allowance.is_none()
            && self.billing_source.is_none()
    }
}

/// One persisted chat message.
///
/// `parts` holds validated generative-UI surfaces (`UiPart` in
/// `src/shared/ui/spec.ts`). The UI module is ported separately, so the value
/// is kept opaque here: every element is a JSON object and at most
/// [`MAX_CHAT_MESSAGE_PARTS`] are retained.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub id: String,
    pub role: ChatRole,
    pub content: String,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<ReasoningStep>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ChatUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<Source>>,
    /// Set only when the user stopped the stream early (`=== true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<ChatMessageImage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Vec<Value>>,
}

/// One persisted conversation (max [`MAX_CONVERSATIONS`] are retained).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatConversation {
    pub id: String,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    /// When set, the conversation is linked to a live terminal session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_session_id: Option<String>,
}

/// Event kinds pushed on the chat stream channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChatStreamEventType {
    Content,
    Reasoning,
    Done,
    Error,
    ReasoningStart,
    ReasoningTitle,
    ReasoningDelta,
    ReasoningEnd,
    ToolStart,
    ToolQuery,
    ToolResult,
    Sources,
    UiSurface,
}

impl ChatStreamEventType {
    pub const ALL: [ChatStreamEventType; 13] = [
        ChatStreamEventType::Content,
        ChatStreamEventType::Reasoning,
        ChatStreamEventType::Done,
        ChatStreamEventType::Error,
        ChatStreamEventType::ReasoningStart,
        ChatStreamEventType::ReasoningTitle,
        ChatStreamEventType::ReasoningDelta,
        ChatStreamEventType::ReasoningEnd,
        ChatStreamEventType::ToolStart,
        ChatStreamEventType::ToolQuery,
        ChatStreamEventType::ToolResult,
        ChatStreamEventType::Sources,
        ChatStreamEventType::UiSurface,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ChatStreamEventType::Content => "content",
            ChatStreamEventType::Reasoning => "reasoning",
            ChatStreamEventType::Done => "done",
            ChatStreamEventType::Error => "error",
            ChatStreamEventType::ReasoningStart => "reasoning-start",
            ChatStreamEventType::ReasoningTitle => "reasoning-title",
            ChatStreamEventType::ReasoningDelta => "reasoning-delta",
            ChatStreamEventType::ReasoningEnd => "reasoning-end",
            ChatStreamEventType::ToolStart => "tool-start",
            ChatStreamEventType::ToolQuery => "tool-query",
            ChatStreamEventType::ToolResult => "tool-result",
            ChatStreamEventType::Sources => "sources",
            ChatStreamEventType::UiSurface => "ui-surface",
        }
    }

    /// Coalescable text deltas (`content`, `reasoning-delta`).
    pub fn is_delta(self) -> bool {
        matches!(
            self,
            ChatStreamEventType::Content | ChatStreamEventType::ReasoningDelta
        )
    }
}

/// One chat-stream event. Every event carries the stream id; optional payload
/// fields are omitted when absent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatStreamEvent {
    pub id: String,
    #[serde(rename = "type")]
    pub event_type: ChatStreamEventType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ChatUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ToolStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<Source>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<Value>,
}

impl ChatStreamEvent {
    /// An event of `event_type` with every payload field unset.
    pub fn new(id: impl Into<String>, event_type: ChatStreamEventType) -> Self {
        Self {
            id: id.into(),
            event_type,
            delta: None,
            usage: None,
            error: None,
            model: None,
            item_id: None,
            title: None,
            tool_type: None,
            tool_name: None,
            provider: None,
            action_type: None,
            query: None,
            server_name: None,
            server_id: None,
            status: None,
            content: None,
            sources: None,
            stopped: None,
            part: None,
        }
    }

    pub fn content(id: impl Into<String>, delta: impl Into<String>) -> Self {
        let mut event = Self::new(id, ChatStreamEventType::Content);
        event.delta = Some(delta.into());
        event
    }

    pub fn reasoning_delta(
        id: impl Into<String>,
        item_id: impl Into<String>,
        delta: impl Into<String>,
    ) -> Self {
        let mut event = Self::new(id, ChatStreamEventType::ReasoningDelta);
        event.item_id = Some(item_id.into());
        event.delta = Some(delta.into());
        event
    }

    pub fn is_delta(&self) -> bool {
        self.event_type.is_delta()
    }
}

/// Generates a UUID v4, matching `crypto.randomUUID()`.
fn new_id() -> String {
    Uuid::new_v4().to_string()
}

fn trimmed_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn finite_number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

fn epoch_ms(value: Option<&Value>, fallback: i64) -> i64 {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| {
                number
                    .as_f64()
                    .filter(|value| value.is_finite())
                    .map(|value| value.round() as i64)
            })
            .unwrap_or(fallback),
        _ => fallback,
    }
}

/// Keeps only the three token counters and drops the billing fields, matching
/// `normalizeChatUsage`. Returns `None` when all three are missing/invalid.
pub fn normalize_chat_usage(payload: Option<&Value>) -> Option<ChatUsage> {
    let object = payload.and_then(Value::as_object)?;
    let prompt_tokens = finite_number(object.get("promptTokens"));
    let completion_tokens = finite_number(object.get("completionTokens"));
    let total_tokens = finite_number(object.get("totalTokens"));

    if prompt_tokens.is_none() && completion_tokens.is_none() && total_tokens.is_none() {
        return None;
    }

    Some(ChatUsage {
        prompt_tokens,
        completion_tokens,
        total_tokens,
        ..ChatUsage::default()
    })
}

/// Normalizes a source array: entries without a URL are dropped, text fields
/// are trimmed, an empty result becomes `None`.
pub fn normalize_sources(payload: Option<&Value>) -> Option<Vec<Source>> {
    let items = payload?.as_array()?;
    let mut sources = Vec::new();

    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        let url = object
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if url.is_empty() {
            continue;
        }
        let title = object
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        sources.push(Source {
            title: title.to_owned(),
            url: url.to_owned(),
        });
    }

    if sources.is_empty() {
        None
    } else {
        Some(sources)
    }
}

fn normalize_reasoning_step(object: &Map<String, Value>) -> Option<ReasoningStep> {
    match object.get("type").and_then(Value::as_str) {
        Some("reasoning") => {
            // Whitespace is significant in reasoning text; only emptiness drops
            // the step (same as the TypeScript `if (!text)` check).
            let text = object.get("text").and_then(Value::as_str)?;
            if text.is_empty() {
                return None;
            }
            Some(ReasoningStep::Reasoning {
                text: text.to_owned(),
            })
        }
        Some("web_search") => {
            let id = object.get("id").and_then(Value::as_str)?;
            if id.is_empty() {
                return None;
            }
            let query = object
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let status = if object.get("status").and_then(Value::as_str) == Some("done") {
                WebSearchStatus::Done
            } else {
                WebSearchStatus::Searching
            };
            let sources = normalize_sources(object.get("sources")).unwrap_or_default();
            let provider = trimmed_string(object.get("provider"));
            Some(ReasoningStep::WebSearch {
                id: id.to_owned(),
                query,
                status,
                sources,
                provider,
            })
        }
        Some("tool") => {
            let id = object.get("id").and_then(Value::as_str)?;
            let name = object.get("name").and_then(Value::as_str)?;
            if id.is_empty() || name.is_empty() {
                return None;
            }
            let status = match object.get("status").and_then(Value::as_str) {
                Some("done") => ToolStatus::Done,
                Some("error") => ToolStatus::Error,
                _ => ToolStatus::Running,
            };
            Some(ReasoningStep::Tool {
                id: id.to_owned(),
                name: name.to_owned(),
                server_name: trimmed_string(object.get("serverName")),
                server_id: trimmed_string(object.get("serverId")),
                query: trimmed_string(object.get("query")),
                status,
                content: trimmed_string(object.get("content")),
            })
        }
        _ => None,
    }
}

/// Normalizes the persisted reasoning timeline. Invalid entries are dropped and
/// an empty result becomes `None`.
pub fn normalize_reasoning_steps(payload: Option<&Value>) -> Option<Vec<ReasoningStep>> {
    let items = payload?.as_array()?;
    let mut steps = Vec::new();

    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        if let Some(step) = normalize_reasoning_step(object) {
            steps.push(step);
        }
    }

    if steps.is_empty() {
        None
    } else {
        Some(steps)
    }
}

/// Keeps at most [`MAX_CHAT_MESSAGE_PARTS`] object-shaped visual parts.
fn normalize_parts(payload: Option<&Value>) -> Option<Vec<Value>> {
    let items = payload?.as_array()?;
    let parts: Vec<Value> = items
        .iter()
        .filter(|item| item.is_object())
        .take(MAX_CHAT_MESSAGE_PARTS)
        .cloned()
        .collect();

    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

fn normalize_images(payload: Option<&Value>) -> Option<Vec<ChatMessageImage>> {
    let items = payload?.as_array()?;
    let mut images = Vec::new();

    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        let Some(base64) = object.get("base64").and_then(Value::as_str) else {
            continue;
        };
        if base64.trim().is_empty() {
            continue;
        }
        let file_name = object
            .get("fileName")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        let mime_type = object
            .get("mimeType")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        images.push(ChatMessageImage {
            base64: base64.to_owned(),
            file_name,
            mime_type,
        });
    }

    if images.is_empty() {
        None
    } else {
        Some(images)
    }
}

/// Normalizes one untrusted message payload, matching `normalizeChatMessage`.
///
/// Returns `None` for an unknown role or for a message with neither text nor a
/// visual part. A visual-only answer is still an answer and is kept.
pub fn normalize_chat_message(payload: &Value, now_ms: i64) -> Option<ChatMessage> {
    let object = payload.as_object()?;

    let role = ChatRole::parse(
        object
            .get("role")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default(),
    )?;

    let content = object
        .get("content")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let parts = normalize_parts(object.get("parts"));

    if content.is_empty() && parts.is_none() {
        return None;
    }

    let id = trimmed_string(object.get("id")).unwrap_or_else(new_id);
    let created_at = epoch_ms(object.get("createdAt"), now_ms);

    Some(ChatMessage {
        id,
        role,
        content,
        created_at,
        reasoning: trimmed_string(object.get("reasoning")),
        reasoning_title: trimmed_string(object.get("reasoningTitle")),
        steps: normalize_reasoning_steps(object.get("steps")),
        usage: normalize_chat_usage(object.get("usage")),
        model: trimmed_string(object.get("model")),
        sources: normalize_sources(object.get("sources")),
        stopped: (object.get("stopped").and_then(Value::as_bool) == Some(true)).then_some(true),
        images: normalize_images(object.get("images")),
        parts,
    })
}

/// Normalizes one untrusted conversation payload, matching
/// `normalizeConversation`. Always succeeds: missing fields get defaults and
/// invalid messages are dropped.
pub fn normalize_conversation(payload: &Value, now_ms: i64) -> ChatConversation {
    let empty = Map::new();
    let object = payload.as_object().unwrap_or(&empty);

    let id = trimmed_string(object.get("id")).unwrap_or_else(new_id);
    let title = object
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let title = if title.is_empty() {
        DEFAULT_CONVERSATION_TITLE.to_owned()
    } else {
        title
    };
    let created_at = epoch_ms(object.get("createdAt"), now_ms);
    let updated_at = epoch_ms(object.get("updatedAt"), created_at);

    let mut messages = Vec::new();
    if let Some(items) = object.get("messages").and_then(Value::as_array) {
        for item in items {
            if let Some(message) = normalize_chat_message(item, now_ms) {
                messages.push(message);
            }
        }
    }

    ChatConversation {
        id,
        title,
        created_at,
        updated_at,
        messages,
        system_prompt: trimmed_string(object.get("systemPrompt")),
        terminal_session_id: trimmed_string(object.get("terminalSessionId")),
    }
}

/// Normalizes the persisted conversation list: invalid entries are repaired,
/// the list is sorted by `updatedAt` descending and capped at
/// [`MAX_CONVERSATIONS`]. Non-array input yields an empty list.
pub fn normalize_conversations(payload: Option<&Value>, now_ms: i64) -> Vec<ChatConversation> {
    let Some(items) = payload.and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut conversations: Vec<ChatConversation> = items
        .iter()
        .map(|item| normalize_conversation(item, now_ms))
        .collect();
    // Stable sort: equal timestamps keep their stored order.
    conversations.sort_by_key(|conversation| std::cmp::Reverse(conversation.updated_at));
    conversations.truncate(MAX_CONVERSATIONS);
    conversations
}

// ---------------------------------------------------------------------------
// Excalidraw checkpoints
// ---------------------------------------------------------------------------

/// A Excalidraw scene checkpoint referenced by a tool result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcalidrawCheckpoint {
    pub checkpoint_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
}

/// Characters allowed in a checkpoint id (`[A-Za-z0-9_-]`).
fn is_checkpoint_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_' || character == '-'
}

/// Separators accepted between `checkpoint id` and the id itself
/// (`["'`\s:]` in the TypeScript regexp).
fn is_checkpoint_separator(character: char) -> bool {
    matches!(character, '"' | '\'' | '`' | ':') || character.is_whitespace()
}

/// Accepts url-safe checkpoint ids (6..=128 chars of `[A-Za-z0-9_-]`) after
/// trimming; everything else is rejected.
pub fn sanitize_checkpoint_id(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let length = trimmed.chars().count();
    if (6..=128).contains(&length) && trimmed.chars().all(is_checkpoint_char) {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

/// Same as [`sanitize_checkpoint_id`] for an untrusted JSON value.
pub fn sanitize_checkpoint_id_json(value: &Value) -> Option<String> {
    value.as_str().and_then(sanitize_checkpoint_id)
}

fn find_checkpoint_id_in_value(value: &Value, depth: usize) -> Option<String> {
    if depth > 3 {
        return None;
    }
    let object = value.as_object()?;

    if let Some(id) = object
        .get("checkpointId")
        .and_then(sanitize_checkpoint_id_json)
    {
        return Some(id);
    }

    for key in ["structuredContent", "result", "data"] {
        if let Some(found) = object
            .get(key)
            .and_then(|nested| find_checkpoint_id_in_value(nested, depth + 1))
        {
            return Some(found);
        }
    }

    None
}

fn skip_ascii_whitespace(text: &str, mut index: usize) -> usize {
    while let Some(byte) = text.as_bytes().get(index) {
        if byte.is_ascii_whitespace() {
            index += 1;
        } else {
            break;
        }
    }
    index
}

/// `"checkpointId"\s*:\s*"([^"]+)"` without a regexp engine.
fn find_checkpoint_id_in_json_text(text: &str) -> Option<String> {
    const NEEDLE: &str = "\"checkpointId\"";
    let mut search_from = 0;

    while let Some(offset) = text[search_from..].find(NEEDLE) {
        let after_key = search_from + offset + NEEDLE.len();
        let mut cursor = skip_ascii_whitespace(text, after_key);
        if text.as_bytes().get(cursor) == Some(&b':') {
            cursor = skip_ascii_whitespace(text, cursor + 1);
            if text.as_bytes().get(cursor) == Some(&b'"') {
                let start = cursor + 1;
                if let Some(length) = text[start..].find('"') {
                    if let Some(id) = sanitize_checkpoint_id(&text[start..start + length]) {
                        return Some(id);
                    }
                }
            }
        }
        search_from = after_key;
    }

    None
}

/// `checkpoint\s*id["'`\s:]*["'`]?([A-Za-z0-9_-]{6,128})` (case-insensitive),
/// scanned by hand to avoid a regexp dependency.
fn find_checkpoint_id_in_text(text: &str) -> Option<String> {
    let characters: Vec<char> = text.chars().collect();
    let lowered: Vec<char> = characters
        .iter()
        .map(|character| character.to_ascii_lowercase())
        .collect();
    let checkpoint: Vec<char> = "checkpoint".chars().collect();
    let id: Vec<char> = "id".chars().collect();

    let mut index = 0;
    while index + checkpoint.len() <= lowered.len() {
        if lowered[index..index + checkpoint.len()] == checkpoint[..] {
            let mut cursor = index + checkpoint.len();
            while cursor < characters.len() && characters[cursor].is_whitespace() {
                cursor += 1;
            }
            let has_id =
                cursor + id.len() <= lowered.len() && lowered[cursor..cursor + id.len()] == id[..];
            if has_id {
                cursor += id.len();
                while cursor < characters.len() && is_checkpoint_separator(characters[cursor]) {
                    cursor += 1;
                }
                let start = cursor;
                while cursor < characters.len()
                    && is_checkpoint_char(characters[cursor])
                    && cursor - start < 128
                {
                    cursor += 1;
                }
                if cursor - start >= 6 {
                    let candidate: String = characters[start..cursor].iter().collect();
                    if let Some(found) = sanitize_checkpoint_id(&candidate) {
                        return Some(found);
                    }
                }
            }
        }
        index += 1;
    }

    None
}

/// Extracts a checkpoint id from a tool result: structured JSON first (up to
/// three nesting levels through `structuredContent`/`result`/`data`), then a
/// `"checkpointId": "..."` pattern, then human-readable `Checkpoint id: ...`
/// text.
pub fn extract_excalidraw_checkpoint_id(content: Option<&str>) -> Option<String> {
    let content = content?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        if let Some(id) = find_checkpoint_id_in_value(&parsed, 0) {
            return Some(id);
        }
    }

    find_checkpoint_id_in_json_text(trimmed).or_else(|| find_checkpoint_id_in_text(trimmed))
}

/// Whether a reasoning step is an Excalidraw `create_view` tool call (matched
/// on the tool name or its qualified query, case-insensitively).
pub fn is_excalidraw_create_view_step(step: &ReasoningStep) -> bool {
    let ReasoningStep::Tool { name, query, .. } = step else {
        return false;
    };

    let haystack = format!("{} {}", name, query.as_deref().unwrap_or_default()).to_lowercase();
    haystack.contains(EXCALIDRAW_CREATE_VIEW_TOOL)
}

/// Collects the distinct checkpoints created during a turn, skipping failed
/// calls. Insertion order is preserved.
pub fn collect_excalidraw_checkpoints(
    steps: Option<&[ReasoningStep]>,
) -> Vec<ExcalidrawCheckpoint> {
    let Some(steps) = steps else {
        return Vec::new();
    };

    let mut seen: Vec<String> = Vec::new();
    let mut checkpoints = Vec::new();

    for step in steps {
        if !is_excalidraw_create_view_step(step) {
            continue;
        }
        let ReasoningStep::Tool {
            server_id,
            status,
            content,
            ..
        } = step
        else {
            continue;
        };
        if *status == ToolStatus::Error {
            continue;
        }
        let Some(checkpoint_id) = extract_excalidraw_checkpoint_id(content.as_deref()) else {
            continue;
        };
        if seen.contains(&checkpoint_id) {
            continue;
        }
        seen.push(checkpoint_id.clone());
        checkpoints.push(ExcalidrawCheckpoint {
            checkpoint_id,
            server_id: server_id.clone(),
        });
    }

    checkpoints
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_700_000_000_000;

    #[test]
    fn chat_role_serializes_lowercase_and_parses_exactly() {
        assert_eq!(
            serde_json::to_value(ChatRole::User).ok(),
            Some(json!("user"))
        );
        assert_eq!(ChatRole::parse("assistant"), Some(ChatRole::Assistant));
        assert_eq!(ChatRole::parse("Admin"), None);
        assert_eq!(ChatRole::parse(" user "), None, "callers trim first");
    }

    #[test]
    fn input_content_uses_tagged_snake_case_types() {
        let text = serde_json::to_value(InputContent::text("hi")).ok();
        assert_eq!(text, Some(json!({ "type": "input_text", "text": "hi" })));

        let image = serde_json::to_value(InputContent::image("data:image/png;base64,AA")).ok();
        assert_eq!(
            image,
            Some(json!({ "type": "input_image", "image_url": "data:image/png;base64,AA" }))
        );
        assert!(InputContent::image("x").as_text().is_none());
    }

    #[test]
    fn chat_message_round_trips_camel_case_json() {
        let message = ChatMessage {
            id: "m1".into(),
            role: ChatRole::Assistant,
            content: "hello".into(),
            created_at: NOW,
            reasoning: None,
            reasoning_title: None,
            steps: None,
            usage: None,
            model: Some("gpt-6-luna".into()),
            sources: None,
            stopped: None,
            images: None,
            parts: None,
        };
        let value = serde_json::to_value(&message).ok();
        assert_eq!(
            value,
            Some(json!({
                "id": "m1",
                "role": "assistant",
                "content": "hello",
                "createdAt": NOW,
                "model": "gpt-6-luna"
            }))
        );
        let parsed: ChatMessage = serde_json::from_value(value.unwrap_or(Value::Null))
            .unwrap_or_else(|_| panic!("round trip"));
        assert_eq!(parsed, message);
    }

    #[test]
    fn reasoning_step_round_trips_camel_case_json() {
        let step = ReasoningStep::Tool {
            id: "t1".into(),
            name: "read".into(),
            server_name: Some("Files".into()),
            server_id: Some("s1".into()),
            query: None,
            status: ToolStatus::Done,
            content: Some("ok".into()),
        };
        let value = serde_json::to_value(&step).ok();
        assert_eq!(
            value,
            Some(json!({
                "type": "tool",
                "id": "t1",
                "name": "read",
                "serverName": "Files",
                "serverId": "s1",
                "status": "done",
                "content": "ok"
            }))
        );

        let parsed: ReasoningStep = serde_json::from_value(value.unwrap_or(Value::Null))
            .unwrap_or_else(|_| panic!("round trip"));
        assert_eq!(parsed, step);
    }

    #[test]
    fn normalize_chat_usage_returns_none_for_invalid_input() {
        assert_eq!(normalize_chat_usage(None), None);
        assert_eq!(normalize_chat_usage(Some(&json!("x"))), None);
        assert_eq!(normalize_chat_usage(Some(&json!({}))), None);
    }

    #[test]
    fn normalize_chat_usage_keeps_numeric_token_fields() {
        let usage = normalize_chat_usage(Some(&json!({
            "promptTokens": 10,
            "completionTokens": 5,
            "totalTokens": 15
        })));
        assert_eq!(
            usage,
            Some(ChatUsage {
                prompt_tokens: Some(10.0),
                completion_tokens: Some(5.0),
                total_tokens: Some(15.0),
                ..ChatUsage::default()
            })
        );
    }

    #[test]
    fn normalize_chat_usage_returns_none_when_all_fields_are_invalid() {
        assert_eq!(
            normalize_chat_usage(Some(&json!({ "promptTokens": "x", "totalTokens": null }))),
            None
        );
    }

    #[test]
    fn normalize_sources_returns_none_for_non_arrays() {
        assert_eq!(normalize_sources(None), None);
        assert_eq!(normalize_sources(Some(&json!([]))), None);
    }

    #[test]
    fn normalize_sources_trims_and_drops_entries_without_url() {
        let sources = normalize_sources(Some(&json!([
            { "title": " A ", "url": " http://a " },
            { "title": "no url" }
        ])));
        assert_eq!(
            sources,
            Some(vec![Source {
                title: "A".into(),
                url: "http://a".into()
            }])
        );
    }

    #[test]
    fn normalize_reasoning_steps_returns_none_for_non_arrays() {
        assert_eq!(normalize_reasoning_steps(None), None);
        assert_eq!(normalize_reasoning_steps(Some(&json!([]))), None);
    }

    #[test]
    fn normalize_reasoning_steps_preserves_reasoning_whitespace() {
        let steps =
            normalize_reasoning_steps(Some(&json!([{ "type": "reasoning", "text": " think " }])));
        assert_eq!(
            steps,
            Some(vec![ReasoningStep::Reasoning {
                text: " think ".into()
            }])
        );
    }

    #[test]
    fn normalize_reasoning_steps_defaults_web_search_status_and_keeps_sources() {
        let steps = normalize_reasoning_steps(Some(&json!([{
            "type": "web_search",
            "id": "w1",
            "query": "hello",
            "sources": [{ "url": "http://x", "title": "X" }]
        }])));
        assert_eq!(
            steps,
            Some(vec![ReasoningStep::WebSearch {
                id: "w1".into(),
                query: "hello".into(),
                status: WebSearchStatus::Searching,
                sources: vec![Source {
                    url: "http://x".into(),
                    title: "X".into()
                }],
                provider: None,
            }])
        );
    }

    #[test]
    fn normalize_reasoning_steps_keeps_done_status_and_provider() {
        let steps = normalize_reasoning_steps(Some(&json!([{
            "type": "web_search",
            "id": "w2",
            "query": "q",
            "status": "done",
            "provider": " SearXNG "
        }])));
        assert_eq!(
            steps.and_then(|steps| steps.into_iter().next()),
            Some(ReasoningStep::WebSearch {
                id: "w2".into(),
                query: "q".into(),
                status: WebSearchStatus::Done,
                sources: Vec::new(),
                provider: Some("SearXNG".into()),
            })
        );
    }

    #[test]
    fn normalize_reasoning_steps_filters_invalid_steps() {
        assert_eq!(
            normalize_reasoning_steps(Some(&json!([
                { "type": "reasoning", "text": "" },
                { "type": "web_search", "id": "" },
                "x"
            ]))),
            None
        );
    }

    #[test]
    fn normalize_reasoning_steps_normalizes_tool_fields() {
        let steps = normalize_reasoning_steps(Some(&json!([{
            "type": "tool",
            "id": "t1",
            "name": "read_file",
            "serverName": " Files ",
            "query": "  ",
            "status": "weird",
            "content": " ok "
        }])));
        assert_eq!(
            steps,
            Some(vec![ReasoningStep::Tool {
                id: "t1".into(),
                name: "read_file".into(),
                server_name: Some("Files".into()),
                server_id: None,
                query: None,
                status: ToolStatus::Running,
                content: Some("ok".into()),
            }])
        );
    }

    #[test]
    fn normalize_chat_message_rejects_invalid_role_or_empty_content() {
        assert_eq!(
            normalize_chat_message(&json!({ "role": "admin", "content": "hi" }), NOW),
            None
        );
        assert_eq!(
            normalize_chat_message(&json!({ "role": "user", "content": "   " }), NOW),
            None
        );
        assert_eq!(
            normalize_chat_message(&json!({ "role": "user" }), NOW),
            None
        );
        assert_eq!(normalize_chat_message(&json!("nope"), NOW), None);
    }

    #[test]
    fn normalize_chat_message_trims_content_and_generates_id_and_time() {
        let message =
            normalize_chat_message(&json!({ "role": "user", "content": "  hello  " }), NOW);
        let message = message.unwrap_or_else(|| panic!("message should normalize"));
        assert_eq!(message.role, ChatRole::User);
        assert_eq!(message.content, "hello");
        assert_eq!(message.created_at, NOW);
        assert!(!message.id.is_empty());
        assert_ne!(message.id, "m1");
    }

    #[test]
    fn normalize_chat_message_preserves_id_model_and_stopped() {
        let message = normalize_chat_message(
            &json!({ "role": "assistant", "content": "x", "id": "m1", "model": "gpt-5", "stopped": true }),
            NOW,
        )
        .unwrap_or_else(|| panic!("message should normalize"));
        assert_eq!(message.id, "m1");
        assert_eq!(message.model.as_deref(), Some("gpt-5"));
        assert_eq!(message.stopped, Some(true));
    }

    #[test]
    fn normalize_chat_message_ignores_false_stopped() {
        let message = normalize_chat_message(
            &json!({ "role": "assistant", "content": "x", "stopped": false }),
            NOW,
        )
        .unwrap_or_else(|| panic!("message should normalize"));
        assert_eq!(message.stopped, None);
    }

    #[test]
    fn normalize_chat_message_keeps_a_visual_only_answer() {
        let message = normalize_chat_message(
            &json!({
                "role": "assistant",
                "content": "   ",
                "parts": [{ "id": "p1", "kind": "surface" }]
            }),
            NOW,
        )
        .unwrap_or_else(|| panic!("visual-only answers are valid"));
        assert_eq!(message.content, "");
        assert_eq!(message.parts.as_ref().map(Vec::len), Some(1));
    }

    #[test]
    fn normalize_chat_message_caps_parts_and_images() {
        let message = normalize_chat_message(
            &json!({
                "role": "user",
                "content": "x",
                "parts": [{ "id": 1 }, { "id": 2 }, { "id": 3 }, { "id": 4 }],
                "images": [
                    { "base64": "AAA", "fileName": "a.png", "mimeType": "image/png" },
                    { "base64": "  " }
                ]
            }),
            NOW,
        )
        .unwrap_or_else(|| panic!("message should normalize"));
        assert_eq!(
            message.parts.as_ref().map(Vec::len),
            Some(MAX_CHAT_MESSAGE_PARTS)
        );
        assert_eq!(
            message.images,
            Some(vec![ChatMessageImage {
                base64: "AAA".into(),
                file_name: "a.png".into(),
                mime_type: "image/png".into(),
            }])
        );
    }

    #[test]
    fn normalize_conversation_uses_default_title_and_timestamps() {
        let conversation = normalize_conversation(&json!({}), NOW);
        assert_eq!(conversation.title, DEFAULT_CONVERSATION_TITLE);
        assert!(conversation.messages.is_empty());
        assert_eq!(conversation.created_at, NOW);
        assert_eq!(conversation.updated_at, conversation.created_at);
    }

    #[test]
    fn normalize_conversation_trims_title_and_filters_invalid_messages() {
        let conversation = normalize_conversation(
            &json!({
                "id": "c1",
                "title": "  My chat  ",
                "messages": [
                    { "role": "user", "content": "  valid  " },
                    { "role": "user", "content": "" }
                ]
            }),
            NOW,
        );
        assert_eq!(conversation.id, "c1");
        assert_eq!(conversation.title, "My chat");
        assert_eq!(conversation.messages.len(), 1);
        assert_eq!(conversation.messages[0].content, "valid");
    }

    #[test]
    fn normalize_conversation_preserves_a_terminal_session_link() {
        let conversation = normalize_conversation(
            &json!({ "id": "c2", "title": "Terminal", "terminalSessionId": "  sess-1  " }),
            NOW,
        );
        assert_eq!(conversation.terminal_session_id.as_deref(), Some("sess-1"));
    }

    #[test]
    fn normalize_conversation_drops_an_empty_terminal_session_link() {
        let conversation = normalize_conversation(&json!({ "terminalSessionId": "   " }), NOW);
        assert_eq!(conversation.terminal_session_id, None);
    }

    #[test]
    fn normalize_conversation_keeps_explicit_updated_at() {
        let conversation =
            normalize_conversation(&json!({ "createdAt": 10, "updatedAt": 20 }), NOW);
        assert_eq!(conversation.created_at, 10);
        assert_eq!(conversation.updated_at, 20);
    }

    #[test]
    fn normalize_conversations_sorts_and_caps_the_list() {
        let mut raw = vec![
            json!({ "id": "old", "title": "Old", "updatedAt": 1 }),
            json!({ "id": "new", "title": "New", "updatedAt": 3 }),
        ];
        for index in 0..25 {
            raw.push(json!({ "id": format!("m{index}"), "title": "M", "updatedAt": 10 + index }));
        }

        let conversations = normalize_conversations(Some(&Value::Array(raw)), NOW);
        assert_eq!(conversations.len(), MAX_CONVERSATIONS);
        assert_eq!(conversations[0].id, "m24");
        assert!(conversations
            .windows(2)
            .all(|pair| pair[0].updated_at >= pair[1].updated_at));
    }

    #[test]
    fn normalize_conversations_returns_empty_for_non_array() {
        assert!(normalize_conversations(None, NOW).is_empty());
        assert!(normalize_conversations(Some(&json!({})), NOW).is_empty());
    }

    #[test]
    fn stream_event_type_uses_kebab_case() {
        let value = serde_json::to_value(ChatStreamEventType::UiSurface).ok();
        assert_eq!(value, Some(json!("ui-surface")));
        let value = serde_json::to_value(ChatStreamEventType::ReasoningStart).ok();
        assert_eq!(value, Some(json!("reasoning-start")));
        assert_eq!(ChatStreamEventType::ALL.len(), 13);
    }

    #[test]
    fn stream_event_omits_absent_fields() {
        let event = ChatStreamEvent::content("s1", "hi");
        assert_eq!(
            serde_json::to_value(&event).ok(),
            Some(json!({ "id": "s1", "type": "content", "delta": "hi" }))
        );
    }

    #[test]
    fn sanitize_checkpoint_id_accepts_url_safe_ids() {
        assert_eq!(
            sanitize_checkpoint_id("a1b2c3d4e5f6g7h8").as_deref(),
            Some("a1b2c3d4e5f6g7h8")
        );
        assert_eq!(
            sanitize_checkpoint_id(" Cp_123-abc ").as_deref(),
            Some("Cp_123-abc")
        );
    }

    #[test]
    fn sanitize_checkpoint_id_rejects_short_empty_or_unsafe_values() {
        assert_eq!(sanitize_checkpoint_id("abc"), None);
        assert_eq!(sanitize_checkpoint_id(""), None);
        assert_eq!(sanitize_checkpoint_id("has space"), None);
        assert_eq!(sanitize_checkpoint_id("drop;table"), None);
        assert_eq!(sanitize_checkpoint_id_json(&json!(42)), None);
    }

    #[test]
    fn extract_checkpoint_id_from_structured_content() {
        let content = json!({ "checkpointId": "a1b2c3d4e5f6g7h8" }).to_string();
        assert_eq!(
            extract_excalidraw_checkpoint_id(Some(&content)).as_deref(),
            Some("a1b2c3d4e5f6g7h8")
        );
    }

    #[test]
    fn extract_checkpoint_id_from_nested_structured_content() {
        let content = json!({
            "structuredContent": { "checkpointId": "abcdef123456" }
        })
        .to_string();
        assert_eq!(
            extract_excalidraw_checkpoint_id(Some(&content)).as_deref(),
            Some("abcdef123456")
        );
    }

    #[test]
    fn extract_checkpoint_id_from_human_readable_text() {
        let content = "Diagram displayed! Checkpoint id: \"abcdef123456\".\nHave fun.";
        assert_eq!(
            extract_excalidraw_checkpoint_id(Some(content)).as_deref(),
            Some("abcdef123456")
        );
    }

    #[test]
    fn extract_checkpoint_id_from_arbitrary_text() {
        assert_eq!(
            extract_excalidraw_checkpoint_id(Some("saved checkpointId: \"zyxwvu987654\""))
                .as_deref(),
            Some("zyxwvu987654")
        );
    }

    #[test]
    fn extract_checkpoint_id_returns_none_for_unrelated_content() {
        assert_eq!(
            extract_excalidraw_checkpoint_id(Some("no diagram here")),
            None
        );
        assert_eq!(extract_excalidraw_checkpoint_id(None), None);
        assert_eq!(extract_excalidraw_checkpoint_id(Some("")), None);
    }

    #[test]
    fn extract_checkpoint_id_falls_back_to_the_json_text_pattern() {
        let content = json!({
            "result": {
                "result": {
                    "result": {
                        "result": { "checkpointId": "abcdef123456" }
                    }
                }
            }
        })
        .to_string();
        // The structured scan stops at depth 3, but the textual
        // `"checkpointId": "..."` pattern still finds the id (as in TS).
        assert_eq!(
            extract_excalidraw_checkpoint_id(Some(&content)).as_deref(),
            Some("abcdef123456")
        );
    }

    fn tool_step(
        name: &str,
        status: ToolStatus,
        content: Option<&str>,
        server: Option<&str>,
    ) -> ReasoningStep {
        ReasoningStep::Tool {
            id: format!("tool-{name}"),
            name: name.into(),
            server_name: None,
            server_id: server.map(str::to_owned),
            query: None,
            status,
            content: content.map(str::to_owned),
        }
    }

    #[test]
    fn is_create_view_step_matches_name_or_qualified_query() {
        assert!(is_excalidraw_create_view_step(&tool_step(
            "Excalidraw › create_view",
            ToolStatus::Done,
            None,
            None
        )));

        let mut step = tool_step("x", ToolStatus::Done, None, None);
        if let ReasoningStep::Tool { query, .. } = &mut step {
            *query = Some("mcp_excalidraw_create_view".into());
        }
        assert!(is_excalidraw_create_view_step(&step));

        assert!(!is_excalidraw_create_view_step(&tool_step(
            "read_checkpoint",
            ToolStatus::Done,
            None,
            None
        )));
        assert!(!is_excalidraw_create_view_step(&ReasoningStep::Reasoning {
            text: "hi".into()
        }));
    }

    #[test]
    fn collect_checkpoints_dedupes_and_carries_the_server_id() {
        let steps = vec![
            tool_step(
                "Excalidraw › create_view",
                ToolStatus::Done,
                Some(&json!({ "checkpointId": "abcdef123456" }).to_string()),
                Some("server-1"),
            ),
            tool_step(
                "Excalidraw › create_view",
                ToolStatus::Done,
                Some("Checkpoint id: \"abcdef123456\""),
                Some("server-1"),
            ),
            tool_step(
                "Other › tool",
                ToolStatus::Done,
                Some(&json!({ "checkpointId": "zzzzzz999999" }).to_string()),
                None,
            ),
        ];
        assert_eq!(
            collect_excalidraw_checkpoints(Some(&steps)),
            vec![ExcalidrawCheckpoint {
                checkpoint_id: "abcdef123456".into(),
                server_id: Some("server-1".into()),
            }]
        );
    }

    #[test]
    fn collect_checkpoints_skips_errored_steps_and_missing_input() {
        let steps = vec![tool_step(
            "Excalidraw › create_view",
            ToolStatus::Error,
            Some(&json!({ "checkpointId": "abcdef123456" }).to_string()),
            None,
        )];
        assert!(collect_excalidraw_checkpoints(Some(&steps)).is_empty());
        assert!(collect_excalidraw_checkpoints(None).is_empty());
    }
}
