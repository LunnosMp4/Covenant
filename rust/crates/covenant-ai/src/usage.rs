//! HTTP clients for the usage/billing screens.
//!
//! * OpenAI Admin (`GET /v1/organization/{costs,usage/completions,projects}`),
//!   bearer `adminApiKey`, paginated (max 12 pages).
//! * OpenCode Console (`/inference/go/v1/usage`, `/console/api/go/status`,
//!   `/console/api/usage/{summary,cost-by-day,models}?range=<n>d`), 15 s per
//!   request, five independent requests, legacy `/zen/go/v1/usage` when the Go
//!   route answers 404.
//!
//! Parsers are pure and live in `covenant_core::usage`; this module only returns
//! the raw payloads (plus the typed per-route errors) so a failing console route
//! never hides the others.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use covenant_core::usage::{OpenCodeUsageError, OpenCodeUsageErrorCode, UsageErrorCode};

use crate::http::{extract_error_message, DEFAULT_APP_VERSION};
use crate::transport::{HttpRequest, HttpTransport};

/// `OPENAI_API_BASE`.
pub const OPENAI_API_BASE: &str = "https://api.openai.com/v1";
/// OpenCode Console origin.
pub const OPENCODE_ORIGIN: &str = "https://opencode.ai";
/// Guard against pathological pagination (`MAX_PAGES`).
pub const MAX_ADMIN_PAGES: usize = 12;
/// Per-request timeout for the OpenCode console (`15_000`).
pub const OPENCODE_USAGE_TIMEOUT_MS: u64 = 15_000;
/// Admin key error message (`ADMIN_KEY_MISSING`).
pub const ADMIN_KEY_MISSING_MESSAGE: &str =
    "Add an OpenAI admin API key to load usage and cost metrics.";
/// OpenCode key error message (`KEY_MISSING`).
pub const OPENCODE_KEY_MISSING_MESSAGE: &str =
    "Add your OpenCode API key in AI → Providers & Keys.";

/// One OpenAI Admin failure, carrying the Settings error code.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct AdminUsageError {
    pub code: UsageErrorCode,
    pub message: String,
}

impl AdminUsageError {
    pub fn new(code: UsageErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// One OpenCode Console failure, carrying the Settings error code.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ConsoleUsageError {
    pub code: OpenCodeUsageErrorCode,
    pub message: String,
}

impl ConsoleUsageError {
    pub fn new(code: OpenCodeUsageErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// `mapStatusToErrorCode` for the OpenAI Admin client.
pub const fn map_admin_status(status: u16) -> UsageErrorCode {
    match status {
        401 | 403 => UsageErrorCode::Unauthorized,
        429 => UsageErrorCode::RateLimited,
        _ => UsageErrorCode::Unknown,
    }
}

/// `mapStatus` for the OpenCode console client.
pub const fn map_console_status(status: u16) -> OpenCodeUsageErrorCode {
    match status {
        401 => OpenCodeUsageErrorCode::Unauthorized,
        403 => OpenCodeUsageErrorCode::Forbidden,
        404 => OpenCodeUsageErrorCode::NotFound,
        429 => OpenCodeUsageErrorCode::RateLimited,
        _ => OpenCodeUsageErrorCode::Unknown,
    }
}

/// One Admin range query (`start_time`/`end_time` are unix seconds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageQuery {
    pub start_time: i64,
    pub end_time: i64,
    pub limit: u32,
    pub project_id: Option<String>,
}

impl UsageQuery {
    pub fn new(start_time: i64, end_time: i64, limit: u32) -> Self {
        Self {
            start_time,
            end_time,
            limit,
            project_id: None,
        }
    }

