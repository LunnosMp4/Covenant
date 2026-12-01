//! Request payloads for the four wire families Covenant speaks.
//!
//! The OpenAI Responses body is a direct port of `buildResponseParams` /
//! `buildResponsesInput` (`src/main/openai/messages.ts`): instructions, the
//! `system → developer` input mapping, reasoning effort snapping, and the
//! "no temperature on reasoning models" rule. The OpenCode gateway also speaks
//! Chat Completions, Anthropic Messages and Gemini generateContent for models
//! whose catalog entry declares that family.

use covenant_core::chat::{ChatRole, InputContent};
use covenant_core::models::{
    model_does_reasoning_for, model_supports_temperature_for, resolve_reasoning_effort,
    AiModelOption, ChatProviderId, NativeApiFamily, WebSearchProviderId, WebSearchSupport,
    DEFAULT_REASONING_EFFORT,
};
use serde_json::{json, Map, Value};

/// Base system prompt, verbatim from `openai/messages.ts`.
pub const COVENANT_INSTRUCTIONS: &str = "You are Covenant, a helpful, concise AI assistant integrated into a user's operating system. Keep your answers brief and to the point.";

/// Tool rounds allowed in the streaming loop (`MAX_MCP_TOOL_ROUNDS`).
pub const MAX_MCP_TOOL_ROUNDS: usize = 5;
/// Parallel MCP tool calls per round.
pub const MAX_PARALLEL_MCP_CALLS: usize = 4;
/// Maximum characters of a tool result shown in the timeline.
pub const MAX_TOOL_RESULT_DISPLAY_LENGTH: usize = 1_200;
/// Suffix appended to truncated tool results.
pub const TOOL_RESULT_TRUNCATION_SUFFIX: &str = "\n… (truncated)";

/// One renderer message after the trust gate (`sanitizeMessages`).
#[derive(Debug, Clone, PartialEq)]
pub struct SanitizedMessage {
    pub role: ChatRole,
    pub content: MessageContent,
}

/// Text-only messages keep a string; multimodal turns keep their raw content
/// array untouched (the audit's "content arrays must be passed through" trap).
#[derive(Debug, Clone, PartialEq)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<Value>),
}

impl MessageContent {
    pub fn as_text(&self) -> Option<&str> {
        match self {
            MessageContent::Text(text) => Some(text),
            MessageContent::Parts(_) => None,
        }
    }

    pub fn as_parts(&self) -> Option<&[Value]> {
        match self {
            MessageContent::Text(_) => None,
            MessageContent::Parts(parts) => Some(parts),
        }
    }

    fn to_json(&self) -> Value {
        match self {
            MessageContent::Text(text) => Value::String(text.clone()),
            MessageContent::Parts(parts) => Value::Array(parts.clone()),
        }
    }
}

/// Drops invalid roles, empty strings and empty content arrays. Mirrors
/// `sanitizeMessages`: unknown roles and `null` content disappear.
pub fn sanitize_messages(raw_messages: &[Value]) -> Vec<SanitizedMessage> {
    let mut messages = Vec::new();

    for item in raw_messages {
        let Some(object) = item.as_object() else {
            continue;
        };
        let role = object
            .get("role")
            .and_then(Value::as_str)
            .map(str::trim)
            .and_then(ChatRole::parse);
        let Some(role) = role else {
            continue;
        };

        let Some(content) = object.get("content") else {
            continue;
        };
        let message = match content {
            Value::String(text) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                SanitizedMessage {
                    role,
                    content: MessageContent::Text(trimmed.to_string()),
                }
            }
            Value::Array(parts) if !parts.is_empty() => SanitizedMessage {
                role,
                content: MessageContent::Parts(parts.clone()),
            },
            _ => continue,
        };
        messages.push(message);
    }

    messages
}

