//! Builtin tools (`render_ui`, `render_generated`, `web_search`,
//! `terminal_run`).
//!
//! Definitions, schemas and argument validation are ported from
//! `src/main/ui/tools.ts`, `src/main/ai/webSearch.ts`,
//! `src/main/services/messages.ts`, `src/shared/terminal/tools.ts`,
//! `src/main/terminal/tools.ts`, `src/main/services/builtinTools.ts` and
//! `src/main/services/argParser.ts`.
//!
//! The effects live in other crates, so they are injected through
//! [`BuiltinExecutor`]: this module only parses, validates and formats.

use std::future::Future;
use std::pin::Pin;

use covenant_core::terminal::{
    build_terminal_tool_definitions, prepare_terminal_command, truncate_terminal_output,
    TerminalCommandResult, TerminalSessionState, MAX_TERMINAL_TOOL_OUTPUT, TERMINAL_RUN_BUSY,
    TERMINAL_RUN_MISSING_COMMAND, TERMINAL_RUN_MULTI_LINE, TERMINAL_RUN_TOO_LONG,
    TERMINAL_TOOL_NAMES,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::transport::CancelToken;

/// `UI_SPEC_VERSION` from `src/shared/ui/spec.ts`.
pub const UI_SPEC_VERSION: &str = "ui-v1";

/// Boxed future returned by the injected executor.
pub type BuiltinFuture<'a, T> =
    Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The builtin tools this crate owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinToolName {
    RenderUi,
    RenderGenerated,
    WebSearch,
    TerminalRun,
}

impl BuiltinToolName {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "render_ui" => Some(Self::RenderUi),
            "render_generated" => Some(Self::RenderGenerated),
            "web_search" => Some(Self::WebSearch),
            "terminal_run" => Some(Self::TerminalRun),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RenderUi => "render_ui",
            Self::RenderGenerated => "render_generated",
            Self::WebSearch => "web_search",
            Self::TerminalRun => "terminal_run",
        }
    }

    /// The `toolType` used by the chat stream to pick a UI step.
    pub fn tool_type(self) -> &'static str {
        match self {
            Self::RenderUi | Self::RenderGenerated => "ui",
            Self::WebSearch => "web_search",
            Self::TerminalRun => "terminal",
        }
    }
}

/// One function tool definition (`{ type, name, description, parameters }`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuiltinToolDefinition {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

impl BuiltinToolDefinition {
    fn function(name: &str, description: &str, parameters: Value) -> Self {
        Self {
            kind: "function".to_owned(),
            name: name.to_owned(),
            description: description.to_owned(),
            parameters,
        }
    }
}

/// A normalized builtin argument error. Strings are the exact user-facing
/// messages returned by the TS handlers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BuiltinToolError {
    #[error("render_ui needs a `spec` object.")]
    MissingUiSpec,
    #[error("render_generated needs a `source` object.")]
    MissingGeneratedSource,
    #[error("A search query is required.")]
    MissingSearchQuery,
    #[error("A command is required.")]
    MissingCommand,
    #[error("Only single-line commands are supported.")]
    MultiLineCommand,
    #[error("The command is too long.")]
    CommandTooLong,
    #[error("The terminal session is no longer available.")]
    TerminalUnavailable,
    #[error("The shell is currently busy running another command. Wait for it to finish or ask the user to stop it.")]
    ShellBusy,
    #[error("The request was cancelled.")]
    Cancelled,
    #[error("{0}")]
    Execution(String),
}

/// `render_ui` arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderUiArguments {
    pub spec: Value,
}

/// `render_generated` arguments.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderGeneratedArguments {
    pub source: Value,
}

/// `web_search` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSearchArguments {
    pub query: String,
}

/// `terminal_run` arguments (already validated by core).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRunArguments {
    pub command: String,
    pub reason: Option<String>,
}

/// A source link returned by web search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltinToolSource {
    pub title: String,
    pub url: String,
}

/// The result shape emitted as a tool step (`content`, `isError`, optional
/// sources/query/part).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinToolResult {
    pub content: String,
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<BuiltinToolSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// A validated UI surface, published as a `ui-surface` event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<Value>,
}