    pub fn with_project_id(mut self, project_id: impl Into<String>) -> Self {
        let project_id = project_id.into();
        let trimmed = project_id.trim();
        self.project_id = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        self
    }
}

/// A project row from `/organization/projects`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageProject {
    pub id: String,
    pub name: String,
    pub status: String,
}

// ---------------------------------------------------------------------------
// OpenAI Admin
// ---------------------------------------------------------------------------

/// OpenAI Admin usage/cost client.
pub struct OpenAiAdminClient {
    transport: Arc<dyn HttpTransport>,
    admin_key: String,
    base_url: String,
}

impl OpenAiAdminClient {
    pub fn new(transport: Arc<dyn HttpTransport>, admin_key: impl Into<String>) -> Self {
        Self {
            transport,
            admin_key: admin_key.into(),
            base_url: OPENAI_API_BASE.to_string(),
        }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// `/organization/costs` buckets (raw JSON, parser lives in core).
    pub async fn fetch_costs(&self, query: &UsageQuery) -> Result<Vec<Value>, AdminUsageError> {
        self.fetch_paginated(
            "/organization/costs",
            query,
            "line_item",
            "page",
            "next_page",
        )
        .await
    }

    /// `/organization/usage/completions` buckets (raw JSON).
    pub async fn fetch_completions_usage(
        &self,
        query: &UsageQuery,
    ) -> Result<Vec<Value>, AdminUsageError> {
        self.fetch_paginated(
            "/organization/usage/completions",
            query,
            "model",
            "page",
            "next_page",
        )
        .await
    }

    /// `/organization/projects` (cursor in `last_id`, max 12 pages).
    pub async fn fetch_projects(&self) -> Result<Vec<UsageProject>, AdminUsageError> {
        self.ensure_key()?;

        let mut projects = Vec::new();
        let mut after: Option<String> = None;

        for _ in 0..MAX_ADMIN_PAGES {
            let mut params: Vec<(String, String)> = vec![("limit".to_string(), "100".to_string())];
            if let Some(after) = after.as_deref() {
                params.push(("after".to_string(), after.to_string()));
            }
            let page = self.get_json("/organization/projects", &params).await?;
            if let Some(rows) = page.get("data").and_then(Value::as_array) {
                for row in rows {
                    let id = row.get("id").and_then(Value::as_str).unwrap_or_default();
                    projects.push(UsageProject {
                        id: id.to_string(),
                        name: row
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        status: row
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    });
                }
            }

            let has_more = page.get("has_more").and_then(Value::as_bool) == Some(true);
            let last_id = page
                .get("last_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            match last_id.filter(|_| has_more) {
                Some(last_id) => after = Some(last_id),
                None => break,
            }
        }

        Ok(projects)
    }

    fn ensure_key(&self) -> Result<(), AdminUsageError> {
        if self.admin_key.trim().is_empty() {
            Err(AdminUsageError::new(
                UsageErrorCode::AdminKeyMissing,
                ADMIN_KEY_MISSING_MESSAGE,
            ))
        } else {
            Ok(())
        }
    }

    fn base_params(query: &UsageQuery, group_by: &str) -> Vec<(String, String)> {
        let mut params = vec![
            ("start_time".to_string(), query.start_time.to_string()),
            ("end_time".to_string(), query.end_time.to_string()),
            ("bucket_width".to_string(), "1d".to_string()),
            ("group_by".to_string(), group_by.to_string()),
        ];
        if let Some(project_id) = query.project_id.as_deref() {
            params.push(("project_ids".to_string(), project_id.to_string()));
        }
        params.push(("limit".to_string(), query.limit.to_string()));
        params
    }

    async fn fetch_paginated(
        &self,
        path: &str,
        query: &UsageQuery,
        group_by: &str,
        page_param: &str,
        next_param: &str,
    ) -> Result<Vec<Value>, AdminUsageError> {
        self.ensure_key()?;

        let mut buckets = Vec::new();
        let mut page: Option<String> = None;

        for _ in 0..MAX_ADMIN_PAGES {
            let mut params = Self::base_params(query, group_by);
            if let Some(page) = page.as_deref() {
                params.push((page_param.to_string(), page.to_string()));
            }
            let payload = self.get_json(path, &params).await?;
            if let Some(data) = payload.get("data").and_then(Value::as_array) {
                buckets.extend(data.iter().cloned());
            }

            let has_more = payload.get("has_more").and_then(Value::as_bool) == Some(true);
            let next = payload
                .get(next_param)
                .and_then(Value::as_str)
                .map(str::to_string);
            match next.filter(|_| has_more) {
                Some(next) => page = Some(next),
                None => break,
            }
        }

        Ok(buckets)
    }

    async fn get_json(
        &self,
        path: &str,
        params: &[(String, String)],
    ) -> Result<Value, AdminUsageError> {
        let mut url = url::Url::parse(&format!("{}{}", self.base_url.trim_end_matches('/'), path))
            .map_err(|error| {
                AdminUsageError::new(
                    UsageErrorCode::Unknown,
                    format!("Invalid OpenAI API URL: {error}"),
                )
            })?;
        {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in params {
                pairs.append_pair(key, value);
            }
        }

        let request = HttpRequest::get(url.to_string()).with_headers([
            (
                "Authorization".to_string(),
                format!("Bearer {}", self.admin_key.trim()),
            ),
            ("Accept".to_string(), "application/json".to_string()),
            (
                "User-Agent".to_string(),
                crate::http::user_agent(DEFAULT_APP_VERSION),
            ),
        ]);

        let response = self.transport.send(request).await.map_err(|error| {
            AdminUsageError::new(
                UsageErrorCode::Network,
                format!("Could not reach the OpenAI API: {error}"),
            )
        })?;

        if !response.is_success() {
            let rejected = matches!(response.status, 401 | 403);
            let mut message = format!("OpenAI API returned {}", response.status);
            if rejected {
                message.push_str(" (admin key rejected)");
            }
            message.push('.');
            return Err(AdminUsageError::new(
                map_admin_status(response.status),
                message,
            ));
        }

        response.json_value().ok_or_else(|| {
            AdminUsageError::new(
                UsageErrorCode::Unknown,
                "OpenAI API returned an invalid JSON body.",
            )
        })
    }
}

// ---------------------------------------------------------------------------
// OpenCode Console
// ---------------------------------------------------------------------------

/// Raw payloads of the five independent console routes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OpenCodeUsagePayloads {
    pub go_usage: Option<Value>,
    pub go_status: Option<Value>,
    pub summary: Option<Value>,
    pub cost_by_day: Option<Value>,
    pub models: Option<Value>,
    pub errors: Vec<OpenCodeUsageError>,
}

impl OpenCodeUsagePayloads {
    /// First `UNAUTHORIZED`/`FORBIDDEN`, then `NETWORK`, then any error — the
    /// precedence `pickPrimaryError` uses.
    pub fn primary_error(&self) -> Option<&OpenCodeUsageError> {
        self.errors
            .iter()
            .find(|error| {
                matches!(
                    error.code,
                    OpenCodeUsageErrorCode::Unauthorized | OpenCodeUsageErrorCode::Forbidden
                )
            })
            .or_else(|| {
                self.errors
                    .iter()
                    .find(|error| error.code == OpenCodeUsageErrorCode::Network)
            })
            .or_else(|| self.errors.first())
    }