/// `buildResponsesInput`: `system` becomes `developer`, everything else keeps
/// its role and content representation.
pub fn build_responses_input(messages: &[SanitizedMessage]) -> Vec<Value> {
    messages
        .iter()
        .map(|message| {
            let role = match message.role {
                ChatRole::Assistant => "assistant",
                ChatRole::System => "developer",
                ChatRole::User => "user",
            };
            json!({ "role": role, "content": message.content.to_json() })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Response parameters
// ---------------------------------------------------------------------------

/// `reasoning: { effort, summary: 'auto' }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasoningParams {
    pub effort: String,
    pub summary: String,
}

/// Provider-independent variant of `buildResponseParams`'s return value.
#[derive(Debug, Clone, PartialEq)]
pub struct ResponseParams {
    pub instructions: String,
    pub reasoning: Option<ReasoningParams>,
    pub temperature: Option<f64>,
}

impl ResponseParams {
    /// Serializes only the fields that are present (exact optional omission).
    pub fn to_json(&self) -> Map<String, Value> {
        let mut object = Map::new();
        if !self.instructions.is_empty() {
            object.insert(
                "instructions".to_string(),
                Value::String(self.instructions.clone()),
            );
        }
        if let Some(reasoning) = &self.reasoning {
            object.insert(
                "reasoning".to_string(),
                json!({ "effort": reasoning.effort, "summary": reasoning.summary }),
            );
        }
        if let Some(temperature) = self.temperature {
            object.insert("temperature".to_string(), json!(temperature));
        }
        object
    }
}

/// Inputs to [`build_response_params`].
#[derive(Debug, Clone)]
pub struct ResponseParamsInput<'a> {
    pub provider: ChatProviderId,
    pub model: &'a str,
    pub model_option: Option<&'a AiModelOption>,
    /// Stored `reasoningEffort` (falls back to `low` when empty).
    pub reasoning_effort: &'a str,
    /// `globalInstructions` from the store.
    pub global_instructions: Option<&'a str>,
}

/// Port of `buildResponseParams`.
///
/// - `instructions` is the base prompt plus optional global instructions.
/// - Reasoning models get `reasoning: { effort, summary: 'auto' }` with the
///   effort snapped to the model's supported levels.
/// - Only non-reasoning models get `temperature: 0.7`.
pub fn build_response_params(input: &ResponseParamsInput<'_>) -> ResponseParams {
    let global = input
        .global_instructions
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let instructions = match global {
        Some(global) => format!("{COVENANT_INSTRUCTIONS}\n\n{global}"),
        None => COVENANT_INSTRUCTIONS.to_string(),
    };

    let reasoning = match input.model_option {
        Some(option) => option.supports_reasoning,
        None => model_does_reasoning_for(input.provider, input.model),
    };
    let supports_temperature = match input.model_option {
        Some(option) => option.supports_temperature,
        None => model_supports_temperature_for(input.provider, input.model),
    };

    let supported: &[String] = input
        .model_option
        .map(|option| option.reasoning_efforts.as_slice())
        .unwrap_or(&[]);
    let requested_effort = input.reasoning_effort.trim();
    let effective_effort = if requested_effort.is_empty() {
        DEFAULT_REASONING_EFFORT
    } else {
        requested_effort
    };

    let effort = if reasoning {
        resolve_reasoning_effort(Some(effective_effort), supported)
    } else {
        None
    };

    let mut params = ResponseParams {
        instructions,
        reasoning: None,
        temperature: None,
    };
    if let Some(effort) = effort {
        params.reasoning = Some(ReasoningParams {
            effort,
            summary: "auto".to_string(),
        });
    } else if supports_temperature {
        params.temperature = Some(0.7);
    }
    params
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// `buildWebSearchToolDefinition()`.
pub fn web_search_function_tool() -> ToolDefinition {
    ToolDefinition::function(
        "web_search",
        Some(
            "Search the web for current information. Use this when the answer depends on recent events, live data, or facts you are not confident about. Returns a short summary and source links.",
        ),
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "The search query."
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    )
}

/// A tool definition in the OpenAI function-call shape, translated per family.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolDefinition {
    /// Provider-side search (`{ type: "web_search" }` in Responses).
    NativeWebSearch,
    /// A JSON-schema function tool (MCP, builtin `web_search`, terminal, UI).
    Function {
        name: String,
        description: Option<String>,
        parameters: Value,
    },
}

impl ToolDefinition {
    pub fn function(
        name: impl Into<String>,
        description: Option<impl Into<String>>,
        parameters: Value,
    ) -> Self {
        ToolDefinition::Function {
            name: name.into(),
            description: description.map(Into::into),
            parameters,
        }
    }

    pub fn name(&self) -> Option<&str> {
        match self {
            ToolDefinition::NativeWebSearch => None,
            ToolDefinition::Function { name, .. } => Some(name),
        }
    }

    pub fn is_native_web_search(&self) -> bool {
        matches!(self, ToolDefinition::NativeWebSearch)
    }

    pub fn to_responses_json(&self) -> Value {
        match self {
            ToolDefinition::NativeWebSearch => json!({ "type": "web_search" }),
            ToolDefinition::Function {
                name,
                description,
                parameters,
            } => {
                let mut object = Map::new();
                object.insert("type".into(), json!("function"));
                object.insert("name".into(), json!(name));
                if let Some(description) = description {
                    if !description.is_empty() {
                        object.insert("description".into(), json!(description));
                    }
                }
                object.insert("parameters".into(), parameters.clone());
                Value::Object(object)
            }
        }
    }

    pub fn to_chat_completions_json(&self) -> Option<Value> {
        match self {
            // Chat Completions has no provider-side search tool.
            ToolDefinition::NativeWebSearch => None,
            ToolDefinition::Function {
                name,
                description,
                parameters,
            } => {
                let mut function = Map::new();
                function.insert("name".into(), json!(name));
                if let Some(description) = description {
                    if !description.is_empty() {
                        function.insert("description".into(), json!(description));
                    }
                }
                function.insert("parameters".into(), parameters.clone());
                Some(json!({ "type": "function", "function": function }))
            }
        }
    }

    pub fn to_messages_json(&self) -> Option<Value> {
        match self {
            ToolDefinition::NativeWebSearch => Some(json!({
                "type": "web_search_20250305",
                "name": "web_search"
            })),
            ToolDefinition::Function {
                name,
                description,
                parameters,
            } => {
                let mut object = Map::new();
                object.insert("name".into(), json!(name));
                if let Some(description) = description {
                    if !description.is_empty() {
                        object.insert("description".into(), json!(description));
                    }
                }
                object.insert("input_schema".into(), parameters.clone());
                Some(Value::Object(object))
            }
        }
    }

    pub fn to_generate_content_json(&self) -> Option<Value> {
        match self {
            ToolDefinition::NativeWebSearch => Some(json!({ "google_search": {} })),
            ToolDefinition::Function {
                name,
                description,
                parameters,
            } => {
                let mut declaration = Map::new();
                declaration.insert("name".into(), json!(name));
                if let Some(description) = description {
                    if !description.is_empty() {
                        declaration.insert("description".into(), json!(description));
                    }
                }
                declaration.insert("parameters".into(), parameters.clone());
                Some(Value::Object(declaration))
            }
        }
    }
}

/// Native vs function web search, mirroring `ipc/chat.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebSearchTool {
    Native,
    Function,
}