impl BuiltinToolResult {
    pub fn success(content: impl Into<String>) -> Self {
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

/// What the UI executor returns after validating/publishing a surface.
#[derive(Debug, Clone, PartialEq)]
pub struct UiPublishResult {
    pub content: String,
    pub part: Option<Value>,
}

/// What the web-search executor returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSearchOutput {
    pub content: String,
    pub sources: Vec<BuiltinToolSource>,
    pub query: String,
}

/// What the terminal executor reports after running a command (core's
/// `TerminalCommandResult` from `src/shared/terminal/terminal.ts`).
pub type TerminalCommandOutcome = TerminalCommandResult;

/// Effects injected by the app (UI sandbox, search providers, terminal).
pub trait BuiltinExecutor: Send + Sync {
    fn render_ui<'a>(
        &'a self,
        spec: Value,
    ) -> BuiltinFuture<'a, Result<UiPublishResult, String>>;

    fn render_generated<'a>(
        &'a self,
        source: Value,
    ) -> BuiltinFuture<'a, Result<UiPublishResult, String>>;

    fn web_search<'a>(
        &'a self,
        query: String,
        cancel: &'a CancelToken,
    ) -> BuiltinFuture<'a, Result<WebSearchOutput, String>>;

    /// Snapshot of the linked shell; `None` when the session is gone.
    fn terminal_state(&self) -> Option<TerminalSessionState>;

    fn terminal_run<'a>(
        &'a self,
        command: String,
        reason: Option<String>,
        cancel: &'a CancelToken,
    ) -> BuiltinFuture<'a, Result<TerminalCommandOutcome, String>>;
}

/// Parses a JSON argument object; invalid or non-object input becomes `{}`
/// (`parseArguments` in the TS handlers).
pub fn parse_object_arguments(raw_arguments: &str) -> Map<String, Value> {
    if raw_arguments.trim().is_empty() {
        return Map::new();
    }
    match serde_json::from_str::<Value>(raw_arguments) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

pub fn parse_render_ui_arguments(
    raw_arguments: &str,
) -> Result<RenderUiArguments, BuiltinToolError> {
    let arguments = parse_object_arguments(raw_arguments);
    match arguments.get("spec") {
        Some(spec @ Value::Object(_)) => Ok(RenderUiArguments { spec: spec.clone() }),
        _ => Err(BuiltinToolError::MissingUiSpec),
    }
}

pub fn parse_render_generated_arguments(
    raw_arguments: &str,
) -> Result<RenderGeneratedArguments, BuiltinToolError> {
    let arguments = parse_object_arguments(raw_arguments);
    match arguments.get("source") {
        Some(source @ Value::Object(_)) => Ok(RenderGeneratedArguments {
            source: source.clone(),
        }),
        _ => Err(BuiltinToolError::MissingGeneratedSource),
    }
}

pub fn parse_web_search_arguments(
    raw_arguments: &str,
) -> Result<WebSearchArguments, BuiltinToolError> {
    let arguments = parse_object_arguments(raw_arguments);
    let query = arguments
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .ok_or(BuiltinToolError::MissingSearchQuery)?;
    Ok(WebSearchArguments {
        query: query.to_owned(),
    })
}

pub fn parse_terminal_run_arguments(
    raw_arguments: &str,
) -> Result<TerminalRunArguments, BuiltinToolError> {
    let arguments = parse_object_arguments(raw_arguments);
    let command = arguments
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let command = prepare_terminal_command(command).map_err(|message| {
        if message == TERMINAL_RUN_MULTI_LINE {
            BuiltinToolError::MultiLineCommand
        } else if message == TERMINAL_RUN_TOO_LONG {
            BuiltinToolError::CommandTooLong
        } else if message == TERMINAL_RUN_MISSING_COMMAND {
            BuiltinToolError::MissingCommand
        } else {
            BuiltinToolError::MissingCommand
        }
    })?;
    let reason = arguments
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(str::to_owned);
    Ok(TerminalRunArguments { command, reason })
}

/// Rejects a missing session and a shell that is still running a command.
pub fn validate_terminal_session(
    state: Option<&TerminalSessionState>,
) -> Result<(), BuiltinToolError> {
    match state {
        Some(state) if state.running => Err(BuiltinToolError::ShellBusy),
        Some(_) => Ok(()),
        None => Err(BuiltinToolError::TerminalUnavailable),
    }
}

/// `formatCommandResult` from `src/main/terminal/tools.ts`.
pub fn format_terminal_command_result(outcome: &TerminalCommandOutcome) -> String {
    let exit_code = outcome
        .exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| "unknown".to_owned());
    let cwd = if outcome.cwd.is_empty() {
        "unknown"
    } else {
        outcome.cwd.as_str()
    };
    let mut lines = vec![format!("exit_code: {exit_code}"), format!("cwd: {cwd}")];
    if let Some(error) = outcome.error.as_deref() {
        lines.push(format!("error: {error}"));
    }
    let output = truncate_terminal_output(&outcome.output, MAX_TERMINAL_TOOL_OUTPUT);
    lines.push("output:".to_owned());
    lines.push(if output.is_empty() {
        "(no output)".to_owned()
    } else {
        output
    });
    lines.join("\n")
}

