//! MCP server model, matching `src/shared/mcp/mcp.ts`, plus the pure half of
//! `src/main/services/mcpClient.ts` (normalizers, endpoint resolution, schema
//! sanitizing, error cleaning and JSON-RPC envelope parsing).
//!
//! The transport itself lives in the `covenant-mcp` crate; this module only
//! owns the persisted shape and everything that can be decided without I/O, so
//! it stays testable without a server.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;
use uuid::Uuid;

/// Protocol version sent by `initialize`.
pub const DEFAULT_MCP_PROTOCOL_VERSION: &str = "2024-11-05";
/// Default JSON-RPC request timeout (30 s).
pub const DEFAULT_MCP_TIMEOUT_MS: u64 = 30_000;
/// Free-form error bodies are shortened to this many characters.
pub const MAX_MCP_ERROR_BODY_LENGTH: usize = 400;
/// Alias kept for callers that only know the exported name from the audit.
pub const MCP_ERROR_BODY_LIMIT_CHARS: usize = MAX_MCP_ERROR_BODY_LENGTH;
/// Max tool-call rounds in one chat turn (`MAX_MCP_TOOL_ROUNDS`).
pub const MCP_TOOL_ROUNDS: u8 = 5;
/// Parallel MCP tool calls per round (`mapWithConcurrencyResults`).
pub const MCP_PARALLEL_CALLS: usize = 4;
/// Tool results are displayed up to this length before truncation.
pub const MCP_RESULT_DISPLAY_LENGTH: usize = 1_200;

/// One HTTP header configured for a custom-header MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpHeader {
    pub name: String,
    pub value: String,
}

/// A tool advertised by an MCP server, with the user's per-tool toggle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTool {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<BTreeMap<String, serde_json::Value>>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Authentication mode for an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum McpAuth {
    #[serde(rename = "none")]
    #[default]
    None,
    #[serde(rename = "accessToken")]
    AccessToken { token: String },
    #[serde(rename = "customHeaders")]
    CustomHeaders { headers: Vec<McpHeader> },
}

/// A persisted MCP server entry (`config.mcpServers[]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServer {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub auth: McpAuth,
    #[serde(default)]
    pub tools: Vec<McpTool>,
    /// Append the ` (server)` suffix to tool names exposed to the model.
    #[serde(default = "default_true")]
    pub append_mcp_suffix: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

fn default_true() -> bool {
    true
}

impl McpServer {
    /// A freshly added server, before the first `tools/list`.
    pub fn new(id: impl Into<String>, name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            url: url.into(),
            description: String::new(),
            active: false,
            auth: McpAuth::None,
            tools: Vec::new(),
            append_mcp_suffix: true,
            last_synced_at: None,
            last_error: None,
        }
    }

    /// Tools the model is allowed to call.
    pub fn enabled_tools(&self) -> impl Iterator<Item = &McpTool> {
        self.tools.iter().filter(|tool| tool.enabled)
    }

    /// Headers to attach to every JSON-RPC request.
    pub fn request_headers(&self) -> Vec<(String, String)> {
        match &self.auth {
            McpAuth::None => Vec::new(),
            McpAuth::AccessToken { token } => {
                vec![("Authorization".to_string(), format!("Bearer {token}"))]
            }
            McpAuth::CustomHeaders { headers } => headers
                .iter()
                .map(|header| (header.name.clone(), header.value.clone()))
                .collect(),
        }
    }
}

// ---------------------------------------------------------------------------
// Stored normalization (§2.7)
// ---------------------------------------------------------------------------

fn trimmed_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Keeps only headers with a non-empty (trimmed) name; names and values are
/// trimmed.
pub fn normalize_mcp_headers(raw_headers: Option<&Value>) -> Vec<McpHeader> {
    let Some(items) = raw_headers.and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut headers = Vec::new();
    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let value = object
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        headers.push(McpHeader {
            name: name.to_owned(),
            value: value.to_owned(),
        });
    }

    headers
}