/// Chooses native provider search when both the resolved provider and the model
/// support it; otherwise the callable `web_search` function is used. A model
/// whose `webSearch` is `false` disables search entirely.
pub fn resolve_web_search_tool(
    enabled: bool,
    provider: ChatProviderId,
    resolved_provider: WebSearchProviderId,
    model_option: &AiModelOption,
) -> Option<WebSearchTool> {
    if !enabled || model_option.web_search == WebSearchSupport::Disabled {
        return None;
    }
    let native_openai = provider == ChatProviderId::Openai
        && resolved_provider == WebSearchProviderId::Openai
        && model_option.web_search == WebSearchSupport::Native;
    let native_opencode = resolved_provider == WebSearchProviderId::Native
        && model_option.web_search == WebSearchSupport::Native;
    if native_openai || native_opencode {
        Some(WebSearchTool::Native)
    } else {
        Some(WebSearchTool::Function)
    }
}

// ---------------------------------------------------------------------------
// Wire families
// ---------------------------------------------------------------------------

/// Wire API the request body targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestFamily {
    Responses,
    ChatCompletions,
    Messages,
    GenerateContent,
}

impl RequestFamily {
    pub const fn path(self) -> &'static str {
        match self {
            RequestFamily::Responses => "responses",
            RequestFamily::ChatCompletions => "chat/completions",
            RequestFamily::Messages => "messages",
            RequestFamily::GenerateContent => "generate-content",
        }
    }
}

/// OpenAI always uses Responses; OpenCode uses the catalog's `nativeApi`
/// (defaulting to Responses when the catalog has no hint).
pub fn request_family(provider: ChatProviderId, model_option: &AiModelOption) -> RequestFamily {
    if provider == ChatProviderId::Openai {
        return RequestFamily::Responses;
    }
    match model_option.native_api {
        Some(NativeApiFamily::ChatCompletions) => RequestFamily::ChatCompletions,
        Some(NativeApiFamily::Messages) => RequestFamily::Messages,
        Some(NativeApiFamily::GenerateContent) => RequestFamily::GenerateContent,
        _ => RequestFamily::Responses,
    }
}

/// Appends the family path to a provider base URL.
pub fn endpoint_url(base_url: &str, family: RequestFamily) -> String {
    format!("{}/{}", base_url.trim_end_matches('/'), family.path())
}

/// Everything [`build_request_body`] needs.
#[derive(Debug, Clone)]
pub struct BodyOptions<'a> {
    pub family: RequestFamily,
    pub model: &'a str,
    pub messages: &'a [SanitizedMessage],
    pub params: &'a ResponseParams,
    pub tools: &'a [ToolDefinition],
    pub stream: bool,
    pub max_output_tokens: Option<u64>,
    pub parallel_tool_calls: Option<bool>,
    pub truncation: Option<&'a str>,
    pub json_response_format: bool,
}

impl<'a> BodyOptions<'a> {
    pub fn new(
        family: RequestFamily,
        model: &'a str,
        messages: &'a [SanitizedMessage],
        params: &'a ResponseParams,
    ) -> Self {
        Self {
            family,
            model,
            messages,
            params,
            tools: &[],
            stream: false,
            max_output_tokens: None,
            parallel_tool_calls: None,
            truncation: None,
            json_response_format: false,
        }
    }
}