/// Runs one builtin tool. `None` means "not a builtin" (route to MCP).
pub async fn execute_builtin_tool(
    executor: &dyn BuiltinExecutor,
    name: &str,
    raw_arguments: &str,
    cancel: &CancelToken,
) -> Option<BuiltinToolResult> {
    let tool = BuiltinToolName::parse(name)?;
    Some(match tool {
        BuiltinToolName::RenderUi => match parse_render_ui_arguments(raw_arguments) {
            Err(error) => BuiltinToolResult::error(error.to_string()),
            Ok(arguments) => match executor.render_ui(arguments.spec).await {
                Ok(published) => BuiltinToolResult {
                    content: published.content,
                    part: published.part,
                    ..BuiltinToolResult::default()
                },
                Err(message) => BuiltinToolResult::error(message),
            },
        },
        BuiltinToolName::RenderGenerated => {
            match parse_render_generated_arguments(raw_arguments) {
                Err(error) => BuiltinToolResult::error(error.to_string()),
                Ok(arguments) => match executor.render_generated(arguments.source).await {
                    Ok(published) => BuiltinToolResult {
                        content: published.content,
                        part: published.part,
                        ..BuiltinToolResult::default()
                    },
                    Err(message) => BuiltinToolResult::error(message),
                },
            }
        }
        BuiltinToolName::WebSearch => match parse_web_search_arguments(raw_arguments) {
            Err(error) => BuiltinToolResult::error(error.to_string()),
            Ok(arguments) => {
                let query = arguments.query;
                match executor.web_search(query.clone(), cancel).await {
                    Ok(output) => BuiltinToolResult {
                        content: output.content,
                        sources: output.sources,
                        query: Some(output.query),
                        ..BuiltinToolResult::default()
                    },
                    Err(message) => BuiltinToolResult {
                        content: message,
                        is_error: true,
                        query: Some(query),
                        ..BuiltinToolResult::default()
                    },
                }
            }
        },
        BuiltinToolName::TerminalRun => {
            if cancel.is_cancelled() {
                return Some(BuiltinToolResult::error(
                    BuiltinToolError::Cancelled.to_string(),
                ));
            }
            match parse_terminal_run_arguments(raw_arguments) {
                Err(error) => BuiltinToolResult::error(error.to_string()),
                Ok(arguments) => {
                    let state = executor.terminal_state();
                    if let Err(error) = validate_terminal_session(state.as_ref()) {
                        return Some(BuiltinToolResult::error(error.to_string()));
                    }
                    match executor
                        .terminal_run(arguments.command, arguments.reason, cancel)
                        .await
                    {
                        Ok(outcome) => BuiltinToolResult {
                            content: format_terminal_command_result(&outcome),
                            is_error: !outcome.success
                                || outcome.exit_code.is_some_and(|code| code != 0),
                            ..BuiltinToolResult::default()
                        },
                        Err(message) => BuiltinToolResult::error(message),
                    }
                }
            }
        }
    })
}

// ── Definitions ──────────────────────────────────────────────────────────────

fn node_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "type": {
                "type": "string",
                "enum": ["Stack", "Text", "Metric", "Chart", "Table", "Compare", "Actions", "Timeline", "Generated"]
            },
            "props": { "type": "object", "additionalProperties": true }
        },
        "required": ["type", "props"],
        "additionalProperties": false
    })
}

fn spec_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "version": { "type": "string", "enum": [UI_SPEC_VERSION] },
            "title": { "type": "string" },
            "root": { "type": "string" },
            "elements": {
                "type": "object",
                "additionalProperties": node_schema()
            }
        },
        "required": ["version", "root", "elements"],
        "additionalProperties": false
    })
}

fn generated_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "title": { "type": "string" },
            "html": { "type": "string" },
            "css": { "type": "string" },
            "javascript": { "type": "string" },
            "fallback": { "type": "string" },
            "height": { "type": "number" },
            "fields": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "label": { "type": "string" },
                        "type": { "type": "string", "enum": ["text", "number", "select", "boolean"] },
                        "required": { "type": "boolean" },
                        "options": { "type": "array", "items": { "type": "string" } },
                        "min": { "type": "number" },
                        "max": { "type": "number" }
                    },
                    "required": ["name", "label", "type"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["title", "html", "fallback"],
        "additionalProperties": false
    })
}