/// Normalizes the auth union: unknown modes become [`McpAuth::None`], tokens
/// are trimmed (and kept even when empty, as in TS).
pub fn normalize_mcp_auth(raw_auth: Option<&Value>) -> McpAuth {
    let Some(object) = raw_auth.and_then(Value::as_object) else {
        return McpAuth::None;
    };

    match object.get("type").and_then(Value::as_str) {
        Some("accessToken") => McpAuth::AccessToken {
            token: object
                .get("token")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default()
                .to_owned(),
        },
        Some("customHeaders") => McpAuth::CustomHeaders {
            headers: normalize_mcp_headers(object.get("headers")),
        },
        _ => McpAuth::None,
    }
}

fn schema_from_value(value: &Value) -> Option<BTreeMap<String, Value>> {
    value.as_object().map(|object| {
        object
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    })
}

/// Keeps tools with a non-empty (trimmed) name, defaults `enabled` to `true`
/// and preserves object-shaped input schemas.
pub fn normalize_mcp_tools(raw_tools: Option<&Value>) -> Vec<McpTool> {
    let Some(items) = raw_tools.and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut tools = Vec::new();
    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let description = object
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let input_schema = object.get("inputSchema").and_then(schema_from_value);
        let enabled = match object.get("enabled") {
            Some(Value::Bool(value)) => *value,
            _ => true,
        };
        tools.push(McpTool {
            name: name.to_owned(),
            description,
            input_schema,
            enabled,
        });
    }

    tools
}

fn epoch_ms(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|value| value.is_finite())
                .map(|value| value.round() as i64)
        }),
        _ => None,
    }
}

/// Normalizes one stored server payload. `name` and `url` are required
/// (trimmed); a missing id is replaced by a UUID v4.
pub fn normalize_stored_mcp_server(raw_server: Value) -> Option<McpServer> {
    let Value::Object(object) = raw_server else {
        return None;
    };

    let name = object
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let url = object
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if name.is_empty() || url.is_empty() {
        return None;
    }

    let id = trimmed_string(object.get("id")).unwrap_or_else(|| Uuid::new_v4().to_string());
    let description = object
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let active = matches!(object.get("active"), Some(Value::Bool(true)));
    let append_mcp_suffix = match object.get("appendMcpSuffix") {
        Some(Value::Bool(value)) => *value,
        _ => true,
    };

    Some(McpServer {
        id,
        name,
        url,
        description,
        active,
        auth: normalize_mcp_auth(object.get("auth")),
        tools: normalize_mcp_tools(object.get("tools")),
        append_mcp_suffix,
        last_synced_at: epoch_ms(object.get("lastSyncedAt")),
        last_error: trimmed_string(object.get("lastError")),
    })
}

/// Normalizes a stored server list (the raw `config.mcpServers` value),
/// dropping invalid entries. Non-array input yields an empty list.
pub fn normalize_stored_mcp_servers(raw_servers: Option<&Value>) -> Vec<McpServer> {
    let Some(items) = raw_servers.and_then(Value::as_array) else {
        return Vec::new();
    };

    items
        .iter()
        .filter_map(|item| normalize_stored_mcp_server(item.clone()))
        .collect()
}

// ---------------------------------------------------------------------------
// Transport helpers (pure)
// ---------------------------------------------------------------------------

/// Resolves the JSON-RPC endpoint: unless the URL already ends in `/mcp`, the
/// path gets `/mcp` appended (a trailing slash is respected).
///
/// Unparseable URLs are returned unchanged so callers can surface a transport
/// error with the original string.
pub fn resolve_mcp_endpoint_url(raw_url: &str, append_mcp_suffix: bool) -> String {
    let Ok(mut parsed) = Url::parse(raw_url) else {
        return raw_url.to_owned();
    };

    if !append_mcp_suffix {
        return parsed.to_string();
    }
    if parsed.path().ends_with("/mcp") {
        return parsed.to_string();
    }

    let path = parsed.path().to_owned();
    let next_path = if path.ends_with('/') {
        format!("{path}mcp")
    } else {
        format!("{path}/mcp")
    };
    parsed.set_path(&next_path);
    parsed.to_string()
}