/// Builds the JSON body for any supported family, omitting absent optional
/// fields instead of serializing `null`.
pub fn build_request_body(options: &BodyOptions<'_>) -> Value {
    match options.family {
        RequestFamily::Responses => build_responses_body(options),
        RequestFamily::ChatCompletions => build_chat_completions_body(options),
        RequestFamily::Messages => build_messages_body(options),
        RequestFamily::GenerateContent => build_generate_content_body(options),
    }
}

/// OpenAI Responses API body.
pub fn build_responses_body(options: &BodyOptions<'_>) -> Value {
    let input = build_responses_input(options.messages);
    build_responses_body_from_input(
        options.model,
        &input,
        options.params,
        options.tools,
        options.stream,
        options.max_output_tokens,
        options.parallel_tool_calls,
        options.truncation,
    )
}

/// Responses body from an already-built `input` array. The streaming tool loop
/// appends `function_call` / `function_call_output` items between rounds, so it
/// cannot rebuild the input from sanitized messages.
#[allow(clippy::too_many_arguments)]
pub fn build_responses_body_from_input(
    model: &str,
    input: &[Value],
    params: &ResponseParams,
    tools: &[ToolDefinition],
    stream: bool,
    max_output_tokens: Option<u64>,
    parallel_tool_calls: Option<bool>,
    truncation: Option<&str>,
) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    body.insert("input".into(), Value::Array(input.to_vec()));
    for (key, value) in params.to_json() {
        body.insert(key, value);
    }
    if !tools.is_empty() {
        body.insert(
            "tools".into(),
            Value::Array(
                tools
                    .iter()
                    .map(ToolDefinition::to_responses_json)
                    .collect(),
            ),
        );
    }
    if let Some(max_output_tokens) = max_output_tokens {
        body.insert("max_output_tokens".into(), json!(max_output_tokens));
    }
    if let Some(parallel_tool_calls) = parallel_tool_calls {
        body.insert("parallel_tool_calls".into(), json!(parallel_tool_calls));
    }
    if let Some(truncation) = truncation {
        body.insert("truncation".into(), json!(truncation));
    }
    if stream {
        body.insert("stream".into(), json!(true));
    }
    Value::Object(body)
}

fn chat_message_json(message: &SanitizedMessage) -> Value {
    let content = match &message.content {
        MessageContent::Text(text) => json!(text),
        MessageContent::Parts(parts) => Value::Array(
            parts
                .iter()
                .map(|part| match part.get("type").and_then(Value::as_str) {
                    Some("input_text") => json!({
                        "type": "text",
                        "text": part.get("text").and_then(Value::as_str).unwrap_or_default()
                    }),
                    Some("input_image") => json!({
                        "type": "image_url",
                        "image_url": {
                            "url": part.get("image_url").and_then(Value::as_str).unwrap_or_default()
                        }
                    }),
                    _ => part.clone(),
                })
                .collect(),
        ),
    };
    json!({ "role": message.role.as_str(), "content": content })
}

fn build_chat_completions_body(options: &BodyOptions<'_>) -> Value {
    let mut messages = Vec::new();
    if !options.params.instructions.is_empty() {
        messages.push(json!({ "role": "system", "content": options.params.instructions }));
    }
    messages.extend(options.messages.iter().map(chat_message_json));

    let mut body = Map::new();
    body.insert("model".into(), json!(options.model));
    body.insert("messages".into(), Value::Array(messages));
    if let Some(reasoning) = &options.params.reasoning {
        body.insert("reasoning_effort".into(), json!(reasoning.effort));
    } else if let Some(temperature) = options.params.temperature {
        body.insert("temperature".into(), json!(temperature));
    }
    if options.json_response_format {
        body.insert("response_format".into(), json!({ "type": "json_object" }));
    }
    let tools: Vec<Value> = options
        .tools
        .iter()
        .filter_map(ToolDefinition::to_chat_completions_json)
        .collect();
    if !tools.is_empty() {
        body.insert("tools".into(), Value::Array(tools));
    }
    if let Some(max_output_tokens) = options.max_output_tokens {
        body.insert("max_tokens".into(), json!(max_output_tokens));
    }
    if options.stream {
        body.insert("stream".into(), json!(true));
    }
    Value::Object(body)
}

/// Splits `data:<mime>;base64,<payload>` into its two halves.
fn split_data_url(value: &str) -> Option<(String, String)> {
    let rest = value.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    if mime.is_empty() {
        return None;
    }
    Some((mime.to_string(), data.to_string()))
}

fn messages_content_parts(parts: &[Value]) -> Vec<Value> {
    parts
        .iter()
        .map(|part| match part.get("type").and_then(Value::as_str) {
            Some("input_text") => json!({
                "type": "text",
                "text": part.get("text").and_then(Value::as_str).unwrap_or_default()
            }),
            Some("input_image") => {
                let url = part
                    .get("image_url")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match split_data_url(url) {
                    Some((media_type, data)) => json!({
                        "type": "image",
                        "source": { "type": "base64", "media_type": media_type, "data": data }
                    }),
                    None => json!({
                        "type": "image",
                        "source": { "type": "url", "url": url }
                    }),
                }
            }
            _ => part.clone(),
        })
        .collect()
}

