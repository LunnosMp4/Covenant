//! The model-facing MCP tool registry.
//!
//! Only active servers and enabled tools are exposed. Names follow
//! `mcp_<normalized server id>_<normalized tool name>` (plus the server suffix
//! when `appendMcpSuffix` is on), and every definition gets the sanitized
//! schema from core so providers accept it. Execution goes through
//! [`McpClient`]; the displayed body is capped at
//! [`MCP_RESULT_DISPLAY_LENGTH`] characters with `\n… (truncated)`.

use covenant_core::mcp::{
    normalize_mcp_tool_name_segment, qualified_mcp_tool_name, sanitize_tool_schema, McpServer,
    McpTool, MCP_RESULT_DISPLAY_LENGTH,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::client::{McpClient, McpClientError, RequestOptions};

/// One function tool definition handed to the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpFunctionDefinition {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub parameters: Value,
}

/// A tool resolved from a model tool name.
#[derive(Debug, Clone, PartialEq)]
pub struct McpToolEntry {
    pub server: McpServer,
    pub tool: McpTool,
    pub qualified_name: String,
}

/// One executed MCP tool call, with the display-truncated body.
#[derive(Debug, Clone, PartialEq)]
pub struct McpToolExecution {
    pub entry: McpToolEntry,
    pub content: String,
    pub is_error: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum McpToolRegistryError {
    #[error(transparent)]
    Client(#[from] McpClientError),
    #[error("Unknown MCP tool: {0}")]
    UnknownTool(String),
}

/// Active servers with their enabled tools.
#[derive(Debug, Clone)]
pub struct McpToolRegistry {
    servers: Vec<McpServer>,
    max_result_chars: usize,
}

impl Default for McpToolRegistry {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            max_result_chars: MCP_RESULT_DISPLAY_LENGTH,
        }
    }
}

impl McpToolRegistry {
    /// Keeps only active servers (`registry.ts` filters on `server.active`).
    pub fn new(servers: impl IntoIterator<Item = McpServer>) -> Self {
        Self {
            servers: servers.into_iter().filter(|server| server.active).collect(),
            max_result_chars: MCP_RESULT_DISPLAY_LENGTH,
        }
    }

    /// Alias for callers that keep inactive servers in config.
    pub fn from_servers(servers: impl IntoIterator<Item = McpServer>) -> Self {
        Self::new(servers)
    }

    /// Overrides the 1 200-character display cap (tests, export views).
    pub fn with_max_result_chars(mut self, max_result_chars: usize) -> Self {
        self.max_result_chars = max_result_chars;
        self
    }

    pub fn servers(&self) -> &[McpServer] {
        &self.servers
    }

    pub fn max_result_chars(&self) -> usize {
        self.max_result_chars
    }

    pub fn is_empty(&self) -> bool {
        self.entries().is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries().len()
    }

    /// One entry per active server / enabled tool, in config order.
    pub fn entries(&self) -> Vec<McpToolEntry> {
        let mut entries = Vec::new();
        for server in &self.servers {
            for tool in server.tools.iter().filter(|tool| tool.enabled) {
                entries.push(McpToolEntry {
                    server: server.clone(),
                    tool: tool.clone(),
                    qualified_name: qualified_mcp_tool_name(server, tool),
                });
            }
        }
        entries
    }

    /// `buildOpenAIToolDefinitions` for every registry entry.
    pub fn definitions(&self) -> Vec<McpFunctionDefinition> {
        self.entries()
            .into_iter()
            .map(|entry| McpFunctionDefinition {
                kind: "function".to_owned(),
                name: entry.qualified_name,
                description: entry.tool.description.clone(),
                parameters: schema_value(&entry.tool),
            })
            .collect()
    }

    /// Resolves a model tool name back to its server and tool.
    ///
    /// The exact qualified name wins; the bare `mcp_<id>_<tool>` form is also
    /// accepted so callers that strip the ` (Server)` suffix still resolve.
    pub fn find(&self, model_tool_name: &str) -> Option<McpToolEntry> {
        let mut bare_match: Option<McpToolEntry> = None;
        for server in &self.servers {
            for tool in server.tools.iter().filter(|tool| tool.enabled) {
                let qualified = qualified_mcp_tool_name(server, tool);
                if qualified == model_tool_name {
                    return Some(McpToolEntry {
                        server: server.clone(),
                        tool: tool.clone(),
                        qualified_name: qualified,
                    });
                }
                let bare = format!(
                    "mcp_{}_{}",
                    normalize_mcp_tool_name_segment(&server.id),
                    normalize_mcp_tool_name_segment(&tool.name)
                );
                if bare_match.is_none() && bare == model_tool_name {
                    bare_match = Some(McpToolEntry {
                        server: server.clone(),
                        tool: tool.clone(),
                        qualified_name: qualified,
                    });
                }
            }
        }
        bare_match
    }