/// Builds an endpoint from an origin and a path, then applies the `/mcp`
/// suffix rule of [`resolve_mcp_endpoint_url`].
///
/// `resolve_mcp_endpoint_url_parts("https://example.com", "/api/")` yields
/// `https://example.com/api/mcp`.
pub fn resolve_mcp_endpoint_url_parts(base: &str, path: &str) -> String {
    let origin = base.trim().trim_end_matches('/');
    let path = path.trim();
    if path.is_empty() {
        return resolve_mcp_endpoint_url(origin, true);
    }
    let suffix = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    resolve_mcp_endpoint_url(&format!("{origin}{suffix}"), true)
}

/// Keeps `[A-Za-z0-9_]` and replaces everything else with `_`; an empty
/// result becomes `tool`.
pub fn normalize_mcp_tool_name_segment(value: &str) -> String {
    let normalized: String = value
        .trim()
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect();
    if normalized.is_empty() {
        "tool".to_owned()
    } else {
        normalized
    }
}

/// Sanitizes an MCP JSON input schema for the model: drops metadata keywords
/// and guarantees `type: "object"`, `properties: {}` and
/// `additionalProperties: true`.
pub fn sanitize_tool_schema(
    input_schema: Option<&BTreeMap<String, Value>>,
) -> BTreeMap<String, Value> {
    let mut schema = input_schema.cloned().unwrap_or_default();

    for keyword in ["$schema", "$id", "title", "definitions"] {
        schema.remove(keyword);
    }
    if !matches!(schema.get("type"), Some(Value::String(_))) {
        schema.insert("type".to_owned(), Value::String("object".to_owned()));
    }
    if !matches!(schema.get("properties"), Some(Value::Object(_))) {
        schema.insert("properties".to_owned(), Value::Object(Map::new()));
    }
    if !matches!(
        schema.get("additionalProperties"),
        Some(Value::Bool(_)) | Some(Value::Object(_))
    ) {
        schema.insert("additionalProperties".to_owned(), Value::Bool(true));
    }

    schema
}

/// Turns an HTTP error body into a user-facing message: JSON-RPC error
/// messages win, HTML pages (usually a firewall / Cloudflare block) get an
/// actionable explanation, and anything else is trimmed to
/// [`MAX_MCP_ERROR_BODY_LENGTH`] characters.
pub fn clean_mcp_error(body: &str, status: u16) -> String {
    let trimmed = body.trim();

    if trimmed.starts_with('{') {
        if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(trimmed) {
            if let Some(message) = object
                .get("error")
                .and_then(Value::as_object)
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .filter(|message| !message.is_empty())
            {
                return format!("MCP error: {message}");
            }
        }
    }

    let lowered = trimmed.to_ascii_lowercase();
    if lowered.starts_with("<!doctype") || lowered.starts_with("<html") {
        let blocked_by = if lowered.contains("cloudflare") {
            " (Cloudflare)"
        } else {
            ""
        };
        return format!(
            "MCP request was blocked{blocked_by} with status {status}. The server or a proxy \
             returned an HTML page instead of JSON, which usually means the request was denied \
             by a firewall or needs a different proxy/authentication."
        );
    }

    if trimmed.is_empty() {
        return format!("MCP request failed with status {status}.");
    }

    if trimmed.chars().count() > MAX_MCP_ERROR_BODY_LENGTH {
        let mut shortened: String = trimmed.chars().take(MAX_MCP_ERROR_BODY_LENGTH).collect();
        shortened.push('…');
        return shortened;
    }

    trimmed.to_owned()
}

/// One JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct JsonRpcError {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcError {
    /// The message, ignoring empty strings (the TS side checks truthiness).
    pub fn message_text(&self) -> Option<&str> {
        self.message
            .as_deref()
            .filter(|message| !message.is_empty())
    }
}