fn build_messages_body(options: &BodyOptions<'_>) -> Value {
    let mut system = options.params.instructions.clone();
    let mut messages = Vec::new();

    for message in options.messages {
        match message.role {
            ChatRole::System => {
                let text = match &message.content {
                    MessageContent::Text(text) => text.clone(),
                    MessageContent::Parts(_) => String::new(),
                };
                if !text.is_empty() {
                    if !system.is_empty() {
                        system.push_str("\n\n");
                    }
                    system.push_str(&text);
                }
            }
            role => {
                let content = match &message.content {
                    MessageContent::Text(text) => json!(text),
                    MessageContent::Parts(parts) => Value::Array(messages_content_parts(parts)),
                };
                messages.push(json!({ "role": role.as_str(), "content": content }));
            }
        }
    }

    let mut body = Map::new();
    body.insert("model".into(), json!(options.model));
    if !system.is_empty() {
        body.insert("system".into(), json!(system));
    }
    body.insert("messages".into(), Value::Array(messages));
    body.insert(
        "max_tokens".into(),
        json!(options.max_output_tokens.unwrap_or(4096)),
    );
    if let Some(temperature) = options.params.temperature {
        body.insert("temperature".into(), json!(temperature));
    }
    let tools: Vec<Value> = options
        .tools
        .iter()
        .filter_map(ToolDefinition::to_messages_json)
        .collect();
    if !tools.is_empty() {
        body.insert("tools".into(), Value::Array(tools));
    }
    if options.stream {
        body.insert("stream".into(), json!(true));
    }
    Value::Object(body)
}

fn generate_content_parts(parts: &[Value]) -> Vec<Value> {
    parts
        .iter()
        .map(|part| match part.get("type").and_then(Value::as_str) {
            Some("input_text") => json!({
                "text": part.get("text").and_then(Value::as_str).unwrap_or_default()
            }),
            Some("input_image") => {
                let url = part
                    .get("image_url")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match split_data_url(url) {
                    Some((mime_type, data)) => json!({
                        "inline_data": { "mime_type": mime_type, "data": data }
                    }),
                    None => json!({ "file_data": { "file_uri": url } }),
                }
            }
            _ => part.clone(),
        })
        .collect()
}

fn build_generate_content_body(options: &BodyOptions<'_>) -> Value {
    let mut contents = Vec::new();
    for message in options.messages {
        let role = match message.role {
            ChatRole::Assistant => "model",
            ChatRole::User => "user",
            // System turns are folded into `systemInstruction` below.
            ChatRole::System => continue,
        };
        let parts = match &message.content {
            MessageContent::Text(text) => vec![json!({ "text": text })],
            MessageContent::Parts(parts) => generate_content_parts(parts),
        };
        contents.push(json!({ "role": role, "parts": parts }));
    }

    let mut body = Map::new();
    if !options.params.instructions.is_empty() {
        body.insert(
            "systemInstruction".into(),
            json!({ "parts": [{ "text": options.params.instructions }] }),
        );
    }
    body.insert("contents".into(), Value::Array(contents));

    let mut generation_config = Map::new();
    if let Some(temperature) = options.params.temperature {
        generation_config.insert("temperature".into(), json!(temperature));
    }
    if let Some(max_output_tokens) = options.max_output_tokens {
        generation_config.insert("maxOutputTokens".into(), json!(max_output_tokens));
    }
    if !generation_config.is_empty() {
        body.insert("generationConfig".into(), Value::Object(generation_config));
    }

    let mut tools = Vec::new();
    let declarations: Vec<Value> = options
        .tools
        .iter()
        .filter(|tool| !tool.is_native_web_search())
        .filter_map(ToolDefinition::to_generate_content_json)
        .collect();
    if !declarations.is_empty() {
        tools.push(json!({ "functionDeclarations": declarations }));
    }
    if options
        .tools
        .iter()
        .any(ToolDefinition::is_native_web_search)
    {
        tools.push(json!({ "google_search": {} }));
    }
    if !tools.is_empty() {
        body.insert("tools".into(), Value::Array(tools));
    }
    Value::Object(body)
}