    /// Whether at least one screen can be painted.
    pub fn has_data(&self) -> bool {
        self.go_usage.is_some() || self.go_status.is_some() || self.summary.is_some()
    }
}

/// OpenCode Console usage client.
pub struct OpenCodeUsageClient {
    transport: Arc<dyn HttpTransport>,
    api_key: String,
    origin: String,
    version: String,
}

impl OpenCodeUsageClient {
    pub fn new(transport: Arc<dyn HttpTransport>, api_key: impl Into<String>) -> Self {
        Self {
            transport,
            api_key: api_key.into(),
            origin: OPENCODE_ORIGIN.to_string(),
            version: DEFAULT_APP_VERSION.to_string(),
        }
    }

    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = origin.into();
        self
    }

    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }

    /// `GET /inference/go/v1/usage`.
    pub async fn fetch_go_usage(&self) -> Result<Value, ConsoleUsageError> {
        self.request_json("/inference/go/v1/usage").await
    }

    /// `GET /console/api/go/status`.
    pub async fn fetch_go_status(&self) -> Result<Value, ConsoleUsageError> {
        self.request_json("/console/api/go/status").await
    }

    /// `GET /console/api/usage/summary?range=<n>d`.
    pub async fn fetch_summary(&self, range_days: u32) -> Result<Value, ConsoleUsageError> {
        self.request_json(&format!("/console/api/usage/summary?range={range_days}d"))
            .await
    }

    /// `GET /console/api/usage/cost-by-day?range=<n>d`.
    pub async fn fetch_cost_by_day(&self, range_days: u32) -> Result<Value, ConsoleUsageError> {
        self.request_json(&format!(
            "/console/api/usage/cost-by-day?range={range_days}d"
        ))
        .await
    }

    /// `GET /console/api/usage/models?range=<n>d`.
    pub async fn fetch_models(&self, range_days: u32) -> Result<Value, ConsoleUsageError> {
        self.request_json(&format!("/console/api/usage/models?range={range_days}d"))
            .await
    }

    /// Legacy Go meters (`/zen/go/v1/usage`), only used after a 404.
    pub async fn fetch_go_usage_legacy(&self) -> Result<Value, ConsoleUsageError> {
        self.request_json("/zen/go/v1/usage").await
    }

    /// Runs the five routes concurrently; each failure is recorded
    /// independently. A 404 on the Go route triggers the legacy fallback.
    pub async fn fetch_snapshot(&self, range_days: u32) -> OpenCodeUsagePayloads {
        if self.api_key.trim().is_empty() {
            return OpenCodeUsagePayloads {
                errors: vec![OpenCodeUsageError {
                    source: "opencode".to_string(),
                    code: OpenCodeUsageErrorCode::KeyMissing,
                    message: OPENCODE_KEY_MISSING_MESSAGE.to_string(),
                }],
                ..OpenCodeUsagePayloads::default()
            };
        }

        let (go_usage, go_status, summary, cost_by_day, models) = futures_util::future::join5(
            self.fetch_go_usage(),
            self.fetch_go_status(),
            self.fetch_summary(range_days),
            self.fetch_cost_by_day(range_days),
            self.fetch_models(range_days),
        )
        .await;

        let mut payloads = OpenCodeUsagePayloads::default();
        let mut errors = Vec::new();

        // Preserve the audit's error order: go usage, go status, summary,
        // cost-by-day, models (the legacy fallback is appended last).
        payloads.go_usage = record("go usage", go_usage, &mut errors);
        payloads.go_status = record("go status", go_status, &mut errors);
        payloads.summary = record("usage summary", summary, &mut errors);
        payloads.cost_by_day = record("usage cost by day", cost_by_day, &mut errors);
        payloads.models = record("usage models", models, &mut errors);

        if payloads.go_usage.is_none()
            && errors
                .first()
                .is_some_and(|error| error.code == OpenCodeUsageErrorCode::NotFound)
        {
            let legacy = self.fetch_go_usage_legacy().await;
            payloads.go_usage = record("go usage (zen)", legacy, &mut errors);
        }

        payloads.errors = errors;
        payloads
    }

    async fn request_json(&self, path: &str) -> Result<Value, ConsoleUsageError> {
        if self.api_key.trim().is_empty() {
            return Err(ConsoleUsageError::new(
                OpenCodeUsageErrorCode::KeyMissing,
                OPENCODE_KEY_MISSING_MESSAGE,
            ));
        }

        let url = format!("{}{}", self.origin.trim_end_matches('/'), path);
        let request = HttpRequest::get(url).with_headers([
            (
                "Authorization".to_string(),
                format!("Bearer {}", self.api_key.trim()),
            ),
            ("Accept".to_string(), "application/json".to_string()),
            (
                "User-Agent".to_string(),
                crate::http::user_agent(&self.version),
            ),
        ]);
        let request = request.with_timeout_ms(Some(OPENCODE_USAGE_TIMEOUT_MS));

        let response = self.transport.send(request).await.map_err(|error| {
            let message = if error.is_timeout() {
                format!(
                    "Request timed out after {}s.",
                    Duration::from_millis(OPENCODE_USAGE_TIMEOUT_MS).as_secs()
                )
            } else {
                error.to_string()
            };
            ConsoleUsageError::new(
                OpenCodeUsageErrorCode::Network,
                format!("{path}: {message}"),
            )
        })?;

        if !response.is_success() {
            let detail = response.text().trim().chars().take(200).collect::<String>();
            let detail = extract_error_message(&detail).unwrap_or(detail);
            let message = if detail.is_empty() {
                format!("{path} returned {}", response.status)
            } else {
                format!("{path} returned {}: {detail}", response.status)
            };
            return Err(ConsoleUsageError::new(
                map_console_status(response.status),
                message,
            ));
        }

        response.json_value().ok_or_else(|| {
            ConsoleUsageError::new(
                OpenCodeUsageErrorCode::Unknown,
                format!("{path}: invalid JSON body."),
            )
        })
    }
}