/// A parsed JSON-RPC response envelope.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct JsonRpcEnvelope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jsonrpc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcEnvelope {
    fn from_map(mut map: Map<String, Value>) -> Self {
        let id = map.remove("id");
        let result = map.remove("result");
        let error = map
            .remove("error")
            .and_then(|value| serde_json::from_value::<JsonRpcError>(value).ok());
        let jsonrpc = map
            .remove("jsonrpc")
            .and_then(|value| value.as_str().map(str::to_owned));

        Self {
            jsonrpc,
            id,
            result,
            error,
        }
    }

    /// Whether this envelope answers `request_id`.
    pub fn id_matches(&self, request_id: &str) -> bool {
        matches!(self.id.as_ref().and_then(Value::as_str), Some(id) if id == request_id)
    }

    /// The JSON-RPC error message, when the server reported one.
    pub fn error_message(&self) -> Option<&str> {
        self.error.as_ref().and_then(JsonRpcError::message_text)
    }

    /// Resolves to the `result` value or the reported JSON-RPC error.
    pub fn into_result(self) -> Result<Value, McpError> {
        if let Some(message) = self.error_message() {
            return Err(McpError::Rpc(message.to_owned()));
        }
        Ok(self.result.unwrap_or(Value::Null))
    }
}

/// Errors produced while parsing an MCP response body. Message strings are
/// user-visible and match the TypeScript implementation verbatim.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum McpError {
    #[error("MCP server returned an empty response.")]
    EmptyResponse,
    #[error("MCP server returned an invalid JSON response.")]
    InvalidJson,
    #[error("MCP server returned no parseable events.")]
    NoParseableEvents,
    #[error("MCP error: {0}")]
    Rpc(String),
}

/// Parses an SSE body into `data:` payloads.
///
/// Lines are split on `\n` (a trailing `\r` is ignored), `data:` values lose
/// one leading space, multi-line payloads are joined with `\n`, a blank line
/// flushes the event and `[DONE]` flushes then drops itself.
pub fn parse_sse_data_events(text: &str) -> Vec<String> {
    let mut events = Vec::new();
    let mut data_lines: Vec<String> = Vec::new();

    let mut flush = |data_lines: &mut Vec<String>| {
        if !data_lines.is_empty() {
            events.push(data_lines.join("\n"));
            data_lines.clear();
        }
    };

    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            flush(&mut data_lines);
            continue;
        }
        if let Some(data) = line.strip_prefix("data:") {
            let value = data.strip_prefix(' ').unwrap_or(data);
            if value == "[DONE]" {
                flush(&mut data_lines);
                continue;
            }
            data_lines.push(value.to_owned());
        }
    }
    flush(&mut data_lines);

    events
}

/// Extracts the JSON-RPC envelope from a response body.
///
/// Bodies starting with `{` or `[` are parsed as JSON; anything else is parsed
/// as SSE. When several envelopes are present, the one answering `request_id`
/// wins, otherwise the last one is returned (streamable HTTP servers may emit
/// notifications before the response).
pub fn extract_jsonrpc_envelope(text: &str, request_id: &str) -> Result<JsonRpcEnvelope, McpError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(McpError::EmptyResponse);
    }

    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return match serde_json::from_str::<Value>(trimmed) {
            Ok(Value::Object(map)) => Ok(JsonRpcEnvelope::from_map(map)),
            _ => Err(McpError::InvalidJson),
        };
    }

    let mut last: Option<JsonRpcEnvelope> = None;
    for event in parse_sse_data_events(trimmed) {
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&event) else {
            continue;
        };
        let envelope = JsonRpcEnvelope::from_map(map);
        if envelope.id_matches(request_id) {
            return Ok(envelope);
        }
        last = Some(envelope);
    }

    last.ok_or(McpError::NoParseableEvents)
}

