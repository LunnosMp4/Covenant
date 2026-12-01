//! Usage & billing: OpenAI organization usage/cost payloads and the OpenCode
//! Console endpoints.
//!
//! Parsers are pure and tolerate missing/extra fields, mirroring
//! `src/shared/system/usage.ts` and `src/shared/ai/opencodeUsage.ts`. The HTTP
//! clients only orchestrate those parsers through
//! [`crate::transport::HttpTransport`], so tests use captured-shape fixtures.

use std::time::Duration;

use covenant_core::models::{chat_model_pricing, ChatModelPricing, CHAT_MODEL_PRICING};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::provider::OPENAI_API_BASE;
use crate::transport::{HttpRequest, HttpTransport};

/// Ranges offered by the settings page.
pub const USAGE_RANGE_OPTIONS: [u32; 3] = [7, 30, 90];
/// Default range.
pub const DEFAULT_USAGE_RANGE_DAYS: u32 = 30;
/// OpenCode reports amounts in micro-cents.
pub const MICRO_CENTS_PER_USD: f64 = 100_000_000.0;
/// One day in seconds.
pub const DAY_SECONDS: i64 = 24 * 60 * 60;
/// Per-request timeout for the OpenCode Console calls.
pub const OPENCODE_USAGE_TIMEOUT_MS: u64 = 15_000;
/// Page cap for OpenAI Admin pagination.
pub const MAX_USAGE_PAGES: u32 = 12;

/// `7 | 30 | 90`, anything else becomes 30.
pub fn normalize_usage_range_days(value: Option<u32>) -> u32 {
    match value {
        Some(value) if USAGE_RANGE_OPTIONS.contains(&value) => value,
        _ => DEFAULT_USAGE_RANGE_DAYS,
    }
}

/// JSON/string-friendly variant of [`normalize_usage_range_days`].
pub fn normalize_usage_range_days_json(value: Option<&Value>) -> u32 {
    let numeric = match value {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    let rounded = numeric
        .filter(|value| value.is_finite())
        .map(|value| value.round() as u32);
    normalize_usage_range_days(rounded)
}

// ---------------------------------------------------------------------------
// Aggregated metrics
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCostPoint {
    pub start_time: i64,
    pub end_time: i64,
    pub amount: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageServiceBreakdown {
    pub label: String,
    pub amount: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantity: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageModelBreakdown {
    pub model: String,
    pub requests: f64,
    pub input_tokens: f64,
    pub cached_input_tokens: f64,
    pub output_tokens: f64,
    pub estimated_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowance: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageMetrics {
    pub range_days: u32,
    pub start_time: i64,
    pub end_time: i64,
    pub fetched_at: i64,
    pub currency: String,
    pub total_cost: f64,
    pub total_requests: f64,
    pub total_input_tokens: f64,
    pub total_output_tokens: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cached_input_tokens: Option<f64>,
    pub daily: Vec<UsageCostPoint>,
    pub by_service: Vec<UsageServiceBreakdown>,
    pub by_model: Vec<UsageModelBreakdown>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowance: Option<f64>,
}

/// A project listed by the Admin API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageProject {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// Resolves pricing for a model id: exact, then undated snapshot, then longest
/// prefix. Mirrors `resolveModelPricing`.
pub fn resolve_model_pricing(model_id: &str) -> Option<ChatModelPricing> {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(pricing) = chat_model_pricing(trimmed) {
        return Some(pricing);
    }
    let undated = covenant_core::models::base_model_id(trimmed);
    if undated != trimmed {
        if let Some(pricing) = chat_model_pricing(undated) {
            return Some(pricing);
        }
    }
    CHAT_MODEL_PRICING
        .iter()
        .filter(|(key, _)| undated.starts_with(*key))
        .max_by_key(|(key, _)| key.len())
        .map(|(_, pricing)| *pricing)
}

// ---------------------------------------------------------------------------
// OpenAI raw payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Money {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OrganizationCostsResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<Money>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_item: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantity: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OrganizationCostsBucket {
    pub start_time: i64,
    pub end_time: i64,
    #[serde(default)]
    pub results: Vec<OrganizationCostsResult>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OrganizationCostsResponse {
    #[serde(default)]
    pub data: Vec<OrganizationCostsBucket>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OrganizationUsageCompletionsResult {
    #[serde(default)]
    pub input_tokens: f64,
    #[serde(default)]
    pub output_tokens: f64,
    #[serde(default)]
    pub num_model_requests: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cached_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OrganizationUsageBucket {
    pub start_time: i64,
    pub end_time: i64,
    #[serde(default)]
    pub results: Vec<OrganizationUsageCompletionsResult>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OrganizationCompletionsUsageResponse {
    #[serde(default)]
    pub data: Vec<OrganizationUsageBucket>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OrganizationProjectsResponse {
    #[serde(default)]
    pub data: Vec<UsageProject>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_id: Option<String>,
}

fn number(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
}

fn integer(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .unwrap_or(0),
        _ => 0,
    }
}

fn string(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_string)
}

/// Parses `GET /organization/costs`.
pub fn parse_organization_costs(payload: &Value) -> OrganizationCostsResponse {
    let mut response = OrganizationCostsResponse {
        has_more: payload
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        next_page: string(payload.get("next_page")),
        ..OrganizationCostsResponse::default()
    };
    let Some(buckets) = payload.get("data").and_then(Value::as_array) else {
        return response;
    };
    for bucket in buckets {
        let results = bucket
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| OrganizationCostsResult {
                        amount: item.get("amount").map(|amount| Money {
                            value: number(amount.get("value")),
                            currency: string(amount.get("currency")),
                        }),
                        line_item: string(item.get("line_item")),
                        project_id: string(item.get("project_id")),
                        api_key_id: string(item.get("api_key_id")),
                        quantity: number(item.get("quantity")),
                    })
                    .collect()
            })
            .unwrap_or_default();
        response.data.push(OrganizationCostsBucket {
            start_time: integer(bucket.get("start_time")),
            end_time: integer(bucket.get("end_time")),
            results,
        });
    }
    response
}

/// Parses `GET /organization/usage/completions`.
pub fn parse_organization_usage(payload: &Value) -> OrganizationCompletionsUsageResponse {
    let mut response = OrganizationCompletionsUsageResponse {
        has_more: payload
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        next_page: string(payload.get("next_page")),
        ..OrganizationCompletionsUsageResponse::default()
    };
    let Some(buckets) = payload.get("data").and_then(Value::as_array) else {
        return response;
    };
    for bucket in buckets {
        let results = bucket
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| OrganizationUsageCompletionsResult {
                        input_tokens: number(item.get("input_tokens")).unwrap_or(0.0),
                        output_tokens: number(item.get("output_tokens")).unwrap_or(0.0),
                        num_model_requests: number(item.get("num_model_requests")).unwrap_or(0.0),
                        input_cached_tokens: number(item.get("input_cached_tokens")),
                        model: string(item.get("model")),
                    })
                    .collect()
            })
            .unwrap_or_default();
        response.data.push(OrganizationUsageBucket {
            start_time: integer(bucket.get("start_time")),
            end_time: integer(bucket.get("end_time")),
            results,
        });
    }
    response
}

