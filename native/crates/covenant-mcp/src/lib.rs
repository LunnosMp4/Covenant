//! Model Context Protocol client for Covenant.
//!
//! * [`transport`] — POST abstraction plus the production `reqwest` transport
//!   and the deterministic test transport.
//! * [`client`] — JSON-RPC session flow (initialize, notifications, tools/list,
//!   tools/call, stale-session retry, JSON or SSE responses).
//! * [`tools`] — the model-facing tool registry and execution.
//! * [`builtin`] — builtin tool definitions, argument validation and dispatch.
//!
//! Protocol types, normalization, schema sanitizing and error formatting live
//! in [`covenant_core::mcp`] and are reused here.

#![forbid(unsafe_code)]

pub mod builtin;
pub mod client;
pub mod tools;
pub mod transport;

pub use builtin::{
    build_builtin_tool_definitions, build_terminal_run_tool_definition,
    build_ui_tool_definitions, build_web_search_tool_definition, execute_builtin_tool,
    parse_launch_arguments, parse_object_arguments, parse_render_generated_arguments,
    parse_render_ui_arguments, parse_terminal_run_arguments, parse_web_search_arguments,
    BuiltinExecutor, BuiltinFuture, BuiltinToolDefinition, BuiltinToolError, BuiltinToolName,
    BuiltinToolResult, BuiltinToolSource, RenderGeneratedArguments, RenderUiArguments,
    TerminalCommandOutcome, TerminalRunArguments, UiPublishResult, WebSearchArguments,
    WebSearchOutput, UI_SPEC_VERSION,
};
pub use client::{
    parse_tool_arguments, parse_tool_result_content, ClientInfo, McpCallResult, McpClient,
    McpClientError, RequestOptions, MCP_NOTIFICATION_TIMEOUT_MS,
};
pub use tools::{
    truncate_mcp_result, McpFunctionDefinition, McpToolEntry, McpToolExecution, McpToolRegistry,
    McpToolRegistryError,
};
pub use transport::{
    CancelToken, HttpRequest, HttpResponse, McpTransport, McpTransportError, MockReply,
    MockTransport, RecordedRequest, ReqwestTransport, TransportFuture,
};