/// Renders an [`InputContent`] as a Responses content part (used by callers
/// that build multimodal turns directly instead of through raw JSON).
pub fn input_content_json(content: &InputContent) -> Value {
    match content {
        InputContent::InputText { text } => json!({ "type": "input_text", "text": text }),
        InputContent::InputImage { image_url } => {
            json!({ "type": "input_image", "image_url": image_url })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::models::{ChatProviderId, OpenCodePlan};
    use serde_json::json;

    fn model_option(provider: ChatProviderId, id: &str) -> AiModelOption {
        covenant_core::models::get_chat_model(provider, id).expect("model listed")
    }

    fn params_for<'a>(model: &'a AiModelOption, effort: &'a str) -> ResponseParams {
        build_response_params(&ResponseParamsInput {
            provider: model.provider,
            model: &model.id,
            model_option: Some(model),
            reasoning_effort: effort,
            global_instructions: None,
        })
    }

    #[test]
    fn sanitize_messages_applies_the_trust_gate() {
        let messages = sanitize_messages(&[
            json!({ "role": "user", "content": "  hello  " }),
            json!({ "role": "assistant", "content": "   " }),
            json!({ "role": "admin", "content": "nope" }),
            json!({ "role": "user", "content": [] }),
            json!({ "role": "user", "content": [{ "type": "input_image", "image_url": "data:x" }] }),
            json!("not an object"),
        ]);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, ChatRole::User);
        assert_eq!(messages[0].content.as_text(), Some("hello"));
        assert_eq!(messages[1].content.as_parts().map(<[Value]>::len), Some(1));
    }

    #[test]
    fn responses_input_maps_system_to_developer_and_keeps_arrays() {
        let messages = sanitize_messages(&[
            json!({ "role": "system", "content": "sys" }),
            json!({ "role": "user", "content": [
                { "type": "input_text", "text": "look" },
                { "type": "input_image", "image_url": "data:image/png;base64,AA" }
            ] }),
            json!({ "role": "assistant", "content": "ok" }),
        ]);
        let input = build_responses_input(&messages);
        assert_eq!(input[0], json!({ "role": "developer", "content": "sys" }));
        assert_eq!(input[1]["role"], "user");
        assert_eq!(
            input[1]["content"][1],
            json!({ "type": "input_image", "image_url": "data:image/png;base64,AA" })
        );
        assert_eq!(input[2]["role"], "assistant");
    }

    #[test]
    fn params_add_reasoning_and_summary_for_reasoning_models() {
        let luna = model_option(ChatProviderId::Opencode, "gpt-6-luna");
        let params = params_for(&luna, "low");
        assert_eq!(
            params.reasoning,
            Some(ReasoningParams {
                effort: "low".into(),
                summary: "auto".into()
            })
        );
        assert_eq!(params.temperature, None);
        assert_eq!(params.instructions, COVENANT_INSTRUCTIONS);
    }

    #[test]
    fn params_snap_reasoning_effort_to_the_model_subset() {
        let sol = model_option(ChatProviderId::Opencode, "gpt-6.1-sol");
        let params = params_for(&sol, "xhigh");
        assert_eq!(params.reasoning.map(|r| r.effort), Some("high".to_string()));

        let deepseek = model_option(ChatProviderId::Opencode, "deepseek-v4.1-flash");
        let params = params_for(&deepseek, "medium");
        // low | high | max: `medium` ties low/high and prefers the stronger one.
        assert_eq!(params.reasoning.map(|r| r.effort), Some("high".to_string()));
    }

    #[test]
    fn params_use_temperature_only_for_non_reasoning_models() {
        let glm = model_option(ChatProviderId::Opencode, "glm-5.3");
        assert!(glm.supports_reasoning);
        let params = params_for(&glm, "low");
        assert!(params.reasoning.is_some());
        assert_eq!(params.temperature, None);

        let unknown = covenant_core::models::AiModelOption {
            provider: ChatProviderId::Openai,
            id: "plain-model".into(),
            label: "Plain".into(),
            max_context_tokens: 1_000,
            supports_extended_params: false,
            supports_tools: true,
            supports_reasoning: false,
            reasoning_efforts: Vec::new(),
            supports_temperature: true,
            supports_vision: false,
            web_search: WebSearchSupport::Disabled,
            native_api: None,
            pricing: None,
        };
        let params = build_response_params(&ResponseParamsInput {
            provider: ChatProviderId::Openai,
            model: &unknown.id,
            model_option: Some(&unknown),
            reasoning_effort: "high",
            global_instructions: Some(" be nice "),
        });
        assert_eq!(params.temperature, Some(0.7));
        assert!(params.reasoning.is_none());
        assert_eq!(
            params.instructions,
            format!("{COVENANT_INSTRUCTIONS}\n\nbe nice")
        );
    }

    #[test]
    fn params_without_a_model_option_follow_the_id_prefixes() {
        let params = build_response_params(&ResponseParamsInput {
            provider: ChatProviderId::Openai,
            model: "gpt-6-luna",
            model_option: None,
            reasoning_effort: "",
            global_instructions: None,
        });
        // No supported list → resolveReasoningEffort returns undefined, and the
        // reasoning model rejects temperature: nothing extra is sent.
        assert!(params.reasoning.is_none());
        assert!(params.temperature.is_none());

        let plain = build_response_params(&ResponseParamsInput {
            provider: ChatProviderId::Openai,
            model: "gpt-4o-mini",
            model_option: None,
            reasoning_effort: "low",
            global_instructions: None,
        });
        assert_eq!(plain.temperature, Some(0.7));
        assert!(plain.reasoning.is_none());
    }

    #[test]
    fn empty_global_instructions_are_ignored() {
        let params = build_response_params(&ResponseParamsInput {
            provider: ChatProviderId::Openai,
            model: "gpt-4o-mini",
            model_option: None,
            reasoning_effort: "low",
            global_instructions: Some("   "),
        });
        assert_eq!(params.instructions, COVENANT_INSTRUCTIONS);
    }

    #[test]
    fn responses_body_omits_absent_optional_fields() {
        let luna = model_option(ChatProviderId::Opencode, "gpt-6-luna");
        let params = params_for(&luna, "low");
        let messages = sanitize_messages(&[json!({ "role": "user", "content": "hi" })]);
        let body = build_responses_body(&BodyOptions {
            family: RequestFamily::Responses,
            model: "gpt-6-luna",
            messages: &messages,
            params: &params,
            tools: &[],
            stream: true,
            max_output_tokens: None,
            parallel_tool_calls: None,
            truncation: None,
            json_response_format: false,
        });
        assert_eq!(
            body,
            json!({
                "model": "gpt-6-luna",
                "input": [{ "role": "user", "content": "hi" }],
                "instructions": COVENANT_INSTRUCTIONS,
                "reasoning": { "effort": "low", "summary": "auto" },
                "stream": true
            })
        );
        assert!(body.get("temperature").is_none());
        assert!(body.get("tools").is_none());
        assert!(body.get("max_output_tokens").is_none());
        assert!(body.get("parallel_tool_calls").is_none());
        assert!(body.get("truncation").is_none());
    }

    #[test]
    fn responses_body_includes_tools_limits_and_truncation_when_requested() {
        let luna = model_option(ChatProviderId::Opencode, "gpt-6-luna");
        let params = params_for(&luna, "low");
        let messages = sanitize_messages(&[json!({ "role": "user", "content": "hi" })]);
        let tools = vec![
            ToolDefinition::NativeWebSearch,
            ToolDefinition::function("lookup", Some("desc"), json!({ "type": "object" })),
        ];
        let body = build_responses_body(&BodyOptions {
            family: RequestFamily::Responses,
            model: "gpt-6-luna",
            messages: &messages,
            params: &params,
            tools: &tools,
            stream: false,
            max_output_tokens: Some(300),
            parallel_tool_calls: Some(true),
            truncation: Some("auto"),
            json_response_format: false,
        });
        assert_eq!(body["tools"][0], json!({ "type": "web_search" }));
        assert_eq!(body["tools"][1]["name"], "lookup");
        assert_eq!(body["tools"][1]["description"], "desc");
        assert_eq!(body["max_output_tokens"], 300);
        assert_eq!(body["parallel_tool_calls"], true);
        assert_eq!(body["truncation"], "auto");
        assert!(body.get("stream").is_none());
    }

    #[test]
    fn web_search_tool_selection_matches_the_chat_ipc_rules() {
        let openai = model_option(ChatProviderId::Openai, "gpt-6-luna");
        assert_eq!(
            resolve_web_search_tool(
                true,
                ChatProviderId::Openai,
                WebSearchProviderId::Openai,
                &openai
            ),
            Some(WebSearchTool::Native)
        );
        // OpenAI provider with an explicit SearXNG choice must use the function.
        assert_eq!(
            resolve_web_search_tool(
                true,
                ChatProviderId::Openai,
                WebSearchProviderId::Searxng,
                &openai
            ),
            Some(WebSearchTool::Function)
        );
        let opencode = model_option(ChatProviderId::Opencode, "gpt-6-luna");
        assert_eq!(
            resolve_web_search_tool(
                true,
                ChatProviderId::Opencode,
                WebSearchProviderId::Native,
                &opencode
            ),
            Some(WebSearchTool::Native)
        );
        // A tool-only model never gets native search.
        let deepseek = model_option(ChatProviderId::Opencode, "deepseek-v4-pro");
        assert_eq!(
            resolve_web_search_tool(
                true,
                ChatProviderId::Opencode,
                WebSearchProviderId::Native,
                &deepseek
            ),
            Some(WebSearchTool::Function)
        );
        assert_eq!(
            resolve_web_search_tool(
                false,
                ChatProviderId::Openai,
                WebSearchProviderId::Openai,
                &openai
            ),
            None
        );
    }

    #[test]
    fn web_search_function_definition_matches_the_source() {
        let tool = web_search_function_tool();
        let json = tool.to_responses_json();
        assert_eq!(json["type"], "function");
        assert_eq!(json["name"], "web_search");
        assert_eq!(json["parameters"]["required"], json!(["query"]));
        assert_eq!(json["parameters"]["additionalProperties"], false);
        assert_eq!(
            tool.to_chat_completions_json().map(|v| v["type"].clone()),
            Some(json!("function"))
        );
    }

    #[test]
    fn chat_completions_body_uses_system_message_and_max_tokens() {
        let glm = model_option(ChatProviderId::Opencode, "glm-5.3");
        let params = params_for(&glm, "low");
        let messages = sanitize_messages(&[json!({
            "role": "user",
            "content": [
                { "type": "input_text", "text": "look" },
                { "type": "input_image", "image_url": "data:image/png;base64,AA" }
            ]
        })]);
        let body = build_request_body(&BodyOptions {
            family: RequestFamily::ChatCompletions,
            model: "glm-5.3",
            messages: &messages,
            params: &params,
            tools: &[ToolDefinition::function(
                "t",
                None::<String>,
                json!({ "type": "object" }),
            )],
            stream: true,
            max_output_tokens: Some(64),
            parallel_tool_calls: None,
            truncation: None,
            json_response_format: true,
        });
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["content"][1]["type"], "image_url");
        assert_eq!(
            body["messages"][1]["content"][1]["image_url"]["url"],
            "data:image/png;base64,AA"
        );
        assert_eq!(body["reasoning_effort"], "low");
        assert_eq!(body["max_tokens"], 64);
        assert_eq!(body["response_format"], json!({ "type": "json_object" }));
        assert_eq!(body["stream"], true);
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn messages_body_splits_data_urls_and_maps_tools() {
        let claude = model_option(ChatProviderId::Opencode, "claude-haiku-5-5");
        let params = params_for(&claude, "low");
        let messages = sanitize_messages(&[json!({
            "role": "user",
            "content": [
                { "type": "input_text", "text": "look" },
                { "type": "input_image", "image_url": "data:image/jpeg;base64,ZZ" }
            ]
        })]);
        let body = build_request_body(&BodyOptions {
            family: RequestFamily::Messages,
            model: "claude-haiku-5-5",
            messages: &messages,
            params: &params,
            tools: &[ToolDefinition::function(
                "t",
                Some("d"),
                json!({ "type": "object" }),
            )],
            stream: false,
            max_output_tokens: None,
            parallel_tool_calls: None,
            truncation: None,
            json_response_format: false,
        });
        assert_eq!(body["system"], COVENANT_INSTRUCTIONS);
        assert_eq!(
            body["messages"][0]["content"][1]["source"],
            json!({ "type": "base64", "media_type": "image/jpeg", "data": "ZZ" })
        );
        assert_eq!(
            body["tools"][0]["input_schema"],
            json!({ "type": "object" })
        );
        assert_eq!(body["max_tokens"], 4096);
        assert!(body.get("temperature").is_none());
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn generate_content_body_uses_gemini_shapes() {
        let gemini = model_option(ChatProviderId::Opencode, "gemini-4-argon");
        let params = params_for(&gemini, "low");
        let messages = sanitize_messages(&[
            json!({ "role": "system", "content": "be terse" }),
            json!({ "role": "assistant", "content": "hello" }),
            json!({
                "role": "user",
                "content": [
                    { "type": "input_text", "text": "look" },
                    { "type": "input_image", "image_url": "data:image/png;base64,AA" }
                ]
            }),
        ]);
        let body = build_request_body(&BodyOptions {
            family: RequestFamily::GenerateContent,
            model: "gemini-4-argon",
            messages: &messages,
            params: &params,
            tools: &[ToolDefinition::NativeWebSearch],
            stream: false,
            max_output_tokens: Some(128),
            parallel_tool_calls: None,
            truncation: None,
            json_response_format: false,
        });
        assert_eq!(body["contents"][0]["role"], "model");
        assert_eq!(
            body["contents"][1]["parts"][1]["inline_data"]["mime_type"],
            "image/png"
        );
        assert_eq!(
            body["systemInstruction"]["parts"][0]["text"],
            COVENANT_INSTRUCTIONS
        );
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 128);
        assert_eq!(body["tools"][0], json!({ "google_search": {} }));
    }

    #[test]
    fn request_family_follows_the_catalog_and_endpoints_are_appended() {
        let luna = model_option(ChatProviderId::Opencode, "gpt-6-luna");
        assert_eq!(
            request_family(ChatProviderId::Opencode, &luna),
            RequestFamily::Responses
        );
        let glm = model_option(ChatProviderId::Opencode, "glm-5.3");
        assert_eq!(
            request_family(ChatProviderId::Opencode, &glm),
            RequestFamily::ChatCompletions
        );
        assert_eq!(
            request_family(ChatProviderId::Openai, &glm),
            RequestFamily::Responses
        );
        assert_eq!(
            endpoint_url(
                "https://opencode.ai/x/openai/v1/",
                RequestFamily::ChatCompletions
            ),
            "https://opencode.ai/x/openai/v1/chat/completions"
        );
    }

    #[test]
    fn opencode_plan_is_available_for_the_provider_context_base() {
        // Guards the URL used by `provider::resolve_chat_provider`.
        let base = crate::provider::opencode_base_url(OpenCodePlan::Go);
        assert!(base.ends_with("/inference/go/openai/v1"));
    }
}