fn record(
    source: &str,
    result: Result<Value, ConsoleUsageError>,
    errors: &mut Vec<OpenCodeUsageError>,
) -> Option<Value> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::warn!(
                source,
                code = ?error.code,
                message = %error.message,
                "OpenCode usage request failed"
            );
            errors.push(OpenCodeUsageError {
                source: source.to_string(),
                code: error.code,
                message: error.message,
            });
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Config helpers
// ---------------------------------------------------------------------------

/// `ADMIN_KEY_MISSING` guard used by the settings IPC before any request.
pub fn require_admin_key(admin_key: &str) -> Result<(), AdminUsageError> {
    if admin_key.trim().is_empty() {
        Err(AdminUsageError::new(
            UsageErrorCode::AdminKeyMissing,
            ADMIN_KEY_MISSING_MESSAGE,
        ))
    } else {
        Ok(())
    }
}

/// Builds a usage range in unix seconds (`start = end - days * 86 400`).
pub fn usage_range(now_ms: i64, range_days: u32) -> (i64, i64) {
    let end_time = now_ms / 1_000;
    let start_time = end_time - i64::from(range_days) * 86_400;
    (start_time, end_time)
}

/// Small helper for the settings panel: the two Admin queries of a range.
pub async fn fetch_admin_range(
    client: &OpenAiAdminClient,
    query: &UsageQuery,
) -> Result<(Vec<Value>, Vec<Value>), AdminUsageError> {
    let (costs, usage) = futures_util::future::join(
        client.fetch_costs(query),
        client.fetch_completions_usage(query),
    )
    .await;
    Ok((costs?, usage?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{MockResponse, MockTransport};
    use serde_json::json;

    fn transport() -> Arc<MockTransport> {
        Arc::new(MockTransport::new())
    }

    fn admin() -> (Arc<MockTransport>, OpenAiAdminClient) {
        let transport = transport();
        let client = OpenAiAdminClient::new(transport.clone(), "admin-key");
        (transport, client)
    }

    fn query() -> UsageQuery {
        UsageQuery::new(1_000, 2_000, 30)
    }

    #[test]
    fn status_codes_map_to_the_settings_error_codes() {
        assert_eq!(map_admin_status(401), UsageErrorCode::Unauthorized);
        assert_eq!(map_admin_status(403), UsageErrorCode::Unauthorized);
        assert_eq!(map_admin_status(429), UsageErrorCode::RateLimited);
        assert_eq!(map_admin_status(500), UsageErrorCode::Unknown);

        assert_eq!(
            map_console_status(401),
            OpenCodeUsageErrorCode::Unauthorized
        );
        assert_eq!(map_console_status(403), OpenCodeUsageErrorCode::Forbidden);
        assert_eq!(map_console_status(404), OpenCodeUsageErrorCode::NotFound);
        assert_eq!(map_console_status(429), OpenCodeUsageErrorCode::RateLimited);
        assert_eq!(map_console_status(500), OpenCodeUsageErrorCode::Unknown);
    }

    #[tokio::test]
    async fn missing_admin_key_short_circuits() {
        let transport = transport();
        let client = OpenAiAdminClient::new(transport.clone(), "   ");
        let error = client.fetch_costs(&query()).await.expect_err("missing key");
        assert_eq!(error.code, UsageErrorCode::AdminKeyMissing);
        assert_eq!(error.message, ADMIN_KEY_MISSING_MESSAGE);
        assert_eq!(transport.request_count(), 0);
        assert!(require_admin_key(" ").is_err());
        assert!(require_admin_key("key").is_ok());
    }

    #[tokio::test]
    async fn costs_are_paginated_and_query_params_match_the_audit() {
        let (transport, client) = admin();
        transport.enqueue_json(&json!({
            "data": [{ "start_time": 1, "results": [] }],
            "has_more": true,
            "next_page": "p2"
        }));
        transport.enqueue_json(&json!({
            "data": [{ "start_time": 2, "results": [] }],
            "has_more": false
        }));

        let buckets = client
            .fetch_costs(&query().with_project_id("proj_1"))
            .await
            .expect("costs");
        assert_eq!(buckets.len(), 2);
        assert_eq!(transport.request_count(), 2);

        let requests = transport.requests();
        let first = &requests[0];
        assert!(first.url.contains("start_time=1000"));
        assert!(first.url.contains("end_time=2000"));
        assert!(first.url.contains("bucket_width=1d"));
        assert!(first.url.contains("group_by=line_item"));
        assert!(first.url.contains("project_ids=proj_1"));
        assert!(first.url.contains("limit=30"));
        assert_eq!(first.header("authorization"), Some("Bearer admin-key"));
        assert!(requests[1].url.contains("page=p2"));
    }

    #[tokio::test]
    async fn completions_usage_groups_by_model() {
        let (transport, client) = admin();
        transport.enqueue_json(&json!({ "data": [], "has_more": false }));
        client
            .fetch_completions_usage(&query())
            .await
            .expect("usage");
        let request = transport.last_request().expect("request");
        assert!(request.url.contains("/organization/usage/completions"));
        assert!(request.url.contains("group_by=model"));
    }

    #[tokio::test]
    async fn admin_errors_map_to_codes_and_messages() {
        let (transport, client) = admin();
        transport.enqueue(MockResponse::new(401, b"".to_vec()));
        let error = client.fetch_costs(&query()).await.expect_err("401");
        assert_eq!(error.code, UsageErrorCode::Unauthorized);
        assert_eq!(
            error.message,
            "OpenAI API returned 401 (admin key rejected)."
        );

        transport.enqueue(MockResponse::new(429, b"".to_vec()));
        let error = client.fetch_costs(&query()).await.expect_err("429");
        assert_eq!(error.code, UsageErrorCode::RateLimited);
        assert_eq!(error.message, "OpenAI API returned 429.");

        transport.enqueue(MockResponse::new(200, b"not json".to_vec()));
        let error = client.fetch_costs(&query()).await.expect_err("json");
        assert_eq!(error.code, UsageErrorCode::Unknown);
    }

    #[tokio::test]
    async fn admin_network_errors_are_reported() {
        let transport = transport();
        let client = OpenAiAdminClient::new(transport, "key");
        // No response queued: MockTransport reports a transport error.
        let error = client.fetch_costs(&query()).await.expect_err("network");
        assert_eq!(error.code, UsageErrorCode::Network);
        assert!(error.message.starts_with("Could not reach the OpenAI API:"));
    }

    #[tokio::test]
    async fn projects_follow_the_cursor() {
        let (transport, client) = admin();
        transport.enqueue_json(&json!({
            "data": [{ "id": "p1", "name": "One", "status": "active" }],
            "has_more": true,
            "last_id": "p1"
        }));
        transport.enqueue_json(&json!({
            "data": [{ "id": "p2", "name": "Two", "status": "archived" }],
            "has_more": false
        }));

        let projects = client.fetch_projects().await.expect("projects");
        assert_eq!(
            projects,
            vec![
                UsageProject {
                    id: "p1".into(),
                    name: "One".into(),
                    status: "active".into()
                },
                UsageProject {
                    id: "p2".into(),
                    name: "Two".into(),
                    status: "archived".into()
                },
            ]
        );
        assert!(transport.requests()[1].url.contains("after=p1"));
        assert!(transport.requests()[0].url.contains("limit=100"));
    }

    #[tokio::test]
    async fn opencode_routes_degrade_independently() {
        let transport = transport();
        let client = OpenCodeUsageClient::new(transport.clone(), "go-key")
            .with_origin("https://opencode.test");

        transport.enqueue_for(
            "/inference/go/v1/usage",
            MockResponse::json(&json!({ "usage": { "rolling": 10 } })),
        );
        transport.enqueue_for("/console/api/go/status", MockResponse::status(403));
        transport.enqueue_for(
            "/console/api/usage/summary",
            MockResponse::json(&json!({ "total": 3 })),
        );
        transport.enqueue_for("/console/api/usage/cost-by-day", MockResponse::status(500));
        transport.enqueue_for(
            "/console/api/usage/models",
            MockResponse::new(200, b"nope".to_vec()),
        );

        let payloads = client.fetch_snapshot(30).await;
        assert!(payloads.go_usage.is_some());
        assert!(payloads.summary.is_some());
        assert!(payloads.go_status.is_none());
        assert!(payloads.cost_by_day.is_none());
        assert!(payloads.models.is_none());
        assert!(payloads.has_data());
        assert_eq!(payloads.errors.len(), 3);

        let codes: Vec<_> = payloads.errors.iter().map(|error| error.code).collect();
        assert_eq!(
            codes,
            vec![
                OpenCodeUsageErrorCode::Forbidden,
                OpenCodeUsageErrorCode::Unknown,
                OpenCodeUsageErrorCode::Unknown
            ]
        );
        assert_eq!(payloads.errors[0].source, "go status");
        assert_eq!(payloads.errors[1].source, "usage cost by day");
        assert_eq!(
            payloads.primary_error().map(|error| error.code),
            Some(OpenCodeUsageErrorCode::Forbidden)
        );

        let request = transport
            .requests()
            .into_iter()
            .find(|request| request.url.contains("summary"))
            .expect("summary request");
        assert!(request
            .url
            .ends_with("/console/api/usage/summary?range=30d"));
        assert_eq!(request.header("authorization"), Some("Bearer go-key"));
        assert_eq!(request.timeout_ms, Some(OPENCODE_USAGE_TIMEOUT_MS));
        let expected_agent = crate::http::user_agent(DEFAULT_APP_VERSION);
        assert_eq!(request.header("user-agent"), Some(expected_agent.as_str()));
    }

    #[tokio::test]
    async fn opencode_legacy_usage_is_used_after_a_404() {
        let transport = transport();
        let client = OpenCodeUsageClient::new(transport.clone(), "go-key");
        transport.enqueue_for("/inference/go/v1/usage", MockResponse::status(404));
        transport.enqueue_for(
            "/zen/go/v1/usage",
            MockResponse::json(&json!({ "usage": { "rolling": 1 } })),
        );
        transport.enqueue_for("/console/api/go/status", MockResponse::json(&json!({})));
        transport.enqueue_for("/console/api/usage/summary", MockResponse::json(&json!({})));
        transport.enqueue_for(
            "/console/api/usage/cost-by-day",
            MockResponse::json(&json!({})),
        );
        transport.enqueue_for("/console/api/usage/models", MockResponse::json(&json!({})));

        let payloads = client.fetch_snapshot(7).await;
        assert!(payloads.go_usage.is_some());
        assert_eq!(payloads.errors.len(), 1);
        assert_eq!(payloads.errors[0].source, "go usage");
        assert_eq!(payloads.errors[0].code, OpenCodeUsageErrorCode::NotFound);
    }

    #[tokio::test]
    async fn opencode_missing_key_reports_key_missing() {
        let transport = transport();
        let client = OpenCodeUsageClient::new(transport.clone(), "");
        let payloads = client.fetch_snapshot(30).await;
        assert_eq!(payloads.errors.len(), 1);
        assert_eq!(payloads.errors[0].code, OpenCodeUsageErrorCode::KeyMissing);
        assert_eq!(payloads.errors[0].message, OPENCODE_KEY_MISSING_MESSAGE);
        assert_eq!(transport.request_count(), 0);

        let error = client.fetch_summary(30).await.expect_err("key");
        assert_eq!(error.code, OpenCodeUsageErrorCode::KeyMissing);
    }

    #[tokio::test]
    async fn opencode_erroneous_bodies_keep_the_detail() {
        let transport = transport();
        let client = OpenCodeUsageClient::new(transport.clone(), "go-key");
        transport.enqueue(MockResponse::new(
            401,
            b"{\"error\":{\"message\":\"key rejected\"}}".to_vec(),
        ));
        let error = client.fetch_go_status().await.expect_err("401");
        assert_eq!(error.code, OpenCodeUsageErrorCode::Unauthorized);
        assert_eq!(
            error.message,
            "/console/api/go/status returned 401: key rejected"
        );
    }

    #[test]
    fn range_math_and_empty_payloads() {
        let (start, end) = usage_range(1_700_000_000_000, 7);
        assert_eq!(end, 1_700_000_000);
        assert_eq!(start, end - 7 * 86_400);
    }
}
