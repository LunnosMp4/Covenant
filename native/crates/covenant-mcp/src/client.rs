//! MCP JSON-RPC client over streamable HTTP.
//!
//! Ported from `src/main/services/mcpClient.ts`. The wire behaviour is
//! normative (`docs/rust-port/02-business-core-audit.md` §3.8):
//!
//! * `POST <url>[+/mcp]` with `Content-Type`, `Accept`, `User-Agent`, auth and
//!   the cached `mcp-session-id`;
//! * `initialize` (`2024-11-05`, empty capabilities, `Covenant/<version>`)
//!   followed by `notifications/initialized` (5 s, failures ignored);
//! * plain JSON or SSE responses, with the envelope answering our request id
//!   preferred over the last one;
//! * one retry after a 400/404/410 when a session existed (re-initialize and
//!   retry with the fresh session id);
//! * user-visible errors come from [`covenant_core::mcp::clean_mcp_error`].

use std::collections::HashMap;
use std::sync::Arc;

use covenant_core::mcp::{
    clean_mcp_error, extract_jsonrpc_envelope, normalize_mcp_tools, resolve_mcp_endpoint_url,
    McpAuth, McpError, McpServer, McpTool, DEFAULT_MCP_PROTOCOL_VERSION, DEFAULT_MCP_TIMEOUT_MS,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::transport::{
    set_header, CancelToken, HttpRequest, HttpResponse, McpTransport, McpTransportError,
};

/// `notifications/initialized` timeout (`5 000` ms in the TS client).
pub const MCP_NOTIFICATION_TIMEOUT_MS: u64 = 5_000;

/// `clientInfo` sent by `initialize` and the `User-Agent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}

impl Default for ClientInfo {
    fn default() -> Self {
        Self {
            name: "Covenant".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }
}

/// Per-request options. The default timeout is
/// [`DEFAULT_MCP_TIMEOUT_MS`] (30 s); `cancel` forwards a caller abort.
#[derive(Debug, Clone, Default)]
pub struct RequestOptions {
    pub timeout_ms: Option<u64>,
    pub cancel: Option<CancelToken>,
}

impl RequestOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    pub fn with_cancel(mut self, cancel: CancelToken) -> Self {
        self.cancel = Some(cancel);
        self
    }

    fn effective_timeout_ms(&self) -> u64 {
        self.timeout_ms.unwrap_or(DEFAULT_MCP_TIMEOUT_MS)
    }

    fn cancel_token(&self) -> CancelToken {
        self.cancel.clone().unwrap_or_default()
    }
}

/// Client failures. Display strings are what the user sees (`MCP error: …`,
/// `MCP server returned an empty response.`, …).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum McpClientError {
    #[error(transparent)]
    Transport(#[from] McpTransportError),
    #[error(transparent)]
    Parse(#[from] McpError),
    /// `cleanMcpErrorText(body, status)`.
    #[error("{0}")]
    Http(String),
    /// A JSON-RPC error envelope.
    #[error("MCP error: {0}")]
    Rpc(String),
}

/// `callMcpTool`'s result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCallResult {
    pub content: String,
    pub is_error: bool,
}

/// Per-server session cache + JSON-RPC exchange.
pub struct McpClient {
    transport: Arc<dyn McpTransport>,
    client_info: ClientInfo,
    sessions: Mutex<HashMap<String, String>>,
}

impl McpClient {
    pub fn new(transport: Arc<dyn McpTransport>) -> Self {
        Self::with_client_info(transport, ClientInfo::default())
    }

    pub fn with_client_info(transport: Arc<dyn McpTransport>, client_info: ClientInfo) -> Self {
        Self {
            transport,
            client_info,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn client_info(&self) -> &ClientInfo {
        &self.client_info
    }

    /// The cached `mcp-session-id` for a server.
    pub fn session_id(&self, server_id: &str) -> Option<String> {
        self.sessions.lock().get(server_id).cloned()
    }

    /// Drops the cached session (`forgetMcpSession`).
    pub fn forget_session(&self, server_id: &str) -> Option<String> {
        self.sessions.lock().remove(server_id)
    }

    /// `initialize` + `notifications/initialized` (the notification failure is
    /// ignored, as in the TS client).
    pub async fn initialize(
        &self,
        server: &McpServer,
        options: &RequestOptions,
    ) -> Result<Value, McpClientError> {
        let params = json!({
            "protocolVersion": DEFAULT_MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": self.client_info.name,
                "version": self.client_info.version,
            },
        });
        let result = self
            .send_request_with_retry(server, "initialize", Some(params), options)
            .await?;
        self.send_notification(server, "notifications/initialized", None, options)
            .await;
        // `return result ?? {}` in the TS client.
        Ok(if result.is_null() { json!({}) } else { result })
    }

    /// `tools/list`, normalized (`name` trimmed, object `inputSchema` kept).
    pub async fn list_tools(
        &self,
        server: &McpServer,
        options: &RequestOptions,
    ) -> Result<Vec<McpTool>, McpClientError> {
        let result = self
            .send_request_with_retry(server, "tools/list", Some(json!({})), options)
            .await?;
        Ok(normalize_mcp_tools(result.get("tools")))
    }

    /// `refreshMcpServerTools`: initialize, list, merge the per-tool toggles.
    ///
    /// A tool that was already known keeps its `enabled` flag; when the server
    /// had no prior tools every discovered tool starts enabled, otherwise new
    /// tools start disabled (`existing?.enabled ?? !hadPriorTools`).
    /// `now_ms` is injected so the result is deterministic.
    pub async fn refresh_server(
        &self,
        server: &McpServer,
        now_ms: i64,
        options: &RequestOptions,
    ) -> Result<McpServer, McpClientError> {
        self.initialize(server, options).await?;
        let discovered = self.list_tools(server, options).await?;

        let had_prior_tools = !server.tools.is_empty();
        let previous: HashMap<&str, bool> = server
            .tools
            .iter()
            .map(|tool| (tool.name.as_str(), tool.enabled))
            .collect();
        let tools = discovered
            .into_iter()
            .map(|mut tool| {
                tool.enabled = previous
                    .get(tool.name.as_str())
                    .copied()
                    .unwrap_or(!had_prior_tools);
                tool
            })
            .collect();

        let mut refreshed = server.clone();
        refreshed.tools = tools;
        refreshed.last_synced_at = Some(now_ms);
        refreshed.last_error = None;
        Ok(refreshed)
    }

    /// `tools/call`. `raw_arguments` is the model's JSON string; invalid JSON
    /// falls back to `{ "input": <raw> }` (and empty input to `{}`).
    pub async fn call_tool(
        &self,
        server: &McpServer,
        tool_name: &str,
        raw_arguments: Option<&str>,
        options: &RequestOptions,
    ) -> Result<McpCallResult, McpClientError> {
        let arguments = parse_tool_arguments(raw_arguments);
        let result = self
            .send_request_with_retry(
                server,
                "tools/call",
                Some(json!({ "name": tool_name, "arguments": arguments })),
                options,
            )
            .await?;
        Ok(call_result_from_value(result))
    }

    fn endpoint(server: &McpServer) -> String {
        resolve_mcp_endpoint_url(&server.url, server.append_mcp_suffix)
    }

    fn build_headers(&self, server: &McpServer) -> Vec<(String, String)> {
        let mut headers = vec![
            (
                "Content-Type".to_owned(),
                "application/json".to_owned(),
            ),
            (
                "Accept".to_owned(),
                "application/json, text/event-stream".to_owned(),
            ),
            (
                "User-Agent".to_owned(),
                format!("{}/{}", self.client_info.name, self.client_info.version),
            ),
        ];

        match &server.auth {
            McpAuth::None => {}
            McpAuth::AccessToken { token } => {
                let token = token.trim();
                if !token.is_empty() {
                    set_header(
                        &mut headers,
                        "Authorization".to_owned(),
                        format!("Bearer {token}"),
                    );
                }
            }
            McpAuth::CustomHeaders { headers: custom } => {
                for header in custom {
                    let name = header.name.trim();
                    if !name.is_empty() {
                        set_header(&mut headers, name.to_owned(), header.value.trim().to_owned());
                    }
                }
            }
        }

        if let Some(session_id) = self.session_id(&server.id) {
            set_header(&mut headers, "mcp-session-id".to_owned(), session_id);
        }

        headers
    }

    fn build_body(method: &str, params: Option<&Value>, include_id: bool) -> (String, String) {
        let request_id = Uuid::new_v4().to_string();
        let mut body = Map::new();
        body.insert("jsonrpc".to_owned(), Value::String("2.0".to_owned()));
        body.insert("method".to_owned(), Value::String(method.to_owned()));
        if include_id {
            body.insert("id".to_owned(), Value::String(request_id.clone()));
        }
        if let Some(params) = params {
            body.insert("params".to_owned(), params.clone());
        }
        let body = serde_json::to_string(&Value::Object(body))
            .unwrap_or_else(|_| "{}".to_owned());
        (request_id, body)
    }

    async fn send_exchange(
        &self,
        server: &McpServer,
        method: &str,
        params: Option<&Value>,
        options: &RequestOptions,
    ) -> Result<(String, HttpResponse), McpClientError> {
        let (request_id, body) = Self::build_body(method, params, true);
        let request = HttpRequest {
            url: Self::endpoint(server),
            headers: self.build_headers(server),
            body,
            timeout_ms: options.effective_timeout_ms(),
        };
        let response = self.transport.post(request, options.cancel_token()).await?;

        // The response header wins even on an error status, exactly like
        // `sendMcpRaw` in the TS client.
        if let Some(session_id) = response.header("mcp-session-id") {
            if !session_id.is_empty() {
                self.sessions
                    .lock()
                    .insert(server.id.clone(), session_id.to_owned());
            }
        }

        Ok((request_id, response))
    }

    fn finish_exchange(
        request_id: &str,
        response: HttpResponse,
    ) -> Result<Value, McpClientError> {
        if !response.is_success() {
            return Err(McpClientError::Http(clean_mcp_error(
                &response.body,
                response.status,
            )));
        }

        let envelope = extract_jsonrpc_envelope(&response.body, request_id)?;
        if envelope.error.is_some() {
            let message = envelope.error_message().unwrap_or("MCP request failed.");
            return Err(McpClientError::Rpc(message.to_owned()));
        }
        Ok(envelope.result.unwrap_or(Value::Null))
    }

    /// One exchange without the stale-session retry (leaf of the call graph).
    async fn send_request_once(
        &self,
        server: &McpServer,
        method: &str,
        params: Option<&Value>,
        options: &RequestOptions,
    ) -> Result<Value, McpClientError> {
        let (request_id, response) = self.send_exchange(server, method, params, options).await?;
        Self::finish_exchange(&request_id, response)
    }

    async fn send_request_with_retry(
        &self,
        server: &McpServer,
        method: &str,
        params: Option<Value>,
        options: &RequestOptions,
    ) -> Result<Value, McpClientError> {
        let mut retried = false;
        loop {
            let (request_id, response) = self
                .send_exchange(server, method, params.as_ref(), options)
                .await?;

            let stale_session = !retried
                && matches!(response.status, 400 | 404 | 410)
                && self.session_id(&server.id).is_some();
            if stale_session {
                retried = true;
                self.forget_session(&server.id);

                // Re-initialize without retrying again, then replay the request
                // with the fresh session id (the loop picks it up).
                let init_params = json!({
                    "protocolVersion": DEFAULT_MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": self.client_info.name,
                        "version": self.client_info.version,
                    },
                });
                self.send_request_once(server, "initialize", Some(&init_params), options)
                    .await?;
                self.send_notification(server, "notifications/initialized", None, options)
                    .await;
                continue;
            }

            return Self::finish_exchange(&request_id, response);
        }
    }

    /// Optional notification: 5 s timeout and every failure is swallowed.
    async fn send_notification(
        &self,
        server: &McpServer,
        method: &str,
        params: Option<&Value>,
        options: &RequestOptions,
    ) {
        let (_, body) = Self::build_body(method, params, false);
        let request = HttpRequest {
            url: Self::endpoint(server),
            headers: self.build_headers(server),
            body,
            timeout_ms: MCP_NOTIFICATION_TIMEOUT_MS,
        };
        let _ = self
            .transport
            .post(request, options.cancel_token())
            .await;
    }
}

/// Parses the model's tool-call arguments. On invalid JSON the raw string is
/// wrapped as `{ "input": … }`; empty input becomes `{}`.
pub fn parse_tool_arguments(raw_arguments: Option<&str>) -> Value {
    match raw_arguments {
        Some(raw) if !raw.trim().is_empty() => {
            serde_json::from_str(raw).unwrap_or_else(|_| json!({ "input": raw }))
        }
        _ => json!({}),
    }
}

/// `parseMcpToolResultContent`: the text a tool result carries.
pub fn parse_tool_result_content(result: &Value) -> String {
    match result {
        Value::String(text) => text.clone(),
        Value::Object(object) => {
            let content = object.get("content");
            if let Some(Value::String(text)) = content {
                return text.clone();
            }
            if let Some(Value::Array(parts)) = content {
                let segments: Vec<&str> = parts
                    .iter()
                    .filter_map(|part| match part {
                        Value::String(text) => Some(text.as_str()),
                        Value::Object(part) => {
                            let text = if part.get("type").and_then(Value::as_str) == Some("text") {
                                part.get("text").and_then(Value::as_str)
                            } else {
                                None
                            };
                            text.or_else(|| part.get("content").and_then(Value::as_str))
                        }
                        _ => None,
                    })
                    .filter(|segment| !segment.is_empty())
                    .collect();
                if !segments.is_empty() {
                    return segments.join("\n");
                }
            }
            json_text(result)
        }
        _ => json_text(result),
    }
}

fn call_result_from_value(result: Value) -> McpCallResult {
    let Some(object) = result.as_object() else {
        return McpCallResult {
            content: parse_tool_result_content(&result),
            is_error: false,
        };
    };

    let is_error = matches!(object.get("isError"), Some(Value::Bool(true)));
    let content = match object.get("structuredContent") {
        Some(value) if !value.is_null() => json_text(value),
        _ => parse_tool_result_content(&result),
    };
    McpCallResult { content, is_error }
}

fn json_text(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{MockReply, MockTransport};

    fn test_server() -> McpServer {
        let mut server = McpServer::new("server-1", "Test Server", "https://example.com");
        server.active = true;
        server
    }

    fn tool(name: &str, enabled: bool) -> McpTool {
        McpTool {
            name: name.to_owned(),
            description: Some(format!("{name} description")),
            input_schema: None,
            enabled,
        }
    }

    fn session_reply(session: &str, result: Value) -> MockReply {
        MockReply::raw(
            200,
            vec![("mcp-session-id".to_owned(), session.to_owned())],
            json!({ "jsonrpc": "2.0", "id": "x", "result": result }).to_string(),
        )
    }

    fn client_with(replies: Vec<MockReply>) -> (McpClient, Arc<MockTransport>) {
        let transport = Arc::new(MockTransport::new(replies));
        (McpClient::new(transport.clone()), transport)
    }

    fn request_method(request: &crate::transport::RecordedRequest) -> String {
        request
            .json()
            .and_then(|body| body.get("method").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn initialize_sends_the_protocol_shape() {
        let (client, transport) = client_with(vec![
            MockReply::json(r#"{"jsonrpc":"2.0","id":"1","result":{}}"#),
            MockReply::empty(202),
        ]);

        let result = client
            .initialize(&test_server(), &RequestOptions::default())
            .await;
        assert!(result.is_ok());

        let requests = transport.requests();
        assert_eq!(requests.len(), 2);
        let body = requests[0].json().unwrap_or_default();
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["method"], "initialize");
        assert_eq!(body["params"]["protocolVersion"], "2024-11-05");
        assert_eq!(body["params"]["capabilities"], json!({}));
        assert_eq!(body["params"]["clientInfo"]["name"], "Covenant");
        assert_eq!(
            body["params"]["clientInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );
        assert!(body.get("id").is_some());
    }

    #[tokio::test]
    async fn initialize_then_sends_the_initialized_notification() {
        let (client, transport) = client_with(vec![
            MockReply::json(r#"{"jsonrpc":"2.0","id":"1","result":{}}"#),
            MockReply::empty(202),
        ]);
        client
            .initialize(&test_server(), &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        let requests = transport.requests();
        assert_eq!(request_method(&requests[0]), "initialize");
        assert_eq!(request_method(&requests[1]), "notifications/initialized");
        let notification = requests[1].json().unwrap_or_default();
        assert!(notification.get("id").is_none());
        assert!(notification.get("params").is_none());
        assert_eq!(requests[1].timeout_ms, MCP_NOTIFICATION_TIMEOUT_MS);
    }

    #[tokio::test]
    async fn notification_failures_are_ignored() {
        let (client, _transport) = client_with(vec![
            MockReply::json(r#"{"jsonrpc":"2.0","id":"1","result":{"ok":true}}"#),
            MockReply::timeout(),
        ]);
        let result = client
            .initialize(&test_server(), &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(result, json!({ "ok": true }));
    }

    #[tokio::test]
    async fn endpoint_and_auth_headers_follow_the_server() {
        let mut server = test_server();
        server.url = "https://example.com/api/".to_owned();
        server.auth = McpAuth::AccessToken {
            token: "  secret-token  ".to_owned(),
        };
        let (client, transport) = client_with(vec![MockReply::json(
            r#"{"jsonrpc":"2.0","id":"1","result":{}}"#,
        )]);

        client
            .list_tools(&server, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        let request = &transport.requests()[0];
        assert_eq!(request.url, "https://example.com/api/mcp");
        assert_eq!(request.header("authorization"), Some("Bearer secret-token"));
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert_eq!(
            request.header("accept"),
            Some("application/json, text/event-stream")
        );
        let expected_user_agent = format!("Covenant/{}", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            request.header("user-agent"),
            Some(expected_user_agent.as_str())
        );
        assert_eq!(request.header("mcp-session-id"), None);
    }

    #[tokio::test]
    async fn custom_headers_are_trimmed_and_override_defaults() {
        let mut server = test_server();
        server.auth = McpAuth::CustomHeaders {
            headers: vec![
                covenant_core::mcp::McpHeader {
                    name: " X-Api-Key ".to_owned(),
                    value: " value ".to_owned(),
                },
                covenant_core::mcp::McpHeader {
                    name: "Accept".to_owned(),
                    value: "application/json".to_owned(),
                },
                covenant_core::mcp::McpHeader {
                    name: "  ".to_owned(),
                    value: "ignored".to_owned(),
                },
            ],
        };
        let (client, transport) = client_with(vec![MockReply::json(
            r#"{"jsonrpc":"2.0","id":"1","result":{"tools":[]}}"#,
        )]);

        client
            .list_tools(&server, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        let request = &transport.requests()[0];
        assert_eq!(request.header("x-api-key"), Some("value"));
        assert_eq!(request.header("accept"), Some("application/json"));
        assert_eq!(
            request
                .headers
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("accept"))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn session_id_is_captured_and_reused() {
        let (client, transport) = client_with(vec![
            MockReply::raw(
                200,
                vec![("mcp-session-id".to_owned(), "session-1".to_owned())],
                r#"{"jsonrpc":"2.0","id":"1","result":{}}"#,
            ),
            MockReply::empty(202),
            MockReply::json(r#"{"jsonrpc":"2.0","id":"1","result":{"tools":[]}}"#),
        ]);
        let server = test_server();
        client
            .initialize(&server, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        client
            .list_tools(&server, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        assert_eq!(client.session_id("server-1").as_deref(), Some("session-1"));
        let requests = transport.requests();
        assert_eq!(requests[0].header("mcp-session-id"), None);
        assert_eq!(requests[1].header("mcp-session-id"), Some("session-1"));
        assert_eq!(requests[2].header("mcp-session-id"), Some("session-1"));

        assert_eq!(
            client.forget_session("server-1").as_deref(),
            Some("session-1")
        );
        assert_eq!(client.session_id("server-1"), None);
    }

    #[tokio::test]
    async fn a_missing_session_header_keeps_the_cache() {
        let (client, _transport) = client_with(vec![
            MockReply::raw(
                200,
                vec![("mcp-session-id".to_owned(), "session-1".to_owned())],
                r#"{"jsonrpc":"2.0","id":"1","result":{}}"#,
            ),
            MockReply::empty(202),
            MockReply::json(r#"{"jsonrpc":"2.0","id":"1","result":{"tools":[]}}"#),
        ]);
        let server = test_server();
        client
            .initialize(&server, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        client
            .list_tools(&server, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(client.session_id("server-1").as_deref(), Some("session-1"));
    }

    #[tokio::test]
    async fn plain_json_responses_are_parsed() {
        let (client, _transport) = client_with(vec![MockReply::json(
            r#"{"jsonrpc":"2.0","id":"1","result":{"tools":[{"name":" read ","description":" d ","inputSchema":{"type":"object"}}]}}"#,
        )]);
        let tools = client
            .list_tools(&test_server(), &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "read");
        assert_eq!(tools[0].description.as_deref(), Some("d"));
        assert!(tools[0].input_schema.is_some());
        assert!(tools[0].enabled);
    }

    #[tokio::test]
    async fn sse_responses_are_parsed_and_the_matching_envelope_wins() {
        let transport = Arc::new(MockTransport::new(vec![MockReply::dynamic(|request| {
            let request_id = serde_json::from_str::<Value>(&request.body)
                .ok()
                .and_then(|body| body.get("id").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_default();
            let body = format!(
                concat!(
                    "event: message\n",
                    "data: {{\"jsonrpc\":\"2.0\",\"id\":\"stale\",\"result\":{{\"stale\":true}}}}\n\n",
                    "data: {{\"jsonrpc\":\"2.0\",\"id\":\"{}\",\"result\":{{\"fresh\":true}}}}\n\n"
                ),
                request_id
            );
            HttpResponse::new(
                200,
                vec![("content-type".to_owned(), "text/event-stream".to_owned())],
                body,
            )
        })]));
        let client = McpClient::new(transport);
        let result = client
            .send_request_with_retry(
                &test_server(),
                "tools/list",
                Some(json!({})),
                &RequestOptions::default(),
            )
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(result, json!({ "fresh": true }));
    }

    #[tokio::test]
    async fn empty_bodies_report_the_core_message() {
        let (client, _transport) =
            client_with(vec![MockReply::raw(200, Vec::new(), "  ")]);
        let error = client
            .list_tools(&test_server(), &RequestOptions::default())
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "MCP server returned an empty response."
        );
        assert!(matches!(error, McpClientError::Parse(McpError::EmptyResponse)));
    }

    #[tokio::test]
    async fn invalid_json_reports_the_core_message() {
        let (client, _transport) = client_with(vec![MockReply::json("{not json")]);
        let error = client
            .list_tools(&test_server(), &RequestOptions::default())
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "MCP server returned an invalid JSON response."
        );
    }

    #[tokio::test]
    async fn html_error_bodies_get_the_blocked_message() {
        let (client, _transport) = client_with(vec![MockReply::raw(
            403,
            Vec::new(),
            "<!DOCTYPE html><html><body>Attention Required! | Cloudflare</body></html>",
        )]);
        let error = client
            .list_tools(&test_server(), &RequestOptions::default())
            .await
            .unwrap_err();
        let message = error.to_string();
        assert!(matches!(error, McpClientError::Http(_)));
        assert!(message.contains("blocked (Cloudflare) with status 403."));
        assert!(message.contains("HTML page instead of JSON"));
    }

    #[tokio::test]
    async fn jsonrpc_errors_use_the_core_message() {
        let (client, _transport) = client_with(vec![MockReply::json(
            r#"{"jsonrpc":"2.0","id":"1","error":{"code":-32601,"message":"Method not found"}}"#,
        )]);
        let error = client
            .list_tools(&test_server(), &RequestOptions::default())
            .await
            .unwrap_err();
        assert_eq!(error, McpClientError::Rpc("Method not found".to_owned()));
        assert_eq!(error.to_string(), "MCP error: Method not found");
    }

    #[tokio::test]
    async fn jsonrpc_errors_without_a_message_still_fail() {
        let (client, _transport) = client_with(vec![MockReply::json(
            r#"{"jsonrpc":"2.0","id":"1","error":{"code":-32000}}"#,
        )]);
        let error = client
            .list_tools(&test_server(), &RequestOptions::default())
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "MCP error: MCP request failed.");
    }

    #[tokio::test]
    async fn a_stale_session_is_reinitialized_and_retried_once() {
        let (client, transport) = client_with(vec![
            MockReply::raw(
                200,
                vec![("mcp-session-id".to_owned(), "session-1".to_owned())],
                r#"{"jsonrpc":"2.0","id":"1","result":{}}"#,
            ),
            MockReply::empty(202),
            MockReply::raw(404, Vec::new(), "stale session"),
            session_reply("session-2", json!({})),
            MockReply::empty(202),
            MockReply::json(
                r#"{"jsonrpc":"2.0","id":"1","result":{"content":[{"type":"text","text":"done"}]}}"#,
            ),
        ]);
        let server = test_server();
        client
            .initialize(&server, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        let result = client
            .call_tool(&server, "x", Some("{}"), &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(result.content, "done");
        assert!(!result.is_error);

        let calls: Vec<_> = transport
            .requests()
            .into_iter()
            .filter(|request| request_method(request) == "tools/call")
            .collect();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].header("mcp-session-id"), Some("session-1"));
        // The retry carries the freshly negotiated session id.
        assert_eq!(calls[1].header("mcp-session-id"), Some("session-2"));
    }

    #[tokio::test]
    async fn no_session_means_no_retry_on_404() {
        let (client, transport) =
            client_with(vec![MockReply::raw(404, Vec::new(), "not found")]);
        let error = client
            .list_tools(&test_server(), &RequestOptions::default())
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "not found");
        assert_eq!(transport.request_count(), 1);
    }

    #[tokio::test]
    async fn the_retry_happens_only_once() {
        let (client, transport) = client_with(vec![
            MockReply::raw(
                200,
                vec![("mcp-session-id".to_owned(), "session-1".to_owned())],
                r#"{"jsonrpc":"2.0","id":"1","result":{}}"#,
            ),
            MockReply::empty(202),
            MockReply::raw(404, Vec::new(), "stale"),
            session_reply("session-2", json!({})),
            MockReply::empty(202),
            MockReply::raw(404, Vec::new(), "still stale"),
        ]);
        let server = test_server();
        client
            .initialize(&server, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));

        let error = client
            .list_tools(&server, &RequestOptions::default())
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "still stale");
        let lists = transport
            .requests()
            .iter()
            .filter(|request| request_method(request) == "tools/list")
            .count();
        assert_eq!(lists, 2);
    }

    #[tokio::test]
    async fn stale_sessions_are_detected_for_400_and_410_too() {
        for status in [400_u16, 410_u16] {
            let (client, transport) = client_with(vec![
                MockReply::raw(
                    200,
                    vec![("mcp-session-id".to_owned(), "session-1".to_owned())],
                    r#"{"jsonrpc":"2.0","id":"1","result":{}}"#,
                ),
                MockReply::empty(202),
                MockReply::raw(status, Vec::new(), "stale"),
                session_reply("session-2", json!({})),
                MockReply::empty(202),
                MockReply::json(r#"{"jsonrpc":"2.0","id":"1","result":{"tools":[]}}"#),
            ]);
            let server = test_server();
            client
                .initialize(&server, &RequestOptions::default())
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            let tools = client
                .list_tools(&server, &RequestOptions::default())
                .await
                .unwrap_or_else(|error| panic!("{error}"));
            assert!(tools.is_empty());
            let lists = transport
                .requests()
                .iter()
                .filter(|request| request_method(request) == "tools/list")
                .count();
            assert_eq!(lists, 2);
        }
    }

    #[tokio::test]
    async fn other_error_statuses_do_not_retry_even_with_a_session() {
        let (client, transport) = client_with(vec![
            MockReply::raw(
                200,
                vec![("mcp-session-id".to_owned(), "session-1".to_owned())],
                r#"{"jsonrpc":"2.0","id":"1","result":{}}"#,
            ),
            MockReply::empty(202),
            MockReply::raw(500, Vec::new(), "boom"),
        ]);
        let server = test_server();
        client
            .initialize(&server, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let error = client
            .list_tools(&server, &RequestOptions::default())
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "boom");
        assert_eq!(transport.request_count(), 3);
    }

    #[tokio::test]
    async fn refresh_server_defaults_new_tools_to_enabled_without_history() {
        let (client, _transport) = client_with(vec![
            MockReply::json(r#"{"jsonrpc":"2.0","id":"1","result":{}}"#),
            MockReply::empty(202),
            MockReply::json(
                r#"{"jsonrpc":"2.0","id":"1","result":{"tools":[{"name":"a","description":"A"},{"name":"b","enabled":false}]}}"#,
            ),
        ]);
        let refreshed = client
            .refresh_server(&test_server(), 1_700_000_000_000, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(refreshed.tools.len(), 2);
        assert!(refreshed.tools.iter().all(|tool| tool.enabled));
        assert_eq!(refreshed.last_synced_at, Some(1_700_000_000_000));
        assert_eq!(refreshed.last_error, None);
    }

    #[tokio::test]
    async fn refresh_server_preserves_toggles_and_disables_new_tools() {
        let mut server = test_server();
        server.tools = vec![tool("a", false), tool("gone", true)];
        server.last_error = Some("old error".to_owned());
        let (client, _transport) = client_with(vec![
            MockReply::json(r#"{"jsonrpc":"2.0","id":"1","result":{}}"#),
            MockReply::empty(202),
            MockReply::json(
                r#"{"jsonrpc":"2.0","id":"1","result":{"tools":[{"name":"a","description":"A"},{"name":"b","description":"B"}]}}"#,
            ),
        ]);
        let refreshed = client
            .refresh_server(&server, 42, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(refreshed.tools.len(), 2);
        assert_eq!(refreshed.tools[0].name, "a");
        assert!(!refreshed.tools[0].enabled, "known toggle is preserved");
        assert_eq!(refreshed.tools[1].name, "b");
        assert!(!refreshed.tools[1].enabled, "new tool starts disabled");
        assert_eq!(refreshed.last_synced_at, Some(42));
        assert_eq!(refreshed.last_error, None);
    }

    #[tokio::test]
    async fn call_tool_parses_json_arguments() {
        let (client, transport) = client_with(vec![MockReply::json(
            r#"{"jsonrpc":"2.0","id":"1","result":{"content":[{"type":"text","text":"hello world"}]}}"#,
        )]);
        let result = client
            .call_tool(
                &test_server(),
                "echo",
                Some("{\"value\":\"hi\"}"),
                &RequestOptions::default(),
            )
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(result.content, "hello world");
        assert!(!result.is_error);

        let request = &transport.requests()[0];
        let body = request.json().unwrap_or_default();
        assert_eq!(body["method"], "tools/call");
        assert_eq!(body["params"]["name"], "echo");
        assert_eq!(body["params"]["arguments"], json!({ "value": "hi" }));
    }

    #[tokio::test]
    async fn call_tool_falls_back_to_input_for_invalid_arguments() {
        let (client, transport) = client_with(vec![MockReply::json(
            r#"{"jsonrpc":"2.0","id":"1","result":{"content":"ok"}}"#,
        )]);
        let result = client
            .call_tool(
                &test_server(),
                "echo",
                Some("not-json"),
                &RequestOptions::default(),
            )
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(result.content, "ok");
        let body = transport.requests()[0].json().unwrap_or_default();
        assert_eq!(
            body["params"]["arguments"],
            json!({ "input": "not-json" })
        );
    }

    #[tokio::test]
    async fn call_tool_sends_empty_arguments_when_none_are_given() {
        let (client, transport) = client_with(vec![MockReply::json(
            r#"{"jsonrpc":"2.0","id":"1","result":{"content":"ok"}}"#,
        )]);
        client
            .call_tool(&test_server(), "echo", None, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let body = transport.requests()[0].json().unwrap_or_default();
        assert_eq!(body["params"]["arguments"], json!({}));
    }

    #[tokio::test]
    async fn call_tool_reports_is_error_and_structured_content() {
        let (client, _transport) = client_with(vec![MockReply::json(
            r#"{"jsonrpc":"2.0","id":"1","result":{"content":[],"isError":true,"structuredContent":{"ok":false}}}"#,
        )]);
        let result = client
            .call_tool(&test_server(), "fail", None, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(result.is_error);
        assert_eq!(result.content, r#"{"ok":false}"#);
    }

    #[tokio::test]
    async fn call_tool_joins_text_parts() {
        let result = call_result_from_value(json!({
            "content": [
                {"type": "text", "text": "first"},
                {"content": "second"},
                "",
                {"type": "image", "data": "…"}
            ]
        }));
        assert_eq!(result.content, "first\nsecond");
        assert!(!result.is_error);
    }

    #[tokio::test]
    async fn calls_use_the_configured_timeout() {
        let (client, transport) = client_with(vec![MockReply::json(
            r#"{"jsonrpc":"2.0","id":"1","result":{"tools":[]}}"#,
        )]);
        client
            .list_tools(
                &test_server(),
                &RequestOptions::default().with_timeout_ms(12_345),
            )
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(transport.requests()[0].timeout_ms, 12_345);
    }

    #[tokio::test]
    async fn transport_timeouts_are_surfaced() {
        let (client, _transport) = client_with(vec![MockReply::timeout()]);
        let error = client
            .list_tools(&test_server(), &RequestOptions::default())
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "MCP request timed out after 30000ms.");
    }

    #[tokio::test]
    async fn caller_cancellation_is_surfaced() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let (client, _transport) = client_with(vec![MockReply::json("{}")]);
        let error = client
            .list_tools(
                &test_server(),
                &RequestOptions::default().with_cancel(cancel),
            )
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "The request was cancelled.");
        assert!(matches!(
            error,
            McpClientError::Transport(McpTransportError::Cancelled)
        ));
    }

    #[test]
    fn parse_tool_arguments_handles_empty_and_invalid_input() {
        assert_eq!(parse_tool_arguments(None), json!({}));
        assert_eq!(parse_tool_arguments(Some("   ")), json!({}));
        assert_eq!(
            parse_tool_arguments(Some("{\"a\":1}")),
            json!({ "a": 1 })
        );
        assert_eq!(
            parse_tool_arguments(Some("raw")),
            json!({ "input": "raw" })
        );
    }
}