/// Parses `GET /organization/projects`.
pub fn parse_organization_projects(payload: &Value) -> OrganizationProjectsResponse {
    OrganizationProjectsResponse {
        data: payload
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let id = string(item.get("id"))?;
                        Some(UsageProject {
                            id,
                            name: string(item.get("name")).unwrap_or_default(),
                            status: string(item.get("status")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        has_more: payload
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        last_id: string(payload.get("last_id")),
    }
}

/// Inputs for [`build_usage_metrics`].
#[derive(Debug, Clone)]
pub struct BuildUsageMetricsInput<'a> {
    pub range_days: u32,
    pub start_time: i64,
    pub end_time: i64,
    pub cost_buckets: &'a [OrganizationCostsBucket],
    pub usage_buckets: &'a [OrganizationUsageBucket],
    pub now_ms: Option<i64>,
}

/// Aggregates Admin API buckets into the renderer's metrics shape.
pub fn build_usage_metrics(input: &BuildUsageMetricsInput<'_>) -> UsageMetrics {
    let mut cost_buckets: Vec<&OrganizationCostsBucket> = input.cost_buckets.iter().collect();
    cost_buckets.sort_by_key(|bucket| bucket.start_time);
    let daily: Vec<UsageCostPoint> = cost_buckets
        .iter()
        .map(|bucket| UsageCostPoint {
            start_time: bucket.start_time,
            end_time: bucket.end_time,
            amount: bucket
                .results
                .iter()
                .map(|result| {
                    result
                        .amount
                        .as_ref()
                        .and_then(|money| money.value)
                        .unwrap_or(0.0)
                })
                .sum(),
        })
        .collect();

    let mut currency = "usd".to_string();
    let mut service_totals: Vec<(String, f64, f64)> = Vec::new();
    for bucket in input.cost_buckets {
        for result in &bucket.results {
            let label = result
                .line_item
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("Other")
                .to_string();
            let amount = result
                .amount
                .as_ref()
                .and_then(|money| money.value)
                .unwrap_or(0.0);
            let quantity = result.quantity.unwrap_or(0.0);
            match service_totals
                .iter_mut()
                .find(|(existing, _, _)| *existing == label)
            {
                Some(entry) => {
                    entry.1 += amount;
                    entry.2 += quantity;
                }
                None => service_totals.push((label, amount, quantity)),
            }
            if let Some(found) = result
                .amount
                .as_ref()
                .and_then(|money| money.currency.as_deref())
            {
                currency = found.to_string();
            }
        }
    }
    let mut by_service: Vec<UsageServiceBreakdown> = service_totals
        .into_iter()
        .map(|(label, amount, quantity)| UsageServiceBreakdown {
            label,
            amount,
            quantity: (quantity != 0.0).then_some(quantity),
        })
        .collect();
    by_service.sort_by(|left, right| {
        right
            .amount
            .partial_cmp(&left.amount)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut model_totals: Vec<(String, f64, f64, f64, f64)> = Vec::new();
    let mut total_requests = 0.0;
    let mut total_input_tokens = 0.0;
    let mut total_output_tokens = 0.0;
    for bucket in input.usage_buckets {
        for result in &bucket.results {
            let model = result
                .model
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or("Unknown")
                .to_string();
            let input_tokens = result.input_tokens;
            let cached_input_tokens = result.input_cached_tokens.unwrap_or(0.0).min(input_tokens);
            let output_tokens = result.output_tokens;
            let requests = result.num_model_requests;
            match model_totals
                .iter_mut()
                .find(|(existing, _, _, _, _)| *existing == model)
            {
                Some(entry) => {
                    entry.1 += requests;
                    entry.2 += input_tokens;
                    entry.3 += cached_input_tokens;
                    entry.4 += output_tokens;
                }
                None => model_totals.push((
                    model,
                    requests,
                    input_tokens,
                    cached_input_tokens,
                    output_tokens,
                )),
            }
            total_requests += requests;
            total_input_tokens += input_tokens;
            total_output_tokens += output_tokens;
        }
    }

    let mut by_model: Vec<UsageModelBreakdown> = model_totals
        .into_iter()
        .map(
            |(model, requests, input_tokens, cached_input_tokens, output_tokens)| {
                let estimated_cost = resolve_model_pricing(&model).map(|pricing| {
                    let uncached = (input_tokens - cached_input_tokens).max(0.0);
                    (uncached * pricing.input_per_million
                        + cached_input_tokens * pricing.cached_input_per_million
                        + output_tokens * pricing.output_per_million)
                        / 1_000_000.0
                });
                UsageModelBreakdown {
                    model,
                    requests,
                    input_tokens,
                    cached_input_tokens,
                    output_tokens,
                    estimated_cost,
                    allowance: None,
                }
            },
        )
        .collect();
    by_model.sort_by(|left, right| {
        let left_cost = left.estimated_cost.unwrap_or(-1.0);
        let right_cost = right.estimated_cost.unwrap_or(-1.0);
        right_cost
            .partial_cmp(&left_cost)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                (right.input_tokens + right.output_tokens)
                    .partial_cmp(&(left.input_tokens + left.output_tokens))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let total_cost = daily.iter().map(|point| point.amount).sum();

    UsageMetrics {
        range_days: input.range_days,
        start_time: input.start_time,
        end_time: input.end_time,
        fetched_at: input.now_ms.unwrap_or(0),
        currency,
        total_cost,
        total_requests,
        total_input_tokens,
        total_output_tokens,
        total_cached_input_tokens: None,
        daily,
        by_service,
        by_model,
        allowance: None,
    }
}

// ---------------------------------------------------------------------------
// OpenAI Admin requests
// ---------------------------------------------------------------------------

fn admin_url(path: &str) -> String {
    format!("{OPENAI_API_BASE}{path}")
}

fn admin_headers(api_key: &str, request: HttpRequest) -> HttpRequest {
    request
        .with_header("Authorization", format!("Bearer {api_key}"))
        .with_header("Accept", "application/json")
}

fn with_query(base: &str, pairs: &[(&str, String)]) -> String {
    match Url::parse(base) {
        Ok(mut url) => {
            {
                let mut query = url.query_pairs_mut();
                for (key, value) in pairs {
                    query.append_pair(key, value);
                }
            }
            url.to_string()
        }
        Err(_) => base.to_string(),
    }
}

/// `GET /organization/costs` for the given window.
pub fn openai_costs_request(
    api_key: &str,
    start_time: i64,
    end_time: i64,
    project_ids: &[String],
    page: Option<&str>,
) -> HttpRequest {
    let mut pairs = vec![
        ("start_time", start_time.to_string()),
        ("end_time", end_time.to_string()),
        ("bucket_width", "1d".to_string()),
        ("group_by", "line_item".to_string()),
        ("limit", "31".to_string()),
    ];
    for project_id in project_ids {
        pairs.push(("project_ids[]", project_id.clone()));
    }
    if let Some(page) = page {
        pairs.push(("page", page.to_string()));
    }
    admin_headers(
        api_key,
        HttpRequest::get(with_query(&admin_url("/organization/costs"), &pairs)),
    )
}

/// `GET /organization/usage/completions` for the given window.
pub fn openai_usage_request(
    api_key: &str,
    start_time: i64,
    end_time: i64,
    project_ids: &[String],
    page: Option<&str>,
) -> HttpRequest {
    let mut pairs = vec![
        ("start_time", start_time.to_string()),
        ("end_time", end_time.to_string()),
        ("bucket_width", "1d".to_string()),
        ("group_by", "model".to_string()),
        ("limit", "31".to_string()),
    ];
    for project_id in project_ids {
        pairs.push(("project_ids[]", project_id.clone()));
    }
    if let Some(page) = page {
        pairs.push(("page", page.to_string()));
    }
    admin_headers(
        api_key,
        HttpRequest::get(with_query(
            &admin_url("/organization/usage/completions"),
            &pairs,
        )),
    )
}

/// `GET /organization/projects`.
pub fn openai_projects_request(api_key: &str, after: Option<&str>) -> HttpRequest {
    let mut pairs = vec![("limit", "100".to_string())];
    if let Some(after) = after {
        pairs.push(("after", after.to_string()));
    }
    admin_headers(
        api_key,
        HttpRequest::get(with_query(&admin_url("/organization/projects"), &pairs)),
    )
}

// ---------------------------------------------------------------------------
// OpenCode usage
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OpenCodeUsageErrorCode {
    KeyMissing,
    Unauthorized,
    Forbidden,
    NotFound,
    RateLimited,
    Network,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeUsageError {
    pub source: String,
    pub code: OpenCodeUsageErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeUsageMeter {
    pub percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limited: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeUsageMeters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<OpenCodeUsageMeter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub week: Option<OpenCodeUsageMeter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub month: Option<OpenCodeUsageMeter>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeUsageGo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_ends_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_at_period_end: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_balance: Option<bool>,
    #[serde(default)]
    pub meters: OpenCodeUsageMeters,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCodeUsageSnapshot {
    pub fetched_at: i64,
    pub range_days: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go: Option<OpenCodeUsageGo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend: Option<UsageMetrics>,
    #[serde(default)]
    pub errors: Vec<OpenCodeUsageError>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OpenCodeUsageResult {
    Ok(OpenCodeUsageSnapshot),
    Err {
        code: OpenCodeUsageErrorCode,
        message: String,
    },
}

fn as_record(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    value.as_object().filter(|object| !object.is_empty())
}

fn num(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64().filter(|value| value.is_finite()),
        Some(Value::String(text)) if !text.trim().is_empty() => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn first_num(record: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| num(record.get(*key)))
}

fn first_string(record: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| record.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn parse_datetime(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(datetime) = chrono::DateTime::parse_from_rfc3339(trimmed) {
        return Some(datetime.timestamp_millis());
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return date
            .and_hms_opt(0, 0, 0)
            .map(|datetime| datetime.and_utc().timestamp_millis());
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(|value| {
            if value > 10_000_000_000.0 {
                value as i64
            } else {
                (value * 1000.0) as i64
            }
        })
}

fn time_to_ms(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => {
            let value = number.as_f64().filter(|value| value.is_finite())?;
            Some(if value > 10_000_000_000.0 {
                value as i64
            } else {
                (value * 1000.0) as i64
            })
        }
        Some(Value::String(text)) => parse_datetime(text),
        _ => None,
    }
}

fn time_to_seconds(value: Option<&Value>) -> Option<i64> {
    time_to_ms(value).map(|ms| ms.div_euclid(1000))
}

fn percent_of(used: Option<f64>, limit: Option<f64>) -> f64 {
    match (used, limit) {
        (Some(used), Some(limit)) if limit > 0.0 => ((used / limit) * 100.0).clamp(0.0, 100.0),
        _ => 0.0,
    }
}

fn unwrap_payload(raw: &Value) -> Value {
    if let Some(Value::Object(data)) = raw.get("data") {
        if !data.is_empty() {
            return Value::Object(data.clone());
        }
    }
    raw.clone()
}

fn find_array(raw: &Value, keys: &[&str]) -> Vec<Value> {
    if let Value::Array(items) = raw {
        return items.clone();
    }
    let unwrapped = unwrap_payload(raw);
    for key in keys {
        if let Some(Value::Array(items)) = unwrapped.get(*key) {
            return items.clone();
        }
    }
    Vec::new()
}

fn product_label(product: Option<String>) -> Option<String> {
    product.map(|product| match product.as_str() {
        "go" => "Go".to_string(),
        "go-plus" => "Go Plus".to_string(),
        "go-teams" => "Go Teams".to_string(),
        _ => product,
    })
}

fn map_usage_meter(value: Option<&Value>) -> Option<OpenCodeUsageMeter> {
    let entry = as_record(value?)?;
    let raw_percent = num(entry.get("percent"))
        .or_else(|| num(entry.get("usagePercent")))
        .unwrap_or(0.0);
    Some(OpenCodeUsageMeter {
        percent: raw_percent.clamp(0.0, 100.0),
        limited: Some(raw_percent >= 100.0),
        used_usd: None,
        limit_usd: None,
        resets_at: time_to_ms(
            entry
                .get("resetsAt")
                .or_else(|| entry.get("resetAt"))
                .or_else(|| entry.get("resets_at")),
        ),
    })
}

/// `GET /inference/go/v1/usage` (`{ usage: { rolling, weekly, monthly } }`).
pub fn parse_go_usage_response(raw: &Value) -> Option<OpenCodeUsageGo> {
    let root_value = raw
        .get("usage")
        .filter(|value| !value.is_null())
        .unwrap_or(raw);
    let root = as_record(root_value)?;

    let meters = OpenCodeUsageMeters {
        five_hour: map_usage_meter(
            root.get("rolling")
                .or_else(|| root.get("fiveHour"))
                .or_else(|| root.get("five_hour")),
        ),
        week: map_usage_meter(root.get("weekly").or_else(|| root.get("week"))),
        month: map_usage_meter(root.get("monthly").or_else(|| root.get("month"))),
    };
    if meters.five_hour.is_none() && meters.week.is_none() && meters.month.is_none() {
        return None;
    }
    Some(OpenCodeUsageGo {
        meters,
        ..OpenCodeUsageGo::default()
    })
}

fn map_status_meter(value: Option<&Value>, access: Option<&Value>) -> Option<OpenCodeUsageMeter> {
    let entry = as_record(value?)?;
    let entry_value = Value::Object(entry.clone());
    let used_micro = first_num(&entry_value, &["usedMicroCents", "used_micro_cents"]);
    let limit_micro = first_num(&entry_value, &["limitMicroCents", "limit_micro_cents"]);
    let used_usd = used_micro.map(|value| value / MICRO_CENTS_PER_USD);
    let limit_usd = limit_micro.map(|value| value / MICRO_CENTS_PER_USD);
    let resets_at = time_to_ms(
        entry
            .get("resetsAt")
            .or_else(|| entry.get("resets_at"))
            .or_else(|| access.and_then(|access| access.get("endsAt")))
            .or_else(|| access.and_then(|access| access.get("ends_at"))),
    );
    Some(OpenCodeUsageMeter {
        percent: percent_of(used_micro, limit_micro),
        limited: match (used_micro, limit_micro) {
            (Some(used), Some(limit)) => Some(used >= limit),
            _ => None,
        },
        used_usd,
        limit_usd,
        resets_at,
    })
}

/// `GET /console/api/go/status`; meters are used/limit micro-cents.
pub fn parse_go_status_response(raw: &Value) -> Option<OpenCodeUsageGo> {
    let unwrapped = unwrap_payload(raw);
    let record = as_record(&unwrapped)?;
    let access = record.get("access");
    let meters_record = access
        .and_then(|access| access.get("meters"))
        .or_else(|| record.get("meters"));

    let meters = OpenCodeUsageMeters {
        five_hour: map_status_meter(
            meters_record
                .and_then(|meters| meters.get("fiveHour").or_else(|| meters.get("five_hour"))),
            access,
        ),
        week: map_status_meter(
            meters_record.and_then(|meters| meters.get("week").or_else(|| meters.get("weekly"))),
            access,
        ),
        month: map_status_meter(
            meters_record.and_then(|meters| meters.get("month").or_else(|| meters.get("monthly"))),
            access,
        ),
    };

    let product = first_string(&unwrapped, &["product", "plan", "planID"]);
    if product.is_none()
        && meters.five_hour.is_none()
        && meters.week.is_none()
        && meters.month.is_none()
    {
        return None;
    }

    Some(OpenCodeUsageGo {
        product: product_label(product),
        access_ends_at: time_to_ms(
            access
                .and_then(|access| access.get("endsAt"))
                .or_else(|| access.and_then(|access| access.get("ends_at")))
                .or_else(|| record.get("endsAt"))
                .or_else(|| record.get("ends_at")),
        ),
        cancel_at_period_end: (record.get("cancelAtPeriodEnd") == Some(&Value::Bool(true))
            || record.get("cancel_at_period_end") == Some(&Value::Bool(true)))
        .then_some(true),
        use_balance: record.get("useBalance").and_then(Value::as_bool),
        meters,
    })
}

/// Merges console subscription metadata with inference meters. Per meter, the
/// inference percent/reset wins while the console used/limit USD is kept.
pub fn merge_go_usage(
    status: Option<&OpenCodeUsageGo>,
    usage: Option<&OpenCodeUsageGo>,
) -> Option<OpenCodeUsageGo> {
    if status.is_none() && usage.is_none() {
        return None;
    }

    let merge_meter = |from_status: Option<&OpenCodeUsageMeter>,
                       from_usage: Option<&OpenCodeUsageMeter>|
     -> Option<OpenCodeUsageMeter> {
        if from_status.is_none() && from_usage.is_none() {
            return None;
        }
        let percent = from_usage
            .map(|meter| meter.percent)
            .or_else(|| from_status.map(|meter| meter.percent))
            .unwrap_or(0.0);
        Some(OpenCodeUsageMeter {
            percent,
            limited: from_usage
                .and_then(|meter| meter.limited)
                .or_else(|| from_status.and_then(|meter| meter.limited)),
            used_usd: from_status.and_then(|meter| meter.used_usd),
            limit_usd: from_status.and_then(|meter| meter.limit_usd),
            resets_at: from_usage
                .and_then(|meter| meter.resets_at)
                .or_else(|| from_status.and_then(|meter| meter.resets_at)),
        })
    };

    let meters = OpenCodeUsageMeters {
        five_hour: merge_meter(
            status.and_then(|go| go.meters.five_hour.as_ref()),
            usage.and_then(|go| go.meters.five_hour.as_ref()),
        ),
        week: merge_meter(
            status.and_then(|go| go.meters.week.as_ref()),
            usage.and_then(|go| go.meters.week.as_ref()),
        ),
        month: merge_meter(
            status.and_then(|go| go.meters.month.as_ref()),
            usage.and_then(|go| go.meters.month.as_ref()),
        ),
    };

    Some(OpenCodeUsageGo {
        product: status
            .and_then(|go| go.product.clone())
            .or_else(|| usage.and_then(|go| go.product.clone())),
        access_ends_at: status.and_then(|go| go.access_ends_at),
        cancel_at_period_end: status.and_then(|go| go.cancel_at_period_end),
        use_balance: status.and_then(|go| go.use_balance),
        meters,
    })
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedUsageSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_requests: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_input_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_output_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cached_input_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<Vec<UsageServiceBreakdown>>,
}

/// `GET /console/api/usage/summary?range=30d` (tolerant field casing).
pub fn parse_usage_summary(raw: &Value) -> Option<ParsedUsageSummary> {
    let unwrapped = unwrap_payload(raw);
    let summary = unwrapped
        .get("summary")
        .and_then(|value| value.as_object())
        .map(|record| Value::Object(record.clone()));
    let record_value = summary.unwrap_or(unwrapped);
    if as_record(&record_value).is_none() {
        return None;
    }

    let cost_micro = first_num(
        &record_value,
        &[
            "totalCostMicroCents",
            "total_cost_micro_cents",
            "costMicroCents",
        ],
    );
    let cost_usd = first_num(&record_value, &["totalCost", "total_cost", "cost"]);

    let services: Vec<UsageServiceBreakdown> = record_value
        .get("services")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let label =
                        first_string(item, &["service", "label", "name", "lineItem", "line_item"])?;
                    let micro = first_num(
                        item,
                        &[
                            "totalCostMicroCents",
                            "total_cost_micro_cents",
                            "costMicroCents",
                        ],
                    );
                    let usd = first_num(item, &["amount", "cost", "totalCost"]);
                    Some(UsageServiceBreakdown {
                        label,
                        amount: micro
                            .map(|value| value / MICRO_CENTS_PER_USD)
                            .or(usd)
                            .unwrap_or(0.0),
                        quantity: first_num(item, &["totalRequests", "requests", "quantity"]),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Some(ParsedUsageSummary {
        total_cost: cost_micro
            .map(|value| value / MICRO_CENTS_PER_USD)
            .or(cost_usd),
        total_requests: first_num(
            &record_value,
            &[
                "totalRequests",
                "total_requests",
                "requests",
                "requestCount",
            ],
        ),
        total_input_tokens: first_num(
            &record_value,
            &[
                "totalInputTokens",
                "total_input_tokens",
                "inputTokens",
                "promptTokens",
            ],
        ),
        total_output_tokens: first_num(
            &record_value,
            &[
                "totalOutputTokens",
                "total_output_tokens",
                "outputTokens",
                "completionTokens",
            ],
        ),
        total_cached_input_tokens: first_num(
            &record_value,
            &[
                "totalCacheReadTokens",
                "total_cache_read_tokens",
                "cachedInputTokens",
                "cached_input_tokens",
            ],
        ),
        services: (!services.is_empty()).then_some(services),
    })
}

/// `GET /console/api/usage/cost-by-day?range=30d`.
pub fn parse_cost_by_day_response(raw: &Value) -> Vec<UsageCostPoint> {
    let mut points: Vec<UsageCostPoint> = find_array(
        raw,
        &["data", "days", "daily", "costByDay", "cost_by_day", "items"],
    )
    .iter()
    .filter_map(|item| {
        let start = time_to_seconds(
            item.get("date")
                .or_else(|| item.get("day"))
                .or_else(|| item.get("startTime"))
                .or_else(|| item.get("start_time"))
                .or_else(|| item.get("timestamp")),
        )?;
        let micro = first_num(
            item,
            &[
                "totalCostMicroCents",
                "total_cost_micro_cents",
                "costMicroCents",
            ],
        );
        let usd = first_num(item, &["totalCost", "total_cost", "amount", "cost"]);
        Some(UsageCostPoint {
            start_time: start,
            end_time: start + DAY_SECONDS,
            amount: micro
                .map(|value| value / MICRO_CENTS_PER_USD)
                .or(usd)
                .unwrap_or(0.0),
        })
    })
    .collect();
    points.sort_by_key(|point| point.start_time);
    points
}

/// `GET /console/api/usage/models?range=30d`.
pub fn parse_models_response(raw: &Value) -> Vec<UsageModelBreakdown> {
    find_array(raw, &["data", "models", "byModel", "by_model", "items"])
        .iter()
        .filter_map(|item| {
            let model = first_string(item, &["model", "modelID", "model_id", "id", "name"])?;
            let cost_micro = first_num(
                item,
                &[
                    "totalCostMicroCents",
                    "total_cost_micro_cents",
                    "costMicroCents",
                ],
            );
            let cost_usd = first_num(item, &["estimatedCost", "cost", "totalCost", "total_cost"]);
            Some(UsageModelBreakdown {
                model,
                requests: first_num(
                    item,
                    &[
                        "requests",
                        "totalRequests",
                        "total_requests",
                        "requestCount",
                        "numRequests",
                    ],
                )
                .unwrap_or(0.0),
                input_tokens: first_num(
                    item,
                    &[
                        "inputTokens",
                        "totalInputTokens",
                        "total_input_tokens",
                        "promptTokens",
                    ],
                )
                .unwrap_or(0.0),
                cached_input_tokens: first_num(
                    item,
                    &[
                        "cachedInputTokens",
                        "totalCacheReadTokens",
                        "cacheReadTokens",
                        "cached_tokens",
                    ],
                )
                .unwrap_or(0.0),
                output_tokens: first_num(
                    item,
                    &[
                        "outputTokens",
                        "totalOutputTokens",
                        "total_output_tokens",
                        "completionTokens",
                    ],
                )
                .unwrap_or(0.0),
                estimated_cost: cost_micro
                    .map(|value| value / MICRO_CENTS_PER_USD)
                    .or(cost_usd),
                allowance: None,
            })
        })
        .collect()
}

/// Inputs for [`build_opencode_spend`].
#[derive(Debug, Clone)]
pub struct BuildOpenCodeSpendInput<'a> {
    pub range_days: u32,
    pub start_time: i64,
    pub end_time: i64,
    pub now_ms: Option<i64>,
    pub summary: Option<&'a ParsedUsageSummary>,
    pub daily: Option<&'a [UsageCostPoint]>,
    pub models: Option<&'a [UsageModelBreakdown]>,
    pub services: Option<&'a [UsageServiceBreakdown]>,
}

/// Builds the spend block of the OpenCode snapshot, filling missing days.
pub fn build_opencode_spend(input: &BuildOpenCodeSpendInput<'_>) -> UsageMetrics {
    let mut raw_daily: Vec<UsageCostPoint> = input.daily.unwrap_or(&[]).to_vec();
    raw_daily.sort_by_key(|point| point.start_time);

    let end_day = input.end_time.div_euclid(DAY_SECONDS) * DAY_SECONDS;
    let start_day = end_day - (input.range_days as i64 - 1) * DAY_SECONDS;
    let daily: Vec<UsageCostPoint> = if raw_daily.is_empty() {
        Vec::new()
    } else {
        (0..input.range_days)
            .map(|index| {
                let start = start_day + index as i64 * DAY_SECONDS;
                raw_daily
                    .iter()
                    .rev()
                    .find(|point| point.start_time.div_euclid(DAY_SECONDS) * DAY_SECONDS == start)
                    .cloned()
                    .unwrap_or(UsageCostPoint {
                        start_time: start,
                        end_time: start + DAY_SECONDS,
                        amount: 0.0,
                    })
            })
            .collect()
    };

    let mut models: Vec<UsageModelBreakdown> = input.models.unwrap_or(&[]).to_vec();
    models.sort_by(|left, right| {
        let left_cost = left.estimated_cost.unwrap_or(-1.0);
        let right_cost = right.estimated_cost.unwrap_or(-1.0);
        right_cost
            .partial_cmp(&left_cost)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                (right.input_tokens + right.output_tokens)
                    .partial_cmp(&(left.input_tokens + left.output_tokens))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let daily_cost: f64 = daily.iter().map(|point| point.amount).sum();
    let model_requests: f64 = models.iter().map(|model| model.requests).sum();
    let total_cost = input
        .summary
        .and_then(|summary| summary.total_cost)
        .unwrap_or(daily_cost);
    let total_requests = input
        .summary
        .and_then(|summary| summary.total_requests)
        .unwrap_or(model_requests);
    let total_input_tokens = input
        .summary
        .and_then(|summary| summary.total_input_tokens)
        .unwrap_or_else(|| models.iter().map(|model| model.input_tokens).sum());
    let total_output_tokens = input
        .summary
        .and_then(|summary| summary.total_output_tokens)
        .unwrap_or_else(|| models.iter().map(|model| model.output_tokens).sum());
    let total_cached_input_tokens = input
        .summary
        .and_then(|summary| summary.total_cached_input_tokens)
        .unwrap_or_else(|| models.iter().map(|model| model.cached_input_tokens).sum());

    let daily = if daily.is_empty() {
        vec![UsageCostPoint {
            start_time: input.start_time,
            end_time: input.end_time,
            amount: total_cost,
        }]
    } else {
        daily
    };

    UsageMetrics {
        range_days: input.range_days,
        start_time: input.start_time,
        end_time: input.end_time,
        fetched_at: input.now_ms.unwrap_or(0),
        currency: "usd".into(),
        total_cost,
        total_requests,
        total_input_tokens,
        total_output_tokens,
        total_cached_input_tokens: Some(total_cached_input_tokens),
        daily,
        by_service: input.services.unwrap_or(&[]).to_vec(),
        by_model: models,
        allowance: None,
    }
}

// ---------------------------------------------------------------------------
// OpenCode usage client
// ---------------------------------------------------------------------------

/// Configuration for the OpenCode Console client.
#[derive(Clone)]
pub struct OpenCodeUsageClientConfig {
    pub api_key: String,
    pub user_agent: String,
    pub origin: String,
    pub timeout_ms: u64,
}

impl std::fmt::Debug for OpenCodeUsageClientConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenCodeUsageClientConfig")
            .field("user_agent", &self.user_agent)
            .field("origin", &self.origin)
            .field("timeout_ms", &self.timeout_ms)
            .finish_non_exhaustive()
    }
}

impl Default for OpenCodeUsageClientConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            user_agent: "Covenant/0.0.0".into(),
            origin: "https://opencode.ai".into(),
            timeout_ms: OPENCODE_USAGE_TIMEOUT_MS,
        }
    }
}

fn map_status(status: u16) -> OpenCodeUsageErrorCode {
    match status {
        401 => OpenCodeUsageErrorCode::Unauthorized,
        403 => OpenCodeUsageErrorCode::Forbidden,
        404 => OpenCodeUsageErrorCode::NotFound,
        429 => OpenCodeUsageErrorCode::RateLimited,
        _ => OpenCodeUsageErrorCode::Unknown,
    }
}

async fn request_json(
    transport: &dyn HttpTransport,
    config: &OpenCodeUsageClientConfig,
    path: &str,
) -> Result<Value, OpenCodeUsageError> {
    let url = format!("{}{}", config.origin.trim_end_matches('/'), path);
    let request = HttpRequest::get(url)
        .with_header("Authorization", format!("Bearer {}", config.api_key.trim()))
        .with_header("Accept", "application/json")
        .with_header("User-Agent", &config.user_agent)
        .with_timeout_ms(Some(config.timeout_ms));

    let response = tokio::time::timeout(
        Duration::from_millis(config.timeout_ms.max(1)),
        transport.send(request),
    )
    .await;

    let response = match response {
        Err(_) => {
            return Err(OpenCodeUsageError {
                source: path.to_string(),
                code: OpenCodeUsageErrorCode::Network,
                message: format!(
                    "Request timed out after {}s.",
                    (config.timeout_ms as f64 / 1000.0).round() as u64
                ),
            })
        }
        Ok(Err(error)) => {
            return Err(OpenCodeUsageError {
                source: path.to_string(),
                code: OpenCodeUsageErrorCode::Network,
                message: format!("{path}: {error}"),
            })
        }
        Ok(Ok(response)) => response,
    };

    if !response.is_success() {
        let detail = response.text().trim().chars().take(200).collect::<String>();
        let message = if detail.is_empty() {
            format!("{path} returned {}", response.status)
        } else {
            format!("{path} returned {}: {detail}", response.status)
        };
        return Err(OpenCodeUsageError {
            source: path.to_string(),
            code: map_status(response.status),
            message,
        });
    }

    response.json_value().ok_or_else(|| OpenCodeUsageError {
        source: path.to_string(),
        code: OpenCodeUsageErrorCode::Network,
        message: format!("{path}: invalid JSON response."),
    })
}

fn pick_primary_error(errors: &[OpenCodeUsageError]) -> (OpenCodeUsageErrorCode, String) {
    if let Some(error) = errors.iter().find(|error| {
        matches!(
            error.code,
            OpenCodeUsageErrorCode::Unauthorized | OpenCodeUsageErrorCode::Forbidden
        )
    }) {
        return (error.code, error.message.clone());
    }
    if let Some(error) = errors
        .iter()
        .find(|error| error.code == OpenCodeUsageErrorCode::Network)
    {
        return (error.code, error.message.clone());
    }
    if let Some(error) = errors.first() {
        return (error.code, error.message.clone());
    }
    (
        OpenCodeUsageErrorCode::Unknown,
        "Unable to load OpenCode usage.".to_string(),
    )
}

/// Reads every OpenCode Console endpoint independently: one failing route still
/// yields a partial snapshot, exactly like `fetchOpenCodeUsage`.
pub async fn fetch_opencode_usage(
    transport: &dyn HttpTransport,
    config: &OpenCodeUsageClientConfig,
    requested_range_days: Option<u32>,
    now_ms: i64,
) -> OpenCodeUsageResult {
    if config.api_key.trim().is_empty() {
        return OpenCodeUsageResult::Err {
            code: OpenCodeUsageErrorCode::KeyMissing,
            message: "Add your OpenCode API key in AI → Providers & Keys.".into(),
        };
    }

    let range_days = normalize_usage_range_days(requested_range_days);
    let end_time = now_ms.div_euclid(1000);
    let start_time = end_time - range_days as i64 * DAY_SECONDS;

    let summary_path = format!("/console/api/usage/summary?range={range_days}d");
    let cost_path = format!("/console/api/usage/cost-by-day?range={range_days}d");
    let models_path = format!("/console/api/usage/models?range={range_days}d");
    let (go_usage, go_status, summary, cost_by_day, models) = tokio::join!(
        request_json(transport, config, "/inference/go/v1/usage"),
        request_json(transport, config, "/console/api/go/status"),
        request_json(
            transport,
            config,
            &summary_path
        ),
        request_json(
            transport,
            config,
            &cost_path
        ),
        request_json(
            transport,
            config,
            &models_path
        )
    );

    let mut errors: Vec<OpenCodeUsageError> = Vec::new();
    for (source, result) in [
        ("go usage", &go_usage),
        ("go status", &go_status),
        ("usage summary", &summary),
        ("usage cost by day", &cost_by_day),
        ("usage models", &models),
    ] {
        if let Err(error) = result {
            errors.push(OpenCodeUsageError {
                source: source.to_string(),
                ..error.clone()
            });
        }
    }

    let mut go_usage_data = go_usage.as_ref().ok().cloned();
    if matches!(
        go_usage.as_ref().err().map(|error| error.code),
        Some(OpenCodeUsageErrorCode::NotFound)
    ) {
        match request_json(transport, config, "/zen/go/v1/usage").await {
            Ok(value) => go_usage_data = Some(value),
            Err(error) => errors.push(error),
        }
    }

    let status_go = go_status.as_ref().ok().and_then(parse_go_status_response);
    let usage_go = go_usage_data.as_ref().and_then(parse_go_usage_response);
    let go = merge_go_usage(status_go.as_ref(), usage_go.as_ref());

    let parsed_summary = summary.as_ref().ok().and_then(parse_usage_summary);
    let parsed_daily = cost_by_day
        .as_ref()
        .map(parse_cost_by_day_response)
        .unwrap_or_default();
    let parsed_models = models
        .as_ref()
        .map(parse_models_response)
        .unwrap_or_default();

    let spend = if parsed_summary.is_some() || !parsed_daily.is_empty() || !parsed_models.is_empty()
    {
        let services = parsed_summary
            .as_ref()
            .and_then(|summary| summary.services.as_deref());
        Some(build_opencode_spend(&BuildOpenCodeSpendInput {
            range_days,
            start_time,
            end_time,
            now_ms: Some(now_ms),
            summary: parsed_summary.as_ref(),
            daily: Some(parsed_daily.as_slice()),
            models: Some(parsed_models.as_slice()),
            services,
        }))
    } else {
        None
    };

    let snapshot = OpenCodeUsageSnapshot {
        fetched_at: now_ms,
        range_days,
        go,
        spend,
        errors,
    };
    if snapshot.go.is_some() || snapshot.spend.is_some() {
        return OpenCodeUsageResult::Ok(snapshot);
    }

    let (code, message) = pick_primary_error(&snapshot.errors);
    OpenCodeUsageResult::Err { code, message }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::MockTransport;
    use serde_json::json;

    fn close(left: f64, right: f64) {
        assert!((left - right).abs() < 1e-9, "expected {right}, got {left}");
    }

    #[test]
    fn range_normalization_accepts_only_documented_values() {
        assert_eq!(normalize_usage_range_days(Some(7)), 7);
        assert_eq!(normalize_usage_range_days(Some(30)), 30);
        assert_eq!(normalize_usage_range_days(Some(90)), 90);
        assert_eq!(normalize_usage_range_days(Some(14)), 30);
        assert_eq!(normalize_usage_range_days(None), 30);
        assert_eq!(normalize_usage_range_days_json(Some(&json!("90"))), 90);
        assert_eq!(normalize_usage_range_days_json(Some(&json!("nope"))), 30);
    }

    #[test]
    fn pricing_resolution_handles_dated_ids_and_prefixes() {
        assert_eq!(
            resolve_model_pricing("gpt-6-luna").map(|pricing| pricing.output_per_million),
            Some(0.5)
        );
        assert_eq!(
            resolve_model_pricing("gpt-6-luna-2026-04-01")
                .map(|pricing| pricing.output_per_million),
            Some(0.5)
        );
        assert_eq!(
            resolve_model_pricing("gpt-6.1-sol-preview").map(|pricing| pricing.output_per_million),
            Some(10.0)
        );
        assert!(resolve_model_pricing("mystery").is_none());
        assert!(resolve_model_pricing("  ").is_none());
    }

    #[test]
    fn parses_organization_cost_and_usage_payloads() {
        let costs = parse_organization_costs(&json!({
            "data": [{
                "start_time": 100,
                "end_time": 200,
                "results": [{
                    "amount": { "value": 1.5, "currency": "usd" },
                    "line_item": "Chat",
                    "project_id": "proj_1",
                    "quantity": 2
                }]
            }],
            "has_more": true,
            "next_page": "page-2"
        }));
        assert_eq!(costs.data.len(), 1);
        assert!(costs.has_more);
        assert_eq!(costs.next_page.as_deref(), Some("page-2"));
        assert_eq!(
            costs.data[0].results[0]
                .amount
                .as_ref()
                .and_then(|money| money.value),
            Some(1.5)
        );

        let usage = parse_organization_usage(&json!({
            "data": [{
                "start_time": 100,
                "end_time": 200,
                "results": [{
                    "input_tokens": 100,
                    "output_tokens": 40,
                    "num_model_requests": 3,
                    "input_cached_tokens": 20,
                    "model": "gpt-6-luna"
                }]
            }],
            "has_more": false
        }));
        assert_eq!(usage.data[0].results[0].input_tokens, 100.0);
        assert_eq!(usage.data[0].results[0].input_cached_tokens, Some(20.0));

        let projects = parse_organization_projects(&json!({
            "data": [{ "id": "proj_1", "name": "Project One", "status": "active" }],
            "has_more": false
        }));
        assert_eq!(projects.data[0].id, "proj_1");
        assert_eq!(projects.data[0].name, "Project One");
    }

    #[test]
    fn builds_usage_metrics_from_captured_buckets() {
        let costs = vec![
            OrganizationCostsBucket {
                start_time: 100,
                end_time: 200,
                results: vec![OrganizationCostsResult {
                    amount: Some(Money {
                        value: Some(1.0),
                        currency: Some("usd".into()),
                    }),
                    line_item: Some("Chat".into()),
                    project_id: None,
                    api_key_id: None,
                    quantity: Some(2.0),
                }],
            },
            OrganizationCostsBucket {
                start_time: 300,
                end_time: 400,
                results: vec![OrganizationCostsResult {
                    amount: Some(Money {
                        value: Some(2.0),
                        currency: None,
                    }),
                    line_item: None,
                    project_id: None,
                    api_key_id: None,
                    quantity: None,
                }],
            },
        ];
        let usage = vec![OrganizationUsageBucket {
            start_time: 100,
            end_time: 200,
            results: vec![OrganizationUsageCompletionsResult {
                input_tokens: 1_000_000.0,
                output_tokens: 1_000_000.0,
                num_model_requests: 2.0,
                input_cached_tokens: Some(500_000.0),
                model: Some("gpt-6-luna".into()),
            }],
        }];
        let metrics = build_usage_metrics(&BuildUsageMetricsInput {
            range_days: 30,
            start_time: 1,
            end_time: 2,
            cost_buckets: &costs,
            usage_buckets: &usage,
            now_ms: Some(42),
        });
        close(metrics.total_cost, 3.0);
        close(metrics.total_requests, 2.0);
        close(metrics.total_input_tokens, 1_000_000.0);
        assert_eq!(metrics.daily.len(), 2);
        assert_eq!(metrics.daily[0].start_time, 100);
        assert_eq!(metrics.by_service.len(), 2);
        assert_eq!(metrics.by_service[0].label, "Other");
        close(metrics.by_service[0].amount, 2.0);
        assert_eq!(metrics.by_service[0].quantity, None);
        assert_eq!(metrics.by_service[1].label, "Chat");
        assert_eq!(metrics.by_service[1].quantity, Some(2.0));
        assert_eq!(metrics.by_model[0].model, "gpt-6-luna");
        let expected = (500_000.0 * 0.1 + 500_000.0 * 0.01 + 1_000_000.0 * 0.5) / 1_000_000.0;
        close(
            metrics.by_model[0].estimated_cost.unwrap_or_default(),
            expected,
        );
        assert_eq!(metrics.fetched_at, 42);
    }

    #[test]
    fn admin_request_urls_carry_every_documented_parameter() {
        let costs = openai_costs_request(
            "admin-key",
            100,
            200,
            &["proj_1".to_string()],
            Some("page-2"),
        );
        assert!(costs
            .url
            .starts_with("https://api.openai.com/v1/organization/costs?"));
        assert!(costs.url.contains("start_time=100"));
        assert!(costs.url.contains("end_time=200"));
        assert!(costs.url.contains("bucket_width=1d"));
        assert!(costs.url.contains("group_by=line_item"));
        assert!(costs.url.contains("project_ids%5B%5D=proj_1"));
        assert!(costs.url.contains("page=page-2"));
        assert_eq!(costs.header("Authorization"), Some("Bearer admin-key"));

        let usage = openai_usage_request("admin-key", 100, 200, &[], None);
        assert!(usage.url.contains("group_by=model"));
        assert!(!usage.url.contains("page="));

        let projects = openai_projects_request("admin-key", Some("last"));
        assert!(projects.url.contains("limit=100"));
        assert!(projects.url.contains("after=last"));
    }

    #[test]
    fn parses_go_usage_meters() {
        let go = parse_go_usage_response(&json!({
            "usage": {
                "rolling": { "status": "ok", "percent": 12.5, "resetsAt": "2026-11-10T12:00:00Z" },
                "weekly": { "status": "ok", "percent": 40, "resetsAt": "2026-11-14T00:00:00Z" },
                "monthly": { "status": "ok", "percent": 75, "resetsAt": "2026-12-01T00:00:00Z" }
            }
        }))
        .expect("go usage");
        close(
            go.meters
                .five_hour
                .as_ref()
                .map(|meter| meter.percent)
                .unwrap_or_default(),
            12.5,
        );
        close(
            go.meters
                .week
                .as_ref()
                .map(|meter| meter.percent)
                .unwrap_or_default(),
            40.0,
        );
        close(
            go.meters
                .month
                .as_ref()
                .map(|meter| meter.percent)
                .unwrap_or_default(),
            75.0,
        );
        assert_eq!(
            go.meters.month.as_ref().and_then(|meter| meter.resets_at),
            parse_datetime("2026-12-01T00:00:00Z")
        );
        assert_eq!(
            go.meters.five_hour.as_ref().and_then(|meter| meter.limited),
            Some(false)
        );

        assert!(parse_go_usage_response(&json!({})).is_none());
        assert!(parse_go_usage_response(&json!({ "usage": {} })).is_none());
    }

    #[test]
    fn parses_go_status_and_merges_inference_meters() {
        let status = parse_go_status_response(&json!({
            "product": "go",
            "access": {
                "endsAt": "2026-12-01T00:00:00Z",
                "meters": {
                    "fiveHour": { "usedMicroCents": "500000000", "limitMicroCents": "2000000000", "resetsAt": "2026-11-10T12:00:00Z" },
                    "month": { "usedMicroCents": "3000000000", "limitMicroCents": "6000000000" }
                }
            }
        }))
        .expect("status");
        assert_eq!(status.product.as_deref(), Some("Go"));
        close(
            status
                .meters
                .five_hour
                .as_ref()
                .map(|meter| meter.percent)
                .unwrap_or_default(),
            25.0,
        );
        close(
            status
                .meters
                .five_hour
                .as_ref()
                .and_then(|meter| meter.used_usd)
                .unwrap_or_default(),
            5.0,
        );
        close(
            status
                .meters
                .five_hour
                .as_ref()
                .and_then(|meter| meter.limit_usd)
                .unwrap_or_default(),
            20.0,
        );
        assert_eq!(
            status
                .meters
                .month
                .as_ref()
                .and_then(|meter| meter.resets_at),
            parse_datetime("2026-12-01T00:00:00Z")
        );

        let usage = parse_go_usage_response(&json!({
            "usage": { "rolling": { "percent": 26, "resetsAt": "2026-11-10T13:00:00Z" } }
        }));
        let merged = merge_go_usage(Some(&status), usage.as_ref()).expect("merged");
        close(
            merged
                .meters
                .five_hour
                .as_ref()
                .map(|meter| meter.percent)
                .unwrap_or_default(),
            26.0,
        );
        close(
            merged
                .meters
                .five_hour
                .as_ref()
                .and_then(|meter| meter.used_usd)
                .unwrap_or_default(),
            5.0,
        );
        assert_eq!(
            merged
                .meters
                .five_hour
                .as_ref()
                .and_then(|meter| meter.resets_at),
            parse_datetime("2026-11-10T13:00:00Z")
        );
        assert_eq!(merged.product.as_deref(), Some("Go"));
        assert!(merge_go_usage(None, None).is_none());
    }

    #[test]
    fn parses_console_usage_summary_defensively() {
        let summary = parse_usage_summary(&json!({
            "totalCostMicroCents": "1517249626",
            "totalRequests": "7591",
            "totalInputTokens": "28079397",
            "totalOutputTokens": "6432151",
            "totalCacheReadTokens": "1390845838",
            "services": []
        }))
        .expect("summary");
        close(summary.total_cost.unwrap_or_default(), 15.17249626);
        close(summary.total_requests.unwrap_or_default(), 7591.0);
        close(
            summary.total_cached_input_tokens.unwrap_or_default(),
            1_390_845_838.0,
        );
        assert!(summary.services.is_none());

        let nested = parse_usage_summary(&json!({
            "data": {
                "summary": {
                    "total_cost": 3.5,
                    "total_requests": "4",
                    "services": [{ "label": "Chat", "amount": 1.25, "quantity": 2 }]
                }
            }
        }))
        .expect("nested summary");
        close(nested.total_cost.unwrap_or_default(), 3.5);
        assert_eq!(nested.services.as_ref().map(Vec::len), Some(1));
        assert!(parse_usage_summary(&json!({})).is_none());
    }

    #[test]
    fn parses_daily_and_model_breakdowns() {
        let daily = parse_cost_by_day_response(&json!([
            { "date": "2026-11-09", "totalCostMicroCents": "25000000" },
            { "date": "2026-11-08", "totalCostMicroCents": "50000000" }
        ]));
        assert_eq!(daily.len(), 2);
        close(daily[0].amount, 0.5);
        close(daily[1].amount, 0.25);
        assert_eq!(daily[1].start_time - daily[0].start_time, DAY_SECONDS);

        let models = parse_models_response(&json!({
            "items": [{
                "model": "deepseek-v4.1-flash",
                "provider": "opencode-go",
                "totalRequests": "10",
                "totalInputTokens": "2000",
                "totalCacheReadTokens": "500",
                "totalOutputTokens": "300",
                "totalCostMicroCents": "40000000"
            }]
        }));
        assert_eq!(models[0].model, "deepseek-v4.1-flash");
        close(models[0].requests, 10.0);
        close(models[0].input_tokens, 2000.0);
        close(models[0].cached_input_tokens, 500.0);
        close(models[0].output_tokens, 300.0);
        close(models[0].estimated_cost.unwrap_or_default(), 0.4);
    }

    #[test]
    fn builds_open_code_spend_with_day_filling() {
        let summary = ParsedUsageSummary {
            total_cost: Some(12.5),
            total_requests: Some(20.0),
            total_input_tokens: Some(100.0),
            total_output_tokens: Some(50.0),
            ..ParsedUsageSummary::default()
        };
        let daily = vec![UsageCostPoint {
            start_time: 10,
            end_time: 20,
            amount: 5.0,
        }];
        let models = vec![UsageModelBreakdown {
            model: "glm-5.3".into(),
            requests: 4.0,
            input_tokens: 1000.0,
            cached_input_tokens: 0.0,
            output_tokens: 200.0,
            estimated_cost: Some(1.0),
            allowance: None,
        }];
        let metrics = build_opencode_spend(&BuildOpenCodeSpendInput {
            range_days: 7,
            start_time: 1,
            end_time: 2,
            now_ms: Some(3),
            summary: Some(&summary),
            daily: Some(&daily),
            models: Some(&models),
            services: None,
        });
        close(metrics.total_cost, 12.5);
        close(metrics.total_requests, 20.0);
        close(metrics.total_input_tokens, 100.0);
        close(metrics.total_output_tokens, 50.0);
        assert_eq!(metrics.daily.len(), 7);
        assert_eq!(metrics.by_model.len(), 1);
        assert_eq!(metrics.fetched_at, 3);

        let fallback = build_opencode_spend(&BuildOpenCodeSpendInput {
            range_days: 7,
            start_time: 1,
            end_time: 2,
            now_ms: None,
            summary: None,
            daily: Some(&daily),
            models: None,
            services: None,
        });
        close(fallback.total_cost, 5.0);
        assert_eq!(fallback.daily.len(), 7);
    }

    fn client_config() -> OpenCodeUsageClientConfig {
        OpenCodeUsageClientConfig {
            api_key: "go-key".into(),
            user_agent: "Covenant/1.0".into(),
            origin: "https://opencode.ai".into(),
            timeout_ms: 1_000,
        }
    }

    #[tokio::test]
    async fn client_merges_go_and_spend_and_authorizes_every_call() {
        let transport = MockTransport::new();
        transport.enqueue_for(
            "/inference/go/v1/usage",
            crate::transport::MockResponse::json(&json!({
                "usage": { "rolling": { "percent": 26, "resetsAt": "2026-11-10T13:00:00Z" } }
            })),
        );
        transport.enqueue_for(
            "/console/api/go/status",
            crate::transport::MockResponse::json(&json!({
                "product": "go",
                "access": { "meters": { "fiveHour": { "usedMicroCents": 500000000, "limitMicroCents": 2000000000 } } }
            })),
        );
        transport.enqueue_for(
            "usage/summary",
            crate::transport::MockResponse::json(&json!({
                "totalCostMicroCents": 100000000,
                "totalRequests": 5
            })),
        );
        transport.enqueue_for(
            "cost-by-day",
            crate::transport::MockResponse::json(&json!([
                { "date": "2026-11-09", "totalCostMicroCents": 50000000 }
            ])),
        );
        transport.enqueue_for(
            "usage/models",
            crate::transport::MockResponse::json(&json!({
                "models": [{ "model": "glm-5.3", "requests": 5, "inputTokens": 10, "outputTokens": 2 }]
            })),
        );

        let result =
            fetch_opencode_usage(&transport, &client_config(), Some(30), 1_700_000_000_000).await;
        let OpenCodeUsageResult::Ok(snapshot) = result else {
            panic!("expected a snapshot");
        };
        assert_eq!(snapshot.range_days, 30);
        assert_eq!(snapshot.fetched_at, 1_700_000_000_000);
        let go = snapshot.go.expect("go block");
        close(
            go.meters
                .five_hour
                .as_ref()
                .map(|meter| meter.percent)
                .unwrap_or_default(),
            26.0,
        );
        close(
            go.meters
                .five_hour
                .as_ref()
                .and_then(|meter| meter.used_usd)
                .unwrap_or_default(),
            5.0,
        );
        let spend = snapshot.spend.expect("spend block");
        close(spend.total_cost, 1.0);
        close(spend.total_requests, 5.0);
        assert_eq!(spend.by_model[0].model, "glm-5.3");

        let requests = transport.requests();
        assert_eq!(requests.len(), 5);
        assert!(requests.iter().all(|request| {
            request.header("Authorization") == Some("Bearer go-key")
                && request.header("Accept") == Some("application/json")
        }));
    }

    #[tokio::test]
    async fn client_reports_missing_key_and_auth_failures() {
        let transport = MockTransport::new();
        let mut config = client_config();
        config.api_key = "  ".into();
        let result = fetch_opencode_usage(&transport, &config, None, 0).await;
        assert_eq!(
            result,
            OpenCodeUsageResult::Err {
                code: OpenCodeUsageErrorCode::KeyMissing,
                message: "Add your OpenCode API key in AI → Providers & Keys.".into()
            }
        );

        let transport = MockTransport::new();
        for needle in [
            "/inference/go/v1/usage",
            "/console/api/go/status",
            "usage/summary",
            "cost-by-day",
            "usage/models",
        ] {
            transport.enqueue_for(
                needle,
                crate::transport::MockResponse::new(401, b"unauthorized".to_vec()),
            );
        }
        let result = fetch_opencode_usage(&transport, &client_config(), None, 0).await;
        match result {
            OpenCodeUsageResult::Err { code, message } => {
                assert_eq!(code, OpenCodeUsageErrorCode::Unauthorized);
                assert!(message.contains("401"));
            }
            OpenCodeUsageResult::Ok(_) => panic!("expected an error"),
        }
    }

    #[tokio::test]
    async fn client_uses_the_legacy_zen_route_on_404() {
        let transport = MockTransport::new();
        transport.enqueue_for(
            "/inference/go/v1/usage",
            crate::transport::MockResponse::new(404, b"not found".to_vec()),
        );
        transport.enqueue_for(
            "/zen/go/v1/usage",
            crate::transport::MockResponse::json(&json!({
                "usage": { "rolling": { "percent": 10 } }
            })),
        );
        let result = fetch_opencode_usage(&transport, &client_config(), Some(7), 0).await;
        let OpenCodeUsageResult::Ok(snapshot) = result else {
            panic!("expected legacy snapshot");
        };
        assert_eq!(snapshot.range_days, 7);
        assert!(snapshot.go.is_some());
        assert!(snapshot
            .errors
            .iter()
            .any(|error| error.source == "go usage (zen)"
                || error.code == OpenCodeUsageErrorCode::NotFound));
        assert!(transport
            .requests()
            .iter()
            .any(|request| request.url.ends_with("/zen/go/v1/usage")));
    }
}