/// The function name exposed to the model for one MCP tool:
/// `mcp_<server>_<tool>`, plus ` (server name)` when the server keeps the
/// human-readable suffix enabled.
pub fn qualified_mcp_tool_name(server: &McpServer, tool: &McpTool) -> String {
    let qualified = format!(
        "mcp_{}_{}",
        normalize_mcp_tool_name_segment(&server.id),
        normalize_mcp_tool_name_segment(&tool.name)
    );

    if server.append_mcp_suffix {
        format!("{qualified} ({})", server.name.trim())
    } else {
        qualified
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_server(overrides: Value) -> McpServer {
        let Value::Object(overrides) = overrides else {
            return McpServer::new("server-1", "Test Server", "https://example.com/mcp");
        };
        let mut server = McpServer::new("server-1", "Test Server", "https://example.com/mcp");
        for (key, value) in overrides {
            match key.as_str() {
                "id" => server.id = value.as_str().unwrap_or_default().to_owned(),
                "name" => server.name = value.as_str().unwrap_or_default().to_owned(),
                "appendMcpSuffix" => server.append_mcp_suffix = value.as_bool().unwrap_or(true),
                _ => {}
            }
        }
        server
    }

    #[test]
    fn normalize_mcp_headers_returns_empty_for_non_arrays() {
        assert!(normalize_mcp_headers(None).is_empty());
        assert!(normalize_mcp_headers(Some(&json!("x"))).is_empty());
    }

    #[test]
    fn normalize_mcp_headers_trims_and_drops_nameless_headers() {
        let headers = normalize_mcp_headers(Some(&json!([
            { "name": " X-Api-Key ", "value": " secret " },
            { "name": "  ", "value": "ignored" },
            { "name": "Authorization", "value": "" }
        ])));
        assert_eq!(
            headers,
            vec![
                McpHeader {
                    name: "X-Api-Key".into(),
                    value: "secret".into()
                },
                McpHeader {
                    name: "Authorization".into(),
                    value: "".into()
                }
            ]
        );
    }

    #[test]
    fn normalize_mcp_auth_defaults_to_none() {
        assert_eq!(normalize_mcp_auth(None), McpAuth::None);
        assert_eq!(normalize_mcp_auth(Some(&json!("x"))), McpAuth::None);
        assert_eq!(
            serde_json::to_value(McpAuth::None).ok(),
            Some(json!({ "type": "none" }))
        );
    }

    #[test]
    fn normalize_mcp_auth_normalizes_access_tokens() {
        assert_eq!(
            normalize_mcp_auth(Some(&json!({ "type": "accessToken", "token": " tok " }))),
            McpAuth::AccessToken {
                token: "tok".into()
            }
        );
    }

    #[test]
    fn normalize_mcp_auth_normalizes_custom_headers() {
        assert_eq!(
            normalize_mcp_auth(Some(&json!({
                "type": "customHeaders",
                "headers": [{ "name": "X-Token", "value": "abc" }]
            }))),
            McpAuth::CustomHeaders {
                headers: vec![McpHeader {
                    name: "X-Token".into(),
                    value: "abc".into()
                }]
            }
        );
    }

    #[test]
    fn normalize_mcp_tools_returns_empty_for_non_arrays() {
        assert!(normalize_mcp_tools(None).is_empty());
    }

    #[test]
    fn normalize_mcp_tools_keeps_valid_tools_and_defaults_enabled() {
        let tools = normalize_mcp_tools(Some(&json!([
            { "name": " read_file ", "description": "Read a file", "inputSchema": { "type": "object" } },
            { "name": "  ", "description": "no name" },
            "not-an-object"
        ])));
        assert_eq!(
            tools,
            vec![McpTool {
                name: "read_file".into(),
                description: Some("Read a file".into()),
                input_schema: Some(BTreeMap::from([(
                    "type".to_owned(),
                    Value::String("object".into())
                )])),
                enabled: true,
            }]
        );
    }

    #[test]
    fn normalize_mcp_tools_preserves_explicit_enabled_flags() {
        let tools = normalize_mcp_tools(Some(&json!([{ "name": "x", "enabled": false }])));
        assert_eq!(tools.first().map(|tool| tool.enabled), Some(false));
    }

    #[test]
    fn normalize_stored_mcp_server_rejects_missing_name_or_url() {
        assert_eq!(normalize_stored_mcp_server(Value::Null), None);
        assert_eq!(normalize_stored_mcp_server(json!({ "name": "x" })), None);
        assert_eq!(
            normalize_stored_mcp_server(json!({ "url": "http://x" })),
            None
        );
    }

    #[test]
    fn normalize_stored_mcp_server_generates_an_id() {
        let server =
            normalize_stored_mcp_server(json!({ "name": "Tools", "url": " http://mcp.local " }))
                .unwrap_or_else(|| panic!("server should normalize"));
        assert!(!server.id.is_empty());
        assert_eq!(server.name, "Tools");
        assert_eq!(server.url, "http://mcp.local");
        assert!(!server.active);
        assert!(server.tools.is_empty());
        assert_eq!(server.auth, McpAuth::None);
        assert!(server.append_mcp_suffix);
    }

    #[test]
    fn normalize_stored_mcp_server_normalizes_nested_auth_and_tools() {
        let server = normalize_stored_mcp_server(json!({
            "id": "s1",
            "name": "Tools",
            "url": "http://mcp.local",
            "auth": { "type": "accessToken", "token": "abc" },
            "tools": [{ "name": "t", "description": "d", "enabled": true }]
        }))
        .unwrap_or_else(|| panic!("server should normalize"));
        assert_eq!(
            server.auth,
            McpAuth::AccessToken {
                token: "abc".into()
            }
        );
        assert_eq!(server.tools.first().map(|tool| tool.enabled), Some(true));
    }

    #[test]
    fn normalize_stored_mcp_server_keeps_sync_metadata_and_flags() {
        let server = normalize_stored_mcp_server(json!({
            "id": " s1 ",
            "name": "Tools",
            "url": "http://mcp.local",
            "active": true,
            "appendMcpSuffix": false,
            "lastSyncedAt": 1_700_000_000_000_i64,
            "lastError": "  boom  "
        }))
        .unwrap_or_else(|| panic!("server should normalize"));
        assert_eq!(server.id, "s1");
        assert!(server.active);
        assert!(!server.append_mcp_suffix);
        assert_eq!(server.last_synced_at, Some(1_700_000_000_000));
        assert_eq!(server.last_error.as_deref(), Some("boom"));
    }

    #[test]
    fn normalize_stored_mcp_servers_filters_invalid_entries() {
        assert!(normalize_stored_mcp_servers(None).is_empty());
        assert!(normalize_stored_mcp_servers(Some(&json!({}))).is_empty());
        let servers = normalize_stored_mcp_servers(Some(&json!([
            { "name": "ok", "url": "http://ok" },
            { "name": "bad" },
        ])));
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "ok");
    }

    #[test]
    fn resolve_endpoint_appends_mcp_when_missing() {
        assert_eq!(
            resolve_mcp_endpoint_url("https://example.com", true),
            "https://example.com/mcp"
        );
    }

    #[test]
    fn resolve_endpoint_keeps_an_existing_mcp_suffix() {
        assert_eq!(
            resolve_mcp_endpoint_url("https://example.com/mcp", true),
            "https://example.com/mcp"
        );
    }

    #[test]
    fn resolve_endpoint_handles_a_trailing_slash() {
        assert_eq!(
            resolve_mcp_endpoint_url("https://example.com/api/", true),
            "https://example.com/api/mcp"
        );
    }

    #[test]
    fn resolve_endpoint_respects_the_suffix_flag() {
        assert_eq!(
            resolve_mcp_endpoint_url("https://example.com/custom/endpoint", false),
            "https://example.com/custom/endpoint"
        );
        assert_eq!(
            resolve_mcp_endpoint_url("not a url", true),
            "not a url",
            "unparseable URLs are returned unchanged"
        );
    }

    #[test]
    fn resolve_endpoint_parts_joins_the_path() {
        assert_eq!(
            resolve_mcp_endpoint_url_parts("https://example.com/", "/api/"),
            "https://example.com/api/mcp"
        );
    }

    #[test]
    fn tool_name_segment_replaces_invalid_characters() {
        assert_eq!(
            normalize_mcp_tool_name_segment("my tool-name!"),
            "my_tool_name_"
        );
    }

    #[test]
    fn tool_name_segment_falls_back_to_tool() {
        assert_eq!(normalize_mcp_tool_name_segment("   "), "tool");
    }

    #[test]
    fn sanitize_tool_schema_defaults_to_an_open_object() {
        assert_eq!(
            serde_json::to_value(sanitize_tool_schema(None)).ok(),
            Some(json!({ "type": "object", "properties": {}, "additionalProperties": true }))
        );
    }

    #[test]
    fn sanitize_tool_schema_strips_metadata_and_fills_required_keys() {
        let schema = sanitize_tool_schema(Some(&BTreeMap::from([
            (
                "$schema".to_owned(),
                Value::String("https://json-schema.org/draft/2020-12/schema".into()),
            ),
            ("$id".to_owned(), Value::String("x".into())),
            ("title".to_owned(), Value::String("Foo".into())),
            ("definitions".to_owned(), Value::Object(Map::new())),
            ("type".to_owned(), Value::String("object".into())),
            (
                "properties".to_owned(),
                json!({ "name": { "type": "string" } }),
            ),
        ])));

        assert!(!schema.contains_key("$schema"));
        assert!(!schema.contains_key("$id"));
        assert!(!schema.contains_key("title"));
        assert!(!schema.contains_key("definitions"));
        assert_eq!(schema.get("type"), Some(&Value::String("object".into())));
        assert_eq!(
            schema.get("properties"),
            Some(&json!({ "name": { "type": "string" } }))
        );
        assert_eq!(schema.get("additionalProperties"), Some(&Value::Bool(true)));
    }

    #[test]
    fn sanitize_tool_schema_fills_missing_type_and_properties() {
        let schema = sanitize_tool_schema(Some(&BTreeMap::from([(
            "foo".to_owned(),
            Value::String("bar".into()),
        )])));
        assert_eq!(schema.get("type"), Some(&Value::String("object".into())));
        assert_eq!(schema.get("properties"), Some(&Value::Object(Map::new())));
    }

    #[test]
    fn clean_error_keeps_jsonrpc_messages() {
        assert_eq!(
            clean_mcp_error(
                r#"{"jsonrpc":"2.0","id":"1","error":{"code":-32601,"message":"Method not found"}}"#,
                200
            ),
            "MCP error: Method not found"
        );
    }

    #[test]
    fn clean_error_explains_html_blocks_and_cloudflare() {
        let cloudflare = clean_mcp_error(
            "<!DOCTYPE html><html><body>Attention Required! | Cloudflare</body></html>",
            403,
        );
        assert!(cloudflare.contains("blocked (Cloudflare) with status 403."));
        assert!(cloudflare.contains("returned an HTML page instead of JSON"));

        let generic = clean_mcp_error("<html>nope</html>", 502);
        assert!(generic.contains("blocked with status 502."));
    }

    #[test]
    fn clean_error_truncates_free_form_bodies() {
        let body = "x".repeat(MAX_MCP_ERROR_BODY_LENGTH + 20);
        let cleaned = clean_mcp_error(&body, 500);
        assert_eq!(cleaned.chars().count(), MAX_MCP_ERROR_BODY_LENGTH + 1);
        assert!(cleaned.ends_with('…'));
    }

    #[test]
    fn clean_error_falls_back_to_the_status() {
        assert_eq!(
            clean_mcp_error("   ", 404),
            "MCP request failed with status 404."
        );
    }

    #[test]
    fn sse_parser_joins_multiline_data_and_drops_done() {
        let events = parse_sse_data_events("data: {\"a\":\ndata: 1}\n\ndata: [DONE]\n\n");
        assert_eq!(events, vec!["{\"a\":\n1}".to_owned()]);
    }

    #[test]
    fn sse_parser_handles_crlf() {
        let events = parse_sse_data_events("event: message\r\ndata: {\"ok\":true}\r\n\r\n");
        assert_eq!(events, vec!["{\"ok\":true}".to_owned()]);
    }

    #[test]
    fn extract_envelope_parses_plain_json() {
        let envelope =
            extract_jsonrpc_envelope(r#"{"jsonrpc":"2.0","id":"1","result":{"tools":[]}}"#, "1")
                .unwrap_or_else(|error| panic!("envelope should parse: {error}"));
        assert_eq!(envelope.result, Some(json!({ "tools": [] })));
        assert!(envelope.error.is_none());
    }

    #[test]
    fn extract_envelope_parses_sse_and_matches_the_request_id() {
        let body = concat!(
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":\"other\",\"result\":{\"stale\":true}}\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":\"req-1\",\"result\":{\"fresh\":true}}\n\n"
        );
        let envelope =
            extract_jsonrpc_envelope(body, "req-1").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(envelope.result, Some(json!({ "fresh": true })));
    }

    #[test]
    fn extract_envelope_falls_back_to_the_last_event() {
        let body = concat!(
            "data: {\"jsonrpc\":\"2.0\",\"id\":\"a\",\"result\":1}\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":\"b\",\"result\":2}\n\n"
        );
        let envelope =
            extract_jsonrpc_envelope(body, "missing").unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(envelope.result, Some(json!(2)));
    }

    #[test]
    fn extract_envelope_rejects_empty_and_invalid_bodies() {
        assert_eq!(
            extract_jsonrpc_envelope("", "1"),
            Err(McpError::EmptyResponse)
        );
        assert_eq!(
            extract_jsonrpc_envelope("   ", "1"),
            Err(McpError::EmptyResponse)
        );
        assert_eq!(
            extract_jsonrpc_envelope("{not json", "1"),
            Err(McpError::InvalidJson)
        );
    }

    #[test]
    fn extract_envelope_requires_a_parseable_event() {
        assert_eq!(
            extract_jsonrpc_envelope("event: ping\n\n", "1"),
            Err(McpError::NoParseableEvents)
        );
    }

    #[test]
    fn envelope_reports_jsonrpc_errors() {
        let envelope = extract_jsonrpc_envelope(
            r#"{"jsonrpc":"2.0","id":"1","error":{"code":-32601,"message":"Method not found"}}"#,
            "1",
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(envelope.error_message(), Some("Method not found"));
        assert_eq!(
            envelope.into_result(),
            Err(McpError::Rpc("Method not found".into()))
        );
    }

    #[test]
    fn envelope_result_is_returned_verbatim() {
        let envelope = extract_jsonrpc_envelope(r#"{"id":"1","result":null}"#, "1")
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(envelope.into_result(), Ok(Value::Null));
    }

    #[test]
    fn qualified_tool_name_appends_the_server_suffix() {
        let server = test_server(json!({}));
        let tool = McpTool {
            name: "list files".into(),
            description: None,
            input_schema: None,
            enabled: true,
        };
        assert_eq!(
            qualified_mcp_tool_name(&server, &tool),
            "mcp_server_1_list_files (Test Server)"
        );
    }

    #[test]
    fn qualified_tool_name_drops_the_suffix_when_disabled() {
        let server = test_server(json!({ "appendMcpSuffix": false }));
        let tool = McpTool {
            name: "list_files".into(),
            description: None,
            input_schema: None,
            enabled: true,
        };
        assert_eq!(
            qualified_mcp_tool_name(&server, &tool),
            "mcp_server_1_list_files"
        );
    }
}