/// `buildUiToolDefinitions()`.
pub fn build_ui_tool_definitions() -> Vec<BuiltinToolDefinition> {
    vec![
        BuiltinToolDefinition::function(
            "render_ui",
            concat!(
                "Publish a visual answer built from known UI nodes (Chart, Metric, Table, Compare, Text, Stack, Actions). ",
                "Use it proactively when data shape, comparison, composition, or a set of headline numbers is the answer. ",
                "Never ask permission first. The spec is validated; invalid specs return repair instructions and publish nothing. ",
                "Call this before writing your closing text, and do not repeat the visual values in the text."
            ),
            json!({
                "type": "object",
                "properties": { "spec": spec_schema() },
                "required": ["spec"],
                "additionalProperties": false
            }),
        ),
        BuiltinToolDefinition::function(
            "render_generated",
            concat!(
                "Publish a bespoke visual answer as an isolated HTML/CSS/JS surface. Use only when the composition or interaction cannot be expressed with the native nodes: ",
                "a coordinated dashboard-style layout, a chart type outside line/area/bar/pie/donut, custom SVG, or local what-if controls. ",
                "Compose it from the kit (Covenant.ui.* and .cv-* classes); generated CSS is layout-only — colours, type, borders, radii, shadows and motion come from the app theme and are rejected. ",
                "Charts use Covenant.chart(el, data) with the semantic contract, never ECharts options. ",
                "The surface runs sandboxed with no network, storage, filesystem or tool access. Always include a readable fallback with every value."
            ),
            json!({
                "type": "object",
                "properties": { "source": generated_schema() },
                "required": ["source"],
                "additionalProperties": false
            }),
        ),
    ]
}