    /// Calls the tool behind `model_tool_name`.
    pub async fn execute(
        &self,
        client: &McpClient,
        model_tool_name: &str,
        raw_arguments: Option<&str>,
        options: &RequestOptions,
    ) -> Result<McpToolExecution, McpToolRegistryError> {
        let entry = self
            .find(model_tool_name)
            .ok_or_else(|| McpToolRegistryError::UnknownTool(model_tool_name.to_owned()))?;
        let result = client
            .call_tool(&entry.server, &entry.tool.name, raw_arguments, options)
            .await?;
        Ok(McpToolExecution {
            entry,
            content: truncate_mcp_result(&result.content, self.max_result_chars),
            is_error: result.is_error,
        })
    }
}

fn schema_value(tool: &McpTool) -> Value {
    let schema = sanitize_tool_schema(tool.input_schema.as_ref());
    Value::Object(schema.into_iter().collect::<Map<String, Value>>())
}

/// Caps a tool result at `max_chars` characters and appends
/// `\n… (truncated)` — the same display rule as the chat stream.
pub fn truncate_mcp_result(content: &str, max_chars: usize) -> String {
    if content.chars().count() <= max_chars {
        return content.to_owned();
    }
    let mut truncated: String = content.chars().take(max_chars).collect();
    truncated.push_str("\n… (truncated)");
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use serde_json::json;

    use crate::transport::{MockReply, MockTransport};

    fn tool(name: &str, enabled: bool) -> McpTool {
        McpTool {
            name: name.to_owned(),
            description: Some(format!("{name} description")),
            input_schema: None,
            enabled,
        }
    }

    fn server(id: &str, active: bool, tools: Vec<McpTool>) -> McpServer {
        let mut server = McpServer::new(id, format!("Server {id}"), "https://example.com");
        server.active = active;
        server.tools = tools;
        server
    }

    #[test]
    fn entries_only_include_active_servers_and_enabled_tools() {
        let registry = McpToolRegistry::new(vec![
            server("one", true, vec![tool("read", true), tool("write", false)]),
            server("two", false, vec![tool("hidden", true)]),
        ]);
        let entries = registry.entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tool.name, "read");
        assert_eq!(registry.len(), 1);
        assert!(!registry.is_empty());
    }

    #[test]
    fn empty_registries_are_empty() {
        let registry = McpToolRegistry::new(Vec::new());
        assert!(registry.is_empty());
        assert!(registry.definitions().is_empty());
        assert_eq!(registry.find("mcp_x_y"), None);
    }

    #[test]
    fn qualified_names_include_the_server_suffix() {
        let registry = McpToolRegistry::new(vec![server("s 1", true, vec![tool("list files", true)])]);
        let entry = &registry.entries()[0];
        assert_eq!(entry.qualified_name, "mcp_s_1_list_files (Server s 1)");
    }

    #[test]
    fn definitions_sanitize_the_schema() {
        let mut tool = tool("read", true);
        tool.input_schema = Some(
            [
                (
                    "$schema".to_owned(),
                    json!("https://json-schema.org/draft/2020-12/schema"),
                ),
                ("title".to_owned(), json!("Read")),
                ("type".to_owned(), json!("object")),
                (
                    "properties".to_owned(),
                    json!({ "path": { "type": "string" } }),
                ),
            ]
            .into_iter()
            .collect(),
        );
        let registry = McpToolRegistry::new(vec![server("s1", true, vec![tool])]);
        let definitions = registry.definitions();
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].kind, "function");
        assert_eq!(definitions[0].name, "mcp_s1_read (Server s1)");
        assert_eq!(
            definitions[0].description.as_deref(),
            Some("read description")
        );
        assert!(definitions[0].parameters.get("$schema").is_none());
        assert!(definitions[0].parameters.get("title").is_none());
        assert_eq!(
            definitions[0].parameters.get("additionalProperties"),
            Some(&json!(true))
        );
        assert_eq!(
            definitions[0].parameters.get("properties"),
            Some(&json!({ "path": { "type": "string" } }))
        );
    }

    #[test]
    fn definitions_default_to_an_open_object_schema() {
        let registry = McpToolRegistry::new(vec![server("s1", true, vec![tool("x", true)])]);
        let definition = &registry.definitions()[0];
        assert_eq!(
            definition.parameters,
            json!({ "type": "object", "properties": {}, "additionalProperties": true })
        );
    }

    #[test]
    fn descriptions_are_omitted_when_absent() {
        let mut tool = tool("x", true);
        tool.description = None;
        let registry = McpToolRegistry::new(vec![server("s1", true, vec![tool])]);
        let definition = &registry.definitions()[0];
        assert_eq!(definition.description, None);
        let serialized = serde_json::to_value(definition).unwrap_or_default();
        assert!(serialized.get("description").is_none());
    }

    #[test]
    fn lookup_round_trips_both_qualified_forms() {
        let registry = McpToolRegistry::new(vec![server("server-1", true, vec![tool("list", true)])]);
        let entry = registry
            .find("mcp_server_1_list (Server server-1)")
            .unwrap_or_else(|| panic!("qualified name should resolve"));
        assert_eq!(entry.server.id, "server-1");
        assert_eq!(entry.tool.name, "list");

        let bare = registry
            .find("mcp_server_1_list")
            .unwrap_or_else(|| panic!("bare name should resolve"));
        assert_eq!(bare.tool.name, "list");
    }

    #[test]
    fn lookup_ignores_disabled_tools() {
        let registry = McpToolRegistry::new(vec![server("s1", true, vec![tool("x", false)])]);
        assert_eq!(registry.find("mcp_s1_x (Server s1)"), None);
    }

    #[test]
    fn truncation_keeps_short_results() {
        assert_eq!(truncate_mcp_result("hello", 1_200), "hello");
        assert_eq!(truncate_mcp_result("", 0), "");
    }

    #[test]
    fn truncation_caps_long_results() {
        let content = "x".repeat(1_300);
        let truncated = truncate_mcp_result(&content, 1_200);
        assert_eq!(truncated.chars().count(), 1_200 + "\n… (truncated)".chars().count());
        assert!(truncated.ends_with("\n… (truncated)"));
        assert!(truncated.starts_with(&"x".repeat(1_200)));
    }

    #[test]
    fn truncation_counts_characters_not_bytes() {
        let content = "é".repeat(10);
        assert_eq!(truncate_mcp_result(&content, 5), "ééééé\n… (truncated)");
    }

    #[tokio::test]
    async fn execute_calls_the_server_and_truncates() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "result": { "content": [{ "type": "text", "text": "y".repeat(1_300) }] }
        });
        let transport = Arc::new(MockTransport::new(vec![MockReply::json(
            response.to_string(),
        )]));
        let client = McpClient::new(transport);
        let registry = McpToolRegistry::new(vec![server("s1", true, vec![tool("read", true)])]);

        let execution = registry
            .execute(
                &client,
                "mcp_s1_read (Server s1)",
                Some("{}"),
                &RequestOptions::default(),
            )
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(!execution.is_error);
        assert!(execution.content.ends_with("\n… (truncated)"));
        assert_eq!(
            execution.content.chars().count(),
            1_200 + "\n… (truncated)".chars().count()
        );
    }

    #[tokio::test]
    async fn execute_propagates_is_error() {
        let response = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "result": { "content": "failed", "isError": true }
        });
        let transport = Arc::new(MockTransport::new(vec![MockReply::json(
            response.to_string(),
        )]));
        let client = McpClient::new(transport);
        let registry = McpToolRegistry::new(vec![server("s1", true, vec![tool("read", true)])]);

        let execution = registry
            .execute(&client, "mcp_s1_read (Server s1)", None, &RequestOptions::default())
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(execution.is_error);
        assert_eq!(execution.content, "failed");
    }

    #[tokio::test]
    async fn execute_rejects_unknown_tools() {
        let registry = McpToolRegistry::new(vec![server("s1", true, vec![tool("read", true)])]);
        let transport = Arc::new(MockTransport::default());
        let client = McpClient::new(transport);
        let error = registry
            .execute(&client, "mcp_s1_missing", None, &RequestOptions::default())
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            McpToolRegistryError::UnknownTool(name) if name == "mcp_s1_missing"
        ));
    }

    #[test]
    fn custom_result_limit_is_applied() {
        let registry = McpToolRegistry::new(Vec::new()).with_max_result_chars(5);
        assert_eq!(registry.max_result_chars(), 5);
        assert_eq!(
            truncate_mcp_result("abcdef", registry.max_result_chars),
            "abcde\n… (truncated)"
        );
    }
}