/// `buildWebSearchToolDefinition()`.
pub fn build_web_search_tool_definition() -> BuiltinToolDefinition {
    BuiltinToolDefinition::function(
        "web_search",
        "Search the web for current information. Use this when the answer depends on recent events, live data, or facts you are not confident about. Returns a short summary and source links.",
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

/// `terminal_run` from `buildTerminalToolDefinitions()`.
pub fn build_terminal_run_tool_definition() -> BuiltinToolDefinition {
    build_terminal_tool_definitions()
        .into_iter()
        .find(|definition| definition.name == TERMINAL_TOOL_NAMES.run)
        .map(|definition| BuiltinToolDefinition {
            kind: definition.kind,
            name: definition.name,
            description: definition.description,
            parameters: definition.parameters,
        })
        .unwrap_or_else(|| {
            BuiltinToolDefinition::function(
                TERMINAL_TOOL_NAMES.run,
                "Run a single-line shell command in the linked terminal and return its exit code, resulting cwd, and output. Requires user approval.",
                json!({
                    "type": "object",
                    "properties": {
                        "command": {
                            "type": "string",
                            "description": "The single-line shell command to execute."
                        },
                        "reason": {
                            "type": "string",
                            "description": "Short explanation shown to the user in the approval prompt."
                        }
                    },
                    "required": ["command"],
                    "additionalProperties": false
                }),
            )
        })
}

/// All builtin definitions this crate owns, in registration order.
pub fn build_builtin_tool_definitions() -> Vec<BuiltinToolDefinition> {
    let mut definitions = build_ui_tool_definitions();
    definitions.push(build_web_search_tool_definition());
    definitions.push(build_terminal_run_tool_definition());
    definitions
}

/// `parseLaunchArguments` from `src/main/services/argParser.ts`: quoted
/// segments become one token, everything else splits on whitespace.
pub fn parse_launch_arguments(raw_arguments: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut characters = raw_arguments.chars().peekable();

    while let Some(character) = characters.next() {
        if character.is_whitespace() {
            continue;
        }
        if character == '"' || character == '\'' {
            let quote = character;
            let mut token = String::new();
            let mut closed = false;
            for next in characters.by_ref() {
                if next == quote {
                    closed = true;
                    break;
                }
                token.push(next);
            }
            if closed {
                arguments.push(token);
            } else {
                // The TS regex falls back to a bare token when the quote is
                // unterminated; keep the opening quote for parity.
                token.insert(0, quote);
                arguments.push(token);
            }
            continue;
        }

        let mut token = String::from(character);
        loop {
            match characters.peek().copied() {
                Some(next) if !next.is_whitespace() => {
                    characters.next();
                    token.push(next);
                }
                _ => break,
            }
        }
        arguments.push(token);
    }

    arguments
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;

    struct FakeExecutor {
        ui: Result<UiPublishResult, String>,
        generated: Result<UiPublishResult, String>,
        search: Result<WebSearchOutput, String>,
        state: Option<TerminalSessionState>,
        terminal: Result<TerminalCommandOutcome, String>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeExecutor {
        fn ok() -> Self {
            Self {
                ui: Ok(UiPublishResult {
                    content: "published".to_owned(),
                    part: Some(json!({ "version": UI_SPEC_VERSION })),
                }),
                generated: Ok(UiPublishResult {
                    content: "generated".to_owned(),
                    part: None,
                }),
                search: Ok(WebSearchOutput {
                    content: "results".to_owned(),
                    sources: vec![BuiltinToolSource {
                        title: "Example".to_owned(),
                        url: "https://example.com".to_owned(),
                    }],
                    query: "rust".to_owned(),
                }),
                state: Some(terminal_state(false)),
                terminal: Ok(TerminalCommandOutcome {
                    success: true,
                    exit_code: Some(0),
                    cwd: "/tmp".to_owned(),
                    output: "hello".to_owned(),
                    error: None,
                }),
                calls: Mutex::new(Vec::new()),
            }
        }
    }

    fn terminal_state(running: bool) -> TerminalSessionState {
        TerminalSessionState {
            session_id: "session-1".to_owned(),
            shell: "/bin/zsh".to_owned(),
            cwd: "/tmp".to_owned(),
            last_command: None,
            last_exit_code: None,
            running,
            updated_at: 0,
        }
    }

    impl BuiltinExecutor for FakeExecutor {
        fn render_ui<'a>(
            &'a self,
            _spec: Value,
        ) -> BuiltinFuture<'a, Result<UiPublishResult, String>> {
            self.calls.lock().push("render_ui".to_owned());
            let result = self.ui.clone();
            Box::pin(async move { result })
        }

        fn render_generated<'a>(
            &'a self,
            _source: Value,
        ) -> BuiltinFuture<'a, Result<UiPublishResult, String>> {
            self.calls.lock().push("render_generated".to_owned());
            let result = self.generated.clone();
            Box::pin(async move { result })
        }

        fn web_search<'a>(
            &'a self,
            query: String,
            _cancel: &'a CancelToken,
        ) -> BuiltinFuture<'a, Result<WebSearchOutput, String>> {
            self.calls.lock().push(format!("web_search:{query}"));
            let result = self.search.clone();
            Box::pin(async move { result })
        }

        fn terminal_state(&self) -> Option<TerminalSessionState> {
            self.state.clone()
        }

        fn terminal_run<'a>(
            &'a self,
            command: String,
            reason: Option<String>,
            _cancel: &'a CancelToken,
        ) -> BuiltinFuture<'a, Result<TerminalCommandOutcome, String>> {
            self.calls
                .lock()
                .push(format!("terminal_run:{command}:{reason:?}"));
            let result = self.terminal.clone();
            Box::pin(async move { result })
        }
    }

    #[test]
    fn builtin_definitions_match_the_ts_names() {
        let definitions = build_builtin_tool_definitions();
        let names: Vec<&str> = definitions
            .iter()
            .map(|definition| definition.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "render_ui",
                "render_generated",
                "web_search",
                "terminal_run"
            ]
        );
        assert!(definitions
            .iter()
            .all(|definition| definition.kind == "function"));
    }

    #[test]
    fn render_ui_definition_requires_a_spec() {
        let definition = &build_ui_tool_definitions()[0];
        assert_eq!(definition.parameters["required"], json!(["spec"]));
        assert_eq!(
            definition.parameters["additionalProperties"],
            json!(false)
        );
        assert_eq!(
            definition.parameters["properties"]["spec"]["properties"]["version"]["enum"],
            json!([UI_SPEC_VERSION])
        );
        assert_eq!(
            definition.parameters["properties"]["spec"]["properties"]["elements"]
                ["additionalProperties"]["properties"]["type"]["enum"],
            json!([
                "Stack",
                "Text",
                "Metric",
                "Chart",
                "Table",
                "Compare",
                "Actions",
                "Timeline",
                "Generated"
            ])
        );
    }

    #[test]
    fn render_generated_definition_matches_the_source_schema() {
        let definition = &build_ui_tool_definitions()[1];
        assert_eq!(definition.name, "render_generated");
        assert_eq!(definition.parameters["required"], json!(["source"]));
        let source = &definition.parameters["properties"]["source"];
        assert_eq!(source["required"], json!(["title", "html", "fallback"]));
        assert_eq!(
            source["properties"]["fields"]["items"]["properties"]["type"]["enum"],
            json!(["text", "number", "select", "boolean"])
        );
    }

    #[test]
    fn web_search_and_terminal_definitions_are_exact() {
        let search = build_web_search_tool_definition();
        assert_eq!(search.name, "web_search");
        assert_eq!(search.parameters["required"], json!(["query"]));
        assert!(search.description.contains("Search the web"));

        let terminal = build_terminal_run_tool_definition();
        assert_eq!(terminal.name, "terminal_run");
        assert_eq!(terminal.parameters["required"], json!(["command"]));
        assert_eq!(
            terminal.parameters["properties"]["command"]["description"],
            json!("The single-line shell command to execute.")
        );
    }

    #[test]
    fn tool_names_map_to_types() {
        assert_eq!(
            BuiltinToolName::parse("render_ui").map(BuiltinToolName::tool_type),
            Some("ui")
        );
        assert_eq!(
            BuiltinToolName::parse("render_generated").map(BuiltinToolName::tool_type),
            Some("ui")
        );
        assert_eq!(
            BuiltinToolName::parse("web_search").map(BuiltinToolName::tool_type),
            Some("web_search")
        );
        assert_eq!(
            BuiltinToolName::parse("terminal_run").map(BuiltinToolName::tool_type),
            Some("terminal")
        );
        assert_eq!(BuiltinToolName::parse("unknown"), None);
        assert_eq!(BuiltinToolName::WebSearch.as_str(), "web_search");
    }

    #[test]
    fn render_ui_arguments_require_an_object_spec() {
        assert_eq!(
            parse_render_ui_arguments(""),
            Err(BuiltinToolError::MissingUiSpec)
        );
        assert_eq!(
            parse_render_ui_arguments(r#"{"spec":null}"#),
            Err(BuiltinToolError::MissingUiSpec)
        );
        assert_eq!(
            parse_render_ui_arguments(r#"{"spec":[]}"#),
            Err(BuiltinToolError::MissingUiSpec)
        );
        assert_eq!(
            parse_render_ui_arguments(r#"{"spec":{"version":"ui-v1"}}"#),
            Ok(RenderUiArguments {
                spec: json!({ "version": "ui-v1" })
            })
        );
    }

    #[test]
    fn render_generated_arguments_require_an_object_source() {
        assert_eq!(
            parse_render_generated_arguments("{}"),
            Err(BuiltinToolError::MissingGeneratedSource)
        );
        assert_eq!(
            parse_render_generated_arguments(r#"{"source":{"html":"<p>x</p>"}}"#),
            Ok(RenderGeneratedArguments {
                source: json!({ "html": "<p>x</p>" })
            })
        );
    }

    #[test]
    fn web_search_arguments_trim_and_require_a_query() {
        assert_eq!(
            parse_web_search_arguments("{}"),
            Err(BuiltinToolError::MissingSearchQuery)
        );
        assert_eq!(
            parse_web_search_arguments(r#"{"query":"   "}"#),
            Err(BuiltinToolError::MissingSearchQuery)
        );
        assert_eq!(
            parse_web_search_arguments("not json"),
            Err(BuiltinToolError::MissingSearchQuery)
        );
        assert_eq!(
            parse_web_search_arguments(r#"{"query":" rust "}"#),
            Ok(WebSearchArguments {
                query: "rust".to_owned()
            })
        );
    }

    #[test]
    fn terminal_arguments_validate_the_command() {
        assert_eq!(
            parse_terminal_run_arguments("{}"),
            Err(BuiltinToolError::MissingCommand)
        );
        assert_eq!(
            parse_terminal_run_arguments(r#"{"command":"   "}"#),
            Err(BuiltinToolError::MissingCommand)
        );
        assert_eq!(
            parse_terminal_run_arguments(r#"{"command":"echo a\necho b"}"#),
            Err(BuiltinToolError::MultiLineCommand)
        );
        let long = format!(r#"{{"command":"{}"}}"#, "x".repeat(4_001));
        assert_eq!(
            parse_terminal_run_arguments(&long),
            Err(BuiltinToolError::CommandTooLong)
        );
        assert_eq!(
            parse_terminal_run_arguments(r#"{"command":" ls ","reason":" list "}"#),
            Ok(TerminalRunArguments {
                command: "ls".to_owned(),
                reason: Some("list".to_owned())
            })
        );
        assert_eq!(
            parse_terminal_run_arguments(r#"{"command":"ls","reason":"  "}"#),
            Ok(TerminalRunArguments {
                command: "ls".to_owned(),
                reason: None
            })
        );
    }

    #[test]
    fn terminal_session_validation_rejects_missing_and_busy_shells() {
        assert_eq!(
            validate_terminal_session(None),
            Err(BuiltinToolError::TerminalUnavailable)
        );
        let busy = terminal_state(true);
        assert_eq!(
            validate_terminal_session(Some(&busy)),
            Err(BuiltinToolError::ShellBusy)
        );
        let idle = terminal_state(false);
        assert_eq!(validate_terminal_session(Some(&idle)), Ok(()));
    }

    #[test]
    fn terminal_results_are_formatted_and_bounded() {
        let outcome = TerminalCommandOutcome {
            success: true,
            exit_code: Some(0),
            cwd: "/tmp".to_owned(),
            output: "hello".to_owned(),
            error: None,
        };
        assert_eq!(
            format_terminal_command_result(&outcome),
            "exit_code: 0\ncwd: /tmp\noutput:\nhello"
        );

        let empty = TerminalCommandOutcome {
            success: false,
            exit_code: None,
            cwd: String::new(),
            output: "   ".to_owned(),
            error: Some("spawn failed".to_owned()),
        };
        assert_eq!(
            format_terminal_command_result(&empty),
            "exit_code: unknown\ncwd: unknown\nerror: spawn failed\noutput:\n(no output)"
        );

        let long = TerminalCommandOutcome {
            success: true,
            exit_code: Some(0),
            cwd: "/tmp".to_owned(),
            output: "x".repeat(MAX_TERMINAL_TOOL_OUTPUT + 10),
            error: None,
        };
        let formatted = format_terminal_command_result(&long);
        assert!(formatted.ends_with("\n… (truncated)"));
    }

    #[test]
    fn launch_arguments_handle_quotes() {
        assert!(parse_launch_arguments("   ").is_empty());
        assert_eq!(
            parse_launch_arguments("open -a Safari"),
            vec!["open", "-a", "Safari"]
        );
        assert_eq!(
            parse_launch_arguments(r#"-a "Visual Studio Code" --new-window"#),
            vec!["-a", "Visual Studio Code", "--new-window"]
        );
        assert_eq!(
            parse_launch_arguments("--path '/tmp/my file' ''"),
            vec!["--path", "/tmp/my file", ""]
        );
    }

    #[tokio::test]
    async fn dispatch_returns_none_for_unknown_tools() {
        let executor = FakeExecutor::ok();
        let result = execute_builtin_tool(
            &executor,
            "mcp_server_tool",
            "{}",
            &CancelToken::new(),
        )
        .await;
        assert_eq!(result, None);
    }

    #[tokio::test]
    async fn dispatch_reports_ui_argument_errors_without_executing() {
        let executor = FakeExecutor::ok();
        let result = execute_builtin_tool(
            &executor,
            "render_ui",
            r#"{"spec":null}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(result.is_error);
        assert_eq!(result.content, "render_ui needs a `spec` object.");
        assert!(executor.calls.lock().is_empty());
    }

    #[tokio::test]
    async fn dispatch_returns_the_published_part() {
        let executor = FakeExecutor::ok();
        let result = execute_builtin_tool(
            &executor,
            "render_ui",
            r#"{"spec":{"version":"ui-v1","root":"r","elements":{}}}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(!result.is_error);
        assert_eq!(result.content, "published");
        assert_eq!(result.part, Some(json!({ "version": UI_SPEC_VERSION })));
    }

    #[tokio::test]
    async fn dispatch_surfaces_executor_ui_failures_as_tool_errors() {
        let mut executor = FakeExecutor::ok();
        executor.ui = Err("invalid spec".to_owned());
        let result = execute_builtin_tool(
            &executor,
            "render_generated",
            r#"{"source":{"html":"x"}}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(!result.is_error, "render_generated uses its own result");
        let result = execute_builtin_tool(
            &executor,
            "render_ui",
            r#"{"spec":{}}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(result.is_error);
        assert_eq!(result.content, "invalid spec");
    }

    #[tokio::test]
    async fn dispatch_returns_web_sources_and_query() {
        let executor = FakeExecutor::ok();
        let result = execute_builtin_tool(
            &executor,
            "web_search",
            r#"{"query":"rust"}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(!result.is_error);
        assert_eq!(result.content, "results");
        assert_eq!(result.query.as_deref(), Some("rust"));
        assert_eq!(result.sources.len(), 1);
        assert_eq!(executor.calls.lock()[0], "web_search:rust");
    }

    #[tokio::test]
    async fn dispatch_reports_web_search_failures_with_the_query() {
        let mut executor = FakeExecutor::ok();
        executor.search = Err("provider down".to_owned());
        let result = execute_builtin_tool(
            &executor,
            "web_search",
            r#"{"query":"rust"}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(result.is_error);
        assert_eq!(result.content, "provider down");
        assert_eq!(result.query.as_deref(), Some("rust"));
    }

    #[tokio::test]
    async fn dispatch_rejects_a_running_shell_before_execution() {
        let mut executor = FakeExecutor::ok();
        executor.state = Some(terminal_state(true));
        let result = execute_builtin_tool(
            &executor,
            "terminal_run",
            r#"{"command":"ls"}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(result.is_error);
        assert_eq!(result.content, TERMINAL_RUN_BUSY);
        assert!(executor.calls.lock().is_empty());
    }

    #[tokio::test]
    async fn dispatch_returns_terminal_success() {
        let executor = FakeExecutor::ok();
        let result = execute_builtin_tool(
            &executor,
            "terminal_run",
            r#"{"command":"echo hello"}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(!result.is_error);
        assert!(result.content.contains("exit_code: 0"));
        assert!(result.content.contains("output:\nhello"));
        assert_eq!(executor.calls.lock()[0], "terminal_run:echo hello:None");
    }

    #[tokio::test]
    async fn dispatch_marks_non_zero_exits_as_errors() {
        let mut executor = FakeExecutor::ok();
        executor.terminal = Ok(TerminalCommandOutcome {
            success: true,
            exit_code: Some(2),
            cwd: "/tmp".to_owned(),
            output: "nope".to_owned(),
            error: None,
        });
        let result = execute_builtin_tool(
            &executor,
            "terminal_run",
            r#"{"command":"false"}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(result.is_error);
        assert!(result.content.starts_with("exit_code: 2"));
    }

    #[tokio::test]
    async fn dispatch_marks_unsuccessful_runs_as_errors() {
        let mut executor = FakeExecutor::ok();
        executor.terminal = Ok(TerminalCommandOutcome {
            success: false,
            exit_code: Some(0),
            cwd: "/tmp".to_owned(),
            output: String::new(),
            error: None,
        });
        let result = execute_builtin_tool(
            &executor,
            "terminal_run",
            r#"{"command":"ls"}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(result.is_error);
    }

    #[tokio::test]
    async fn dispatch_reports_a_missing_terminal_session() {
        let mut executor = FakeExecutor::ok();
        executor.state = None;
        let result = execute_builtin_tool(
            &executor,
            "terminal_run",
            r#"{"command":"ls"}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(result.is_error);
        assert_eq!(
            result.content,
            "The terminal session is no longer available."
        );
    }

    #[tokio::test]
    async fn dispatch_reports_cancelled_terminal_runs() {
        let executor = FakeExecutor::ok();
        let cancel = CancelToken::new();
        cancel.cancel();
        let result = execute_builtin_tool(
            &executor,
            "terminal_run",
            r#"{"command":"ls"}"#,
            &cancel,
        )
        .await
        .unwrap_or_default();
        assert!(result.is_error);
        assert_eq!(result.content, "The request was cancelled.");
        assert!(executor.calls.lock().is_empty());
    }

    #[tokio::test]
    async fn dispatch_surfaces_terminal_executor_failures() {
        let mut executor = FakeExecutor::ok();
        executor.terminal = Err("The user denied this command.".to_owned());
        let result = execute_builtin_tool(
            &executor,
            "terminal_run",
            r#"{"command":"rm -rf build"}"#,
            &CancelToken::new(),
        )
        .await
        .unwrap_or_default();
        assert!(result.is_error);
        assert_eq!(result.content, "The user denied this command.");
    }

    #[test]
    fn tool_result_serializes_camel_case_fields() {
        let result = BuiltinToolResult {
            content: "x".to_owned(),
            is_error: true,
            sources: vec![BuiltinToolSource {
                title: "a".to_owned(),
                url: "b".to_owned(),
            }],
            query: Some("q".to_owned()),
            part: None,
        };
        assert_eq!(
            serde_json::to_value(&result).unwrap_or_default(),
            json!({
                "content": "x",
                "isError": true,
                "sources": [{ "title": "a", "url": "b" }],
                "query": "q"
            })
        );
    }
}
