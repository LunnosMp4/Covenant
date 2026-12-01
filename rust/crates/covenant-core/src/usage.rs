//! Usage and billing models, ported from `src/shared/ai/usage.ts`,
//! `src/shared/system/usage.ts`, `src/shared/ai/opencodeUsage.ts`,
//! `src/main/ai/usageLedger.ts` and `src/renderer/src/utils/chat/chatUsage.ts`.
//!
//! Parsers live here (pure: JSON in, structs out); HTTP lives in
//! `covenant-ai::usage`. The OpenCode `/console/*` routes are unofficial, so
//! every parser is defensive: unknown casing, numbers-as-strings, wrapped
//! `{ data: … }` envelopes and missing fields all degrade instead of failing.

use std::sync::LazyLock;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::chat::{ChatMessage, ChatUsage};
use crate::models::{AiModelOption, CHAT_MODEL_OPTIONS, OPENCODE_MODEL_OPTIONS};

/// Range selector exposed in Settings (`USAGE_RANGE_OPTIONS`).
pub const USAGE_RANGE_OPTIONS: [u32; 3] = [7, 30, 90];
/// Range used when the stored value is not one of the options.
pub const DEFAULT_USAGE_RANGE_DAYS: u32 = 30;
/// One day, in seconds.
pub const DAY_SECONDS: i64 = 24 * 60 * 60;
/// OpenCode reports money in micro-cents: `1e8` per USD.
pub const MICRO_CENTS_PER_USD: f64 = 100_000_000.0;
/// Entries kept by the local ledger.
///
/// The Electron app keeps 10 000 (`usageLedger.ts`); the native port caps at
/// 5 000 to match `covenant-store::ledger`'s on-disk retention.
pub const MAX_LEDGER_ENTRIES: usize = 5_000;
/// Entries older than this are pruned.
pub const LEDGER_MAX_AGE_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// Ledger writes are coalesced behind a single timer.
pub const LEDGER_FLUSH_DELAY_MS: u64 = 2_000;
/// Fallback context window when a model is not in either catalog.
pub const DEFAULT_MAX_CONTEXT_TOKENS: u64 = 1_000_000;

/// One locally recorded AI call (the ledger).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiUsageEntry {
    pub id: String,
    pub timestamp: i64,
    pub provider: String,
    pub model: String,
    pub kind: AiUsageKind,
    pub prompt_tokens: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_prompt_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_prompt_tokens: Option<f64>,
    pub completion_tokens: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing_source: Option<String>,
}

impl AiUsageEntry {
    /// `entry.cost ?? entry.listCost ?? 0` — what the local aggregation adds.
    pub fn billable_cost(&self) -> f64 {
        self.cost.or(self.list_cost).unwrap_or(0.0)
    }

    /// Provider id as the settings panels compare it (`openai` / `opencode`).
    pub fn provider_id(&self) -> &str {
        self.provider.as_str()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiUsageKind {
    Chat,
    Note,
    Recap,
    Ocr,
}

impl AiUsageKind {
    pub const ALL: [AiUsageKind; 4] = [
        AiUsageKind::Chat,
        AiUsageKind::Note,
        AiUsageKind::Recap,
        AiUsageKind::Ocr,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            AiUsageKind::Chat => "chat",
            AiUsageKind::Note => "note",
            AiUsageKind::Recap => "recap",
            AiUsageKind::Ocr => "ocr",
        }
    }

    /// The label used by `buildLocalUsageMetrics`' service breakdown.
    pub const fn service_label(self) -> &'static str {
        match self {
            AiUsageKind::Chat => "Chat",
            AiUsageKind::Note => "Notes",
            AiUsageKind::Recap => "Meeting recaps",
            AiUsageKind::Ocr => "OCR",
        }
    }

    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("note") => AiUsageKind::Note,
            Some("recap") => AiUsageKind::Recap,
            Some("ocr") => AiUsageKind::Ocr,
            _ => AiUsageKind::Chat,
        }
    }
}

/// Per-model price, USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPricing {
    pub input_per_million: f64,
    pub cached_input_per_million: f64,
    pub cache_write_per_million: f64,
    pub output_per_million: f64,
}

/// `CHAT_MODEL_PRICING` (OpenAI, USD per 1M tokens).
pub const CHAT_MODEL_PRICING: [(&str, ModelPricing); 2] = [
    (
        "gpt-6-luna",
        ModelPricing {
            input_per_million: 0.1,
            cached_input_per_million: 0.01,
            cache_write_per_million: 0.125,
            output_per_million: 0.5,
        },
    ),
    (
        "gpt-6.1-sol",
        ModelPricing {
            input_per_million: 2.0,
            cached_input_per_million: 0.1,
            cache_write_per_million: 2.5,
            output_per_million: 10.0,
        },
    ),
];

/// Strips an OpenAI dated snapshot suffix (`-2026-01-15`), without a regex.
fn strip_dated_suffix(model: &str) -> Option<&str> {
    let bytes = model.as_bytes();
    if bytes.len() < 11 {
        return None;
    }
    let start = bytes.len() - 11;
    let tail = &bytes[start..];
    let is_dated = tail[0] == b'-'
        && tail[1..5].iter().all(|byte| byte.is_ascii_digit())
        && tail[5] == b'-'
        && tail[6..8].iter().all(|byte| byte.is_ascii_digit())
        && tail[8] == b'-'
        && tail[9..11].iter().all(|byte| byte.is_ascii_digit());
    is_dated.then(|| &model[..start])
}

/// Resolves pricing for a model id returned by a usage API.
///
/// Exact match first, then the undated family (OpenAI reports dated snapshots
/// such as `gpt-4o-2024-08-06`), then the longest prefix.
pub fn resolve_model_pricing(model_id: Option<&str>) -> Option<ModelPricing> {
    let trimmed = model_id?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((_, pricing)) = CHAT_MODEL_PRICING.iter().find(|(id, _)| *id == trimmed) {
        return Some(*pricing);
    }
    let undated = strip_dated_suffix(trimmed).unwrap_or(trimmed);
    if let Some((_, pricing)) = CHAT_MODEL_PRICING.iter().find(|(id, _)| *id == undated) {
        return Some(*pricing);
    }
    CHAT_MODEL_PRICING
        .iter()
        .filter(|(id, _)| undated.starts_with(id))
        .max_by_key(|(id, _)| id.len())
        .map(|(_, pricing)| *pricing)
}

/// Static OpenCode price, with the cache-write rate treated as free.
pub fn opencode_model_pricing(model: &str) -> Option<ModelPricing> {
    let trimmed = model.trim();
    OPENCODE_MODEL_OPTIONS
        .iter()
        .find(|option| option.id == trimmed)
        .and_then(|option| option.pricing)
        .map(|pricing| ModelPricing {
            input_per_million: pricing.input_per_million,
            cached_input_per_million: pricing.cached_input_per_million,
            cache_write_per_million: 0.0,
            output_per_million: pricing.output_per_million,
        })
}

/// `resolveMessagePricing`: OpenAI table first, then the OpenCode catalog.
pub fn resolve_message_pricing(model: Option<&str>) -> Option<ModelPricing> {
    resolve_model_pricing(model).or_else(|| model.and_then(opencode_model_pricing))
}

/// `normalizeUsageRangeDays`: one of 7/30/90, otherwise 30.
pub fn normalize_usage_range_days(value: Option<&Value>) -> u32 {
    let numeric = match value {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    match numeric {
        Some(value) if USAGE_RANGE_OPTIONS.iter().any(|days| *days as f64 == value) => value as u32,
        _ => DEFAULT_USAGE_RANGE_DAYS,
    }
}

/// `computeUsageCost`: reported cost wins, then per-million pricing with the
/// cached/cache-write buckets clamped into the prompt total.
pub fn compute_usage_cost(usage: &ChatUsage, pricing: Option<ModelPricing>) -> Option<f64> {
    if let Some(cost) = usage.cost.filter(|cost| cost.is_finite()) {
        return Some(cost);
    }
    let pricing = pricing?;
    let prompt_tokens = usage.prompt_tokens.unwrap_or(0.0);
    let cached_prompt_tokens = usage.cached_prompt_tokens.unwrap_or(0.0).min(prompt_tokens);
    let cache_write_prompt_tokens = usage
        .cache_write_prompt_tokens
        .unwrap_or(0.0)
        .min((prompt_tokens - cached_prompt_tokens).max(0.0));
    let completion_tokens = usage.completion_tokens.unwrap_or(0.0);
    let input_tokens = (prompt_tokens - cached_prompt_tokens - cache_write_prompt_tokens).max(0.0);

    Some(
        (input_tokens * pricing.input_per_million) / 1_000_000.0
            + (cached_prompt_tokens * pricing.cached_input_per_million) / 1_000_000.0
            + (cache_write_prompt_tokens * pricing.cache_write_per_million) / 1_000_000.0
            + (completion_tokens * pricing.output_per_million) / 1_000_000.0,
    )
}

/// Context-meter numbers (`computeContextStats`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextStats {
    pub total_tokens: f64,
    pub max_tokens: u64,
    pub total_cost: f64,
    pub message_count: usize,
    pub total_input_tokens: f64,
    pub total_output_tokens: f64,
}

/// Sums the reported usage of every message; there is no tokenizer estimate.
pub fn compute_context_stats(messages: &[ChatMessage], current_model: &str) -> ContextStats {
    let mut total_input_tokens = 0.0;
    let mut total_output_tokens = 0.0;
    let mut total_tokens = 0.0;
    let mut total_cost = 0.0;

    for message in messages {
        let Some(usage) = message.usage.as_ref() else {
            continue;
        };
        let prompt_tokens = usage.prompt_tokens.unwrap_or(0.0);
        let completion_tokens = usage.completion_tokens.unwrap_or(0.0);
        total_input_tokens += prompt_tokens;
        total_output_tokens += completion_tokens;
        total_tokens += usage
            .total_tokens
            .unwrap_or(prompt_tokens + completion_tokens);
        if let Some(cost) =
            compute_usage_cost(usage, resolve_message_pricing(message.model.as_deref()))
        {
            total_cost += cost;
        }
    }

    let max_tokens = CHAT_MODEL_OPTIONS
        .iter()
        .find(|option| option.id == current_model)
        .map(|option| option.max_context_tokens)
        .or_else(|| {
            OPENCODE_MODEL_OPTIONS
                .iter()
                .find(|option| option.id == current_model)
                .map(|option| option.max_context_tokens)
        })
        .unwrap_or(DEFAULT_MAX_CONTEXT_TOKENS);

    ContextStats {
        total_tokens,
        max_tokens,
        total_cost,
        message_count: messages.len(),
        total_input_tokens,
        total_output_tokens,
    }
}

fn group_thousands(integer: &str) -> String {
    let digits = integer.trim_start_matches('-');
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if integer.starts_with('-') {
        format!("-{out}")
    } else {
        out
    }
}

/// `formatTokenCount`: `Intl.NumberFormat('en-US', {maximumFractionDigits: 0})`.
pub fn format_token_count(tokens: f64) -> String {
    if !tokens.is_finite() {
        return "0".to_string();
    }
    let rounded = tokens.round();
    if rounded == 0.0 {
        return "0".to_string();
    }
    group_thousands(&format!("{rounded}"))
}

/// `formatCurrency`: USD with exactly four decimals.
pub fn format_currency(amount: f64) -> String {
    if !amount.is_finite() {
        return "$0.0000".to_string();
    }
    let negative = amount < 0.0;
    let absolute = amount.abs();
    let cents = (absolute * 10_000.0).round();
    let whole = (cents / 10_000.0).floor();
    let fraction = cents - whole * 10_000.0;
    let sign = if negative { "-" } else { "" };
    format!(
        "{sign}${}.{:04}",
        group_thousands(&format!("{whole}")),
        fraction as u64
    )
}

/// Chat footer: `>Ntk · Ntk · $0.0000`, or the total token count when the price
/// of the model is unknown.
pub fn format_usage_summary(message: &ChatMessage) -> Option<String> {
    let usage = message.usage.as_ref()?;
    let prompt_tokens = usage.prompt_tokens.unwrap_or(0.0);
    let completion_tokens = usage.completion_tokens.unwrap_or(0.0);
    let total_cost = compute_usage_cost(usage, resolve_message_pricing(message.model.as_deref()));

    let mut parts = vec![
        format!(">{}tk", format_token_count(prompt_tokens)),
        format!("{}tk", format_token_count(completion_tokens)),
    ];
    match total_cost {
        Some(cost) => parts.push(format_currency(cost)),
        None => parts.push(format!(
            "{}tk",
            format_token_count(
                usage
                    .total_tokens
                    .unwrap_or(prompt_tokens + completion_tokens)
            )
        )),
    }
    Some(parts.join(" · "))
}

// ── Shared JSON helpers ────────────────────────────────────────────────────

fn as_record(value: Option<&Value>) -> &Map {
    static EMPTY: LazyLock<Map> = LazyLock::new(Map::new);
    match value.and_then(Value::as_object) {
        Some(map) => map,
        None => &EMPTY,
    }
}

type Map = serde_json::Map<String, Value>;

fn num(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64().filter(|value| value.is_finite()),
        Some(Value::String(text)) if !text.trim().is_empty() => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite()),
        _ => None,
    }
}

fn first_num(record: &Map, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| num(record.get(*key)))
}

fn first_string(record: &Map, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        record
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

/// `timeToMs`: seconds and milliseconds are told apart by magnitude, strings go
/// through `Date.parse` first.
fn time_to_ms(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => number.as_f64().map(magnitude_to_ms),
        Some(Value::String(text)) if !text.trim().is_empty() => {
            let trimmed = text.trim();
            if let Some(millis) = parse_datetime(trimmed) {
                return Some(millis);
            }
            trimmed.parse::<f64>().ok().map(magnitude_to_ms)
        }
        _ => None,
    }
}

fn magnitude_to_ms(value: f64) -> i64 {
    let scaled = if value > 10_000_000_000.0 {
        value
    } else {
        value * 1000.0
    };
    scaled as i64
}

fn parse_datetime(value: &str) -> Option<i64> {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(value) {
        return Some(parsed.timestamp_millis());
    }
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return Some(
            Utc.from_utc_datetime(&date.and_hms_opt(0, 0, 0)?)
                .timestamp_millis(),
        );
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(value, format) {
            return Some(Utc.from_utc_datetime(&naive).timestamp_millis());
        }
    }
    None
}

fn time_to_seconds(value: Option<&Value>) -> Option<i64> {
    time_to_ms(value).map(|ms| ms.div_euclid(1000))
}

fn percent_of(used: Option<f64>, limit: Option<f64>) -> f64 {
    match (used, limit) {
        (Some(used), Some(limit)) if limit > 0.0 => (used / limit * 100.0).clamp(0.0, 100.0),
        _ => 0.0,
    }
}

/// `unwrap`: `{ data: { … } }` envelopes win over the top-level object.
fn unwrap_envelope(raw: Option<&Value>) -> Map {
    let record = as_record(raw).clone();
    let data = as_record(record.get("data")).clone();
    if data.is_empty() {
        record
    } else {
        data
    }
}

fn find_array(raw: Option<&Value>, keys: &[&str]) -> Vec<Value> {
    if let Some(items) = raw.and_then(Value::as_array) {
        return items.clone();
    }
    let record = unwrap_envelope(raw);
    keys.iter()
        .find_map(|key| record.get(*key).and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

fn product_label(product: Option<&str>) -> Option<String> {
    match product {
        Some("go") => Some("Go".to_string()),
        Some("go-plus") => Some("Go Plus".to_string()),
        Some("go-teams") => Some("Go Teams".to_string()),
        Some(other) => Some(other.to_string()),
        None => None,
    }
}

// ── OpenCode usage parsers ─────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OpenCodeUsageMeters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<OpenCodeUsageMeter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub week: Option<OpenCodeUsageMeter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub month: Option<OpenCodeUsageMeter>,
}

impl OpenCodeUsageMeters {
    pub fn is_empty(&self) -> bool {
        self.five_hour.is_none() && self.week.is_none() && self.month.is_none()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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

/// `OpenCodeUsageSnapshot`: everything the Settings panel paints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageSnapshot {
    pub fetched_at: i64,
    pub range_days: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go: Option<OpenCodeUsageGo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend: Option<UsageMetrics>,
    #[serde(default)]
    pub errors: Vec<OpenCodeUsageError>,
}

/// `GET https://opencode.ai/inference/go/v1/usage`.
pub fn parse_go_usage_response(raw: Option<&Value>) -> Option<OpenCodeUsageGo> {
    let record = as_record(raw);
    let root = if record.contains_key("usage") {
        as_record(record.get("usage")).clone()
    } else {
        record.clone()
    };
    if root.is_empty() {
        return None;
    }

    let map_meter = |value: Option<&Value>| -> Option<OpenCodeUsageMeter> {
        let entry = as_record(value);
        if entry.is_empty() {
            return None;
        }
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
    };

    let meters = OpenCodeUsageMeters {
        five_hour: map_meter(
            root.get("rolling")
                .or_else(|| root.get("fiveHour"))
                .or_else(|| root.get("five_hour")),
        ),
        week: map_meter(root.get("weekly").or_else(|| root.get("week"))),
        month: map_meter(root.get("monthly").or_else(|| root.get("month"))),
    };

    if meters.is_empty() {
        return None;
    }
    Some(OpenCodeUsageGo {
        meters,
        ..OpenCodeUsageGo::default()
    })
}

/// `GET https://opencode.ai/console/api/go/status` (used/limit micro-cents).
pub fn parse_go_status_response(raw: Option<&Value>) -> Option<OpenCodeUsageGo> {
    let record = unwrap_envelope(raw);
    if record.is_empty() {
        return None;
    }

    let access = as_record(record.get("access")).clone();
    let meters_record = if access.get("meters").is_some_and(Value::is_object) {
        as_record(access.get("meters")).clone()
    } else {
        as_record(record.get("meters")).clone()
    };

    let map_meter = |value: Option<&Value>| -> Option<OpenCodeUsageMeter> {
        let entry = as_record(value);
        if entry.is_empty() {
            return None;
        }
        let used_micro =
            num(entry.get("usedMicroCents")).or_else(|| num(entry.get("used_micro_cents")));
        let limit_micro =
            num(entry.get("limitMicroCents")).or_else(|| num(entry.get("limit_micro_cents")));
        Some(OpenCodeUsageMeter {
            percent: percent_of(used_micro, limit_micro),
            limited: Some(match (used_micro, limit_micro) {
                (Some(used), Some(limit)) => used >= limit,
                _ => false,
            }),
            used_usd: used_micro.map(|used| used / MICRO_CENTS_PER_USD),
            limit_usd: limit_micro.map(|limit| limit / MICRO_CENTS_PER_USD),
            resets_at: time_to_ms(
                entry
                    .get("resetsAt")
                    .or_else(|| entry.get("resets_at"))
                    .or_else(|| access.get("endsAt"))
                    .or_else(|| access.get("ends_at")),
            ),
        })
    };

    let meters = OpenCodeUsageMeters {
        five_hour: map_meter(
            meters_record
                .get("fiveHour")
                .or_else(|| meters_record.get("five_hour")),
        ),
        week: map_meter(
            meters_record
                .get("week")
                .or_else(|| meters_record.get("weekly")),
        ),
        month: map_meter(
            meters_record
                .get("month")
                .or_else(|| meters_record.get("monthly")),
        ),
    };

    let product = first_string(&record, &["product", "plan", "planID"]);
    if product.is_none() && meters.is_empty() {
        return None;
    }

    Some(OpenCodeUsageGo {
        product: product_label(product.as_deref()),
        access_ends_at: time_to_ms(
            access
                .get("endsAt")
                .or_else(|| access.get("ends_at"))
                .or_else(|| record.get("endsAt"))
                .or_else(|| record.get("ends_at")),
        ),
        cancel_at_period_end: if record.get("cancelAtPeriodEnd").and_then(Value::as_bool)
            == Some(true)
            || record.get("cancel_at_period_end").and_then(Value::as_bool) == Some(true)
        {
            Some(true)
        } else {
            None
        },
        use_balance: record.get("useBalance").and_then(Value::as_bool),
        meters,
    })
}

/// Merges the console subscription metadata with the inference usage meters.
pub fn merge_go_usage(
    status: Option<&OpenCodeUsageGo>,
    usage: Option<&OpenCodeUsageGo>,
) -> Option<OpenCodeUsageGo> {
    if status.is_none() && usage.is_none() {
        return None;
    }
    let mut meters = OpenCodeUsageMeters::default();
    for key in ["fiveHour", "week", "month"] {
        let from_status = status.and_then(|go| match key {
            "fiveHour" => go.meters.five_hour.as_ref(),
            "week" => go.meters.week.as_ref(),
            _ => go.meters.month.as_ref(),
        });
        let from_usage = usage.and_then(|go| match key {
            "fiveHour" => go.meters.five_hour.as_ref(),
            "week" => go.meters.week.as_ref(),
            _ => go.meters.month.as_ref(),
        });
        if from_status.is_none() && from_usage.is_none() {
            continue;
        }
        let merged = OpenCodeUsageMeter {
            percent: from_usage
                .map(|meter| meter.percent)
                .or_else(|| from_status.map(|meter| meter.percent))
                .unwrap_or(0.0),
            limited: from_usage
                .and_then(|meter| meter.limited)
                .or_else(|| from_status.and_then(|meter| meter.limited)),
            used_usd: from_status.and_then(|meter| meter.used_usd),
            limit_usd: from_status.and_then(|meter| meter.limit_usd),
            resets_at: from_usage
                .and_then(|meter| meter.resets_at)
                .or_else(|| from_status.and_then(|meter| meter.resets_at)),
        };
        match key {
            "fiveHour" => meters.five_hour = Some(merged),
            "week" => meters.week = Some(merged),
            _ => meters.month = Some(merged),
        }
    }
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

/// `ParsedUsageSummary` — what `/console/api/usage/summary` yields.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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

/// `GET /console/api/usage/summary?range=30d` (tolerant of field casing).
pub fn parse_usage_summary(raw: Option<&Value>) -> Option<ParsedUsageSummary> {
    let unwrapped = unwrap_envelope(raw);
    let summary = as_record(unwrapped.get("summary")).clone();
    let record = if summary.is_empty() {
        unwrapped
    } else {
        summary
    };
    if record.is_empty() {
        return None;
    }

    let cost_micro = first_num(
        &record,
        &[
            "totalCostMicroCents",
            "total_cost_micro_cents",
            "costMicroCents",
        ],
    );
    let cost_usd = first_num(&record, &["totalCost", "total_cost", "cost"]);
    let services: Vec<UsageServiceBreakdown> = record
        .get("services")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let entry = as_record(Some(item));
                    let label = first_string(
                        entry,
                        &["service", "label", "name", "lineItem", "line_item"],
                    )?;
                    let micro = first_num(
                        entry,
                        &[
                            "totalCostMicroCents",
                            "total_cost_micro_cents",
                            "costMicroCents",
                        ],
                    );
                    let usd = first_num(entry, &["amount", "cost", "totalCost"]);
                    Some(UsageServiceBreakdown {
                        label,
                        amount: micro
                            .map(|micro| micro / MICRO_CENTS_PER_USD)
                            .or(usd)
                            .unwrap_or(0.0),
                        quantity: first_num(entry, &["totalRequests", "requests", "quantity"]),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Some(ParsedUsageSummary {
        total_cost: cost_micro
            .map(|micro| micro / MICRO_CENTS_PER_USD)
            .or(cost_usd),
        total_requests: first_num(
            &record,
            &[
                "totalRequests",
                "total_requests",
                "requests",
                "requestCount",
            ],
        ),
        total_input_tokens: first_num(
            &record,
            &[
                "totalInputTokens",
                "total_input_tokens",
                "inputTokens",
                "promptTokens",
            ],
        ),
        total_output_tokens: first_num(
            &record,
            &[
                "totalOutputTokens",
                "total_output_tokens",
                "outputTokens",
                "completionTokens",
            ],
        ),
        total_cached_input_tokens: first_num(
            &record,
            &[
                "totalCacheReadTokens",
                "total_cache_read_tokens",
                "cachedInputTokens",
                "cached_input_tokens",
            ],
        ),
        services: if services.is_empty() {
            None
        } else {
            Some(services)
        },
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// `null` in the TypeScript type when the price is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UsageErrorCode {
    AdminKeyMissing,
    Unauthorized,
    RateLimited,
    Network,
    Unknown,
}

impl UsageErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            UsageErrorCode::AdminKeyMissing => "ADMIN_KEY_MISSING",
            UsageErrorCode::Unauthorized => "UNAUTHORIZED",
            UsageErrorCode::RateLimited => "RATE_LIMITED",
            UsageErrorCode::Network => "NETWORK",
            UsageErrorCode::Unknown => "UNKNOWN",
        }
    }
}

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

impl OpenCodeUsageErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            OpenCodeUsageErrorCode::KeyMissing => "KEY_MISSING",
            OpenCodeUsageErrorCode::Unauthorized => "UNAUTHORIZED",
            OpenCodeUsageErrorCode::Forbidden => "FORBIDDEN",
            OpenCodeUsageErrorCode::NotFound => "NOT_FOUND",
            OpenCodeUsageErrorCode::RateLimited => "RATE_LIMITED",
            OpenCodeUsageErrorCode::Network => "NETWORK",
            OpenCodeUsageErrorCode::Unknown => "UNKNOWN",
        }
    }
}

/// A project selectable in the OpenAI usage panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageProject {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// `GET /console/api/usage/cost-by-day?range=30d`.
pub fn parse_cost_by_day_response(raw: Option<&Value>) -> Vec<UsageCostPoint> {
    let mut points: Vec<UsageCostPoint> = find_array(
        raw,
        &["data", "days", "daily", "costByDay", "cost_by_day", "items"],
    )
    .iter()
    .filter_map(|item| {
        let entry = as_record(Some(item));
        let start = time_to_seconds(
            entry
                .get("date")
                .or_else(|| entry.get("day"))
                .or_else(|| entry.get("startTime"))
                .or_else(|| entry.get("start_time"))
                .or_else(|| entry.get("timestamp")),
        )?;
        let micro = first_num(
            entry,
            &[
                "totalCostMicroCents",
                "total_cost_micro_cents",
                "costMicroCents",
            ],
        );
        let usd = first_num(entry, &["totalCost", "total_cost", "amount", "cost"]);
        Some(UsageCostPoint {
            start_time: start,
            end_time: start + DAY_SECONDS,
            amount: micro
                .map(|micro| micro / MICRO_CENTS_PER_USD)
                .or(usd)
                .unwrap_or(0.0),
        })
    })
    .collect();
    points.sort_by_key(|point| point.start_time);
    points
}

/// `GET /console/api/usage/models?range=30d`.
pub fn parse_models_response(raw: Option<&Value>) -> Vec<UsageModelBreakdown> {
    find_array(raw, &["data", "models", "byModel", "by_model", "items"])
        .iter()
        .filter_map(|item| {
            let entry = as_record(Some(item));
            let model = first_string(entry, &["model", "modelID", "model_id", "id", "name"])?;
            let cost_micro = first_num(
                entry,
                &[
                    "totalCostMicroCents",
                    "total_cost_micro_cents",
                    "costMicroCents",
                ],
            );
            let cost_usd = first_num(entry, &["estimatedCost", "cost", "totalCost", "total_cost"]);
            Some(UsageModelBreakdown {
                model,
                requests: first_num(
                    entry,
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
                    entry,
                    &[
                        "inputTokens",
                        "totalInputTokens",
                        "total_input_tokens",
                        "promptTokens",
                    ],
                )
                .unwrap_or(0.0),
                cached_input_tokens: first_num(
                    entry,
                    &[
                        "cachedInputTokens",
                        "totalCacheReadTokens",
                        "cacheReadTokens",
                        "cached_tokens",
                    ],
                )
                .unwrap_or(0.0),
                output_tokens: first_num(
                    entry,
                    &[
                        "outputTokens",
                        "totalOutputTokens",
                        "total_output_tokens",
                        "completionTokens",
                    ],
                )
                .unwrap_or(0.0),
                estimated_cost: cost_micro
                    .map(|micro| micro / MICRO_CENTS_PER_USD)
                    .or(cost_usd),
                allowance: None,
            })
        })
        .collect()
}

/// Inputs of `buildOpenCodeSpend`.
#[derive(Debug, Clone, Default)]
pub struct BuildOpenCodeSpendInput {
    pub range_days: u32,
    pub start_time: i64,
    pub end_time: i64,
    pub now: Option<i64>,
    pub summary: Option<ParsedUsageSummary>,
    pub daily: Vec<UsageCostPoint>,
    pub models: Vec<UsageModelBreakdown>,
    pub services: Vec<UsageServiceBreakdown>,
}

/// `buildOpenCodeSpend`: summary totals win, daily/model detail is preserved.
pub fn build_opencode_spend(input: &BuildOpenCodeSpendInput) -> UsageMetrics {
    let mut raw_daily = input.daily.clone();
    raw_daily.sort_by_key(|point| point.start_time);

    let end_day = input.end_time.div_euclid(DAY_SECONDS) * DAY_SECONDS;
    let range_days = input.range_days.max(1);
    let start_day = end_day - (range_days as i64 - 1) * DAY_SECONDS;
    let by_day: std::collections::BTreeMap<i64, UsageCostPoint> = raw_daily
        .iter()
        .map(|point| {
            (
                point.start_time.div_euclid(DAY_SECONDS) * DAY_SECONDS,
                point.clone(),
            )
        })
        .collect();
    let daily: Vec<UsageCostPoint> = if raw_daily.is_empty() {
        Vec::new()
    } else {
        (0..range_days)
            .map(|index| {
                let start = start_day + index as i64 * DAY_SECONDS;
                by_day.get(&start).cloned().unwrap_or(UsageCostPoint {
                    start_time: start,
                    end_time: start + DAY_SECONDS,
                    amount: 0.0,
                })
            })
            .collect()
    };

    let mut models = input.models.clone();
    models.sort_by(|a, b| {
        let cost_a = a.estimated_cost.unwrap_or(-1.0);
        let cost_b = b.estimated_cost.unwrap_or(-1.0);
        if cost_b != cost_a {
            return cost_b
                .partial_cmp(&cost_a)
                .unwrap_or(std::cmp::Ordering::Equal);
        }
        let tokens_a = a.input_tokens + a.output_tokens;
        let tokens_b = b.input_tokens + b.output_tokens;
        tokens_b
            .partial_cmp(&tokens_a)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let daily_cost: f64 = daily.iter().map(|point| point.amount).sum();
    let model_requests: f64 = models.iter().map(|model| model.requests).sum();
    let summary = input.summary.clone().unwrap_or_default();
    let total_cost = summary.total_cost.unwrap_or(daily_cost);
    let total_requests = summary.total_requests.unwrap_or(model_requests);
    let total_input_tokens = summary
        .total_input_tokens
        .unwrap_or_else(|| models.iter().map(|model| model.input_tokens).sum());
    let total_output_tokens = summary
        .total_output_tokens
        .unwrap_or_else(|| models.iter().map(|model| model.output_tokens).sum());
    let total_cached_input_tokens = summary
        .total_cached_input_tokens
        .unwrap_or_else(|| models.iter().map(|model| model.cached_input_tokens).sum());

    UsageMetrics {
        range_days,
        start_time: input.start_time,
        end_time: input.end_time,
        fetched_at: input.now.unwrap_or(0),
        currency: "usd".to_string(),
        total_cost,
        total_requests,
        total_input_tokens,
        total_output_tokens,
        total_cached_input_tokens: Some(total_cached_input_tokens),
        daily: if daily.is_empty() {
            vec![UsageCostPoint {
                start_time: input.start_time,
                end_time: input.end_time,
                amount: total_cost,
            }]
        } else {
            daily
        },
        by_service: input.services.clone(),
        by_model: models,
        allowance: None,
    }
}

// ── Local ledger aggregation ───────────────────────────────────────────────

fn day_start_seconds(timestamp_ms: i64) -> i64 {
    let Some(datetime) = Utc.timestamp_millis_opt(timestamp_ms).single() else {
        return timestamp_ms.div_euclid(1000);
    };
    let date = datetime.date_naive();
    Utc.from_utc_datetime(&date.and_hms_opt(0, 0, 0).unwrap_or_default())
        .timestamp()
}

/// `buildLocalUsageMetrics`: UTC-midnight buckets for exactly `range_days`
/// days ending today, per-model and per-service breakdowns.
pub fn build_local_usage_metrics(
    entries: &[AiUsageEntry],
    range_days: u32,
    now: i64,
    provider: Option<&str>,
) -> UsageMetrics {
    let range_days = range_days.max(1);
    let end_day = day_start_seconds(now);
    let start_time = end_day - (range_days as i64 - 1) * DAY_SECONDS;
    let end_time = end_day + DAY_SECONDS;

    let filtered: Vec<&AiUsageEntry> = entries
        .iter()
        .filter(|entry| {
            (entry.timestamp as f64) / 1000.0 >= start_time as f64
                && provider.is_none_or(|provider| entry.provider == provider)
        })
        .collect();

    let mut daily_map: std::collections::BTreeMap<i64, UsageCostPoint> =
        std::collections::BTreeMap::new();
    for index in 0..range_days {
        let start = start_time + index as i64 * DAY_SECONDS;
        daily_map.insert(
            start,
            UsageCostPoint {
                start_time: start,
                end_time: start + DAY_SECONDS,
                amount: 0.0,
            },
        );
    }

    let mut model_map: std::collections::BTreeMap<String, UsageModelBreakdown> =
        std::collections::BTreeMap::new();
    let mut service_map: std::collections::BTreeMap<String, UsageServiceBreakdown> =
        std::collections::BTreeMap::new();

    let mut total_cost = 0.0;
    let mut total_input_tokens = 0.0;
    let mut total_output_tokens = 0.0;
    let mut total_allowance = 0.0;

    for entry in &filtered {
        let day = day_start_seconds(entry.timestamp);
        let cost = entry.billable_cost();
        if let Some(bucket) = daily_map.get_mut(&day) {
            bucket.amount += cost;
        }
        total_cost += cost;
        total_input_tokens += entry.prompt_tokens;
        total_output_tokens += entry.completion_tokens;
        total_allowance += entry.allowance.unwrap_or(0.0);

        let model = model_map
            .entry(entry.model.clone())
            .or_insert_with(|| UsageModelBreakdown {
                model: entry.model.clone(),
                requests: 0.0,
                input_tokens: 0.0,
                cached_input_tokens: 0.0,
                output_tokens: 0.0,
                estimated_cost: Some(0.0),
                allowance: Some(0.0),
            });
        model.requests += 1.0;
        model.input_tokens += entry.prompt_tokens;
        model.cached_input_tokens += entry.cached_prompt_tokens.unwrap_or(0.0);
        model.output_tokens += entry.completion_tokens;
        model.estimated_cost = Some(model.estimated_cost.unwrap_or(0.0) + cost);
        model.allowance = Some(model.allowance.unwrap_or(0.0) + entry.allowance.unwrap_or(0.0));

        let service = service_map
            .entry(entry.kind.service_label().to_string())
            .or_insert_with(|| UsageServiceBreakdown {
                label: entry.kind.service_label().to_string(),
                amount: 0.0,
                quantity: Some(0.0),
            });
        service.amount += cost;
        service.quantity = Some(service.quantity.unwrap_or(0.0) + 1.0);
    }

    let mut by_service: Vec<UsageServiceBreakdown> = service_map.into_values().collect();
    by_service.sort_by(|a, b| {
        b.amount
            .partial_cmp(&a.amount)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut by_model: Vec<UsageModelBreakdown> = model_map.into_values().collect();
    by_model.sort_by(|a, b| {
        let cost_a = a.estimated_cost.unwrap_or(0.0);
        let cost_b = b.estimated_cost.unwrap_or(0.0);
        cost_b
            .partial_cmp(&cost_a)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    UsageMetrics {
        range_days,
        start_time,
        end_time,
        fetched_at: now,
        currency: "usd".to_string(),
        total_cost,
        total_requests: filtered.len() as f64,
        total_input_tokens,
        total_output_tokens,
        total_cached_input_tokens: None,
        daily: daily_map.into_values().collect(),
        by_service,
        by_model,
        allowance: if total_allowance == 0.0 {
            None
        } else {
            Some(total_allowance)
        },
    }
}

/// Day buckets of the ledger (UTC midnight, ascending).
pub fn ledger_daily_totals(
    entries: &[AiUsageEntry],
    range_days: u32,
    now: i64,
) -> Vec<UsageCostPoint> {
    build_local_usage_metrics(entries, range_days, now, None).daily
}

/// Per-model totals of the ledger, most expensive first.
pub fn ledger_model_totals(entries: &[AiUsageEntry]) -> Vec<UsageModelBreakdown> {
    let now = entries
        .iter()
        .map(|entry| entry.timestamp)
        .max()
        .unwrap_or(0);
    build_local_usage_metrics(entries, DEFAULT_USAGE_RANGE_DAYS, now, None).by_model
}

// ── Ledger retention ───────────────────────────────────────────────────────

/// Drops entries older than 90 days and keeps the last [`MAX_LEDGER_ENTRIES`].
pub fn trim_ledger(entries: Vec<AiUsageEntry>, now: i64) -> Vec<AiUsageEntry> {
    let cutoff = now - LEDGER_MAX_AGE_MS;
    let mut kept: Vec<AiUsageEntry> = entries
        .into_iter()
        .filter(|entry| entry.timestamp >= cutoff)
        .collect();
    if kept.len() > MAX_LEDGER_ENTRIES {
        kept.drain(..kept.len() - MAX_LEDGER_ENTRIES);
    }
    kept
}

/// `recordAiUsage`'s in-memory step: append, prune, trim.
pub fn append_entry(entries: &mut Vec<AiUsageEntry>, entry: AiUsageEntry, now: i64) {
    entries.push(entry);
    *entries = trim_ledger(std::mem::take(entries), now);
}

/// Entries still inside the retention window (`getAiUsageEntries`).
pub fn recent_entries(entries: &[AiUsageEntry], now: i64) -> Vec<AiUsageEntry> {
    let cutoff = now - LEDGER_MAX_AGE_MS;
    entries
        .iter()
        .filter(|entry| entry.timestamp >= cutoff)
        .cloned()
        .collect()
}

/// Builds a ledger entry from a chat usage payload (`recordAiUsage`).
pub fn usage_entry_from_chat(
    id: impl Into<String>,
    provider: impl Into<String>,
    model: impl Into<String>,
    kind: AiUsageKind,
    usage: &ChatUsage,
    timestamp: i64,
) -> AiUsageEntry {
    AiUsageEntry {
        id: id.into(),
        timestamp,
        provider: provider.into(),
        model: model.into(),
        kind,
        prompt_tokens: usage.prompt_tokens.unwrap_or(0.0),
        cached_prompt_tokens: usage.cached_prompt_tokens,
        cache_write_prompt_tokens: usage.cache_write_prompt_tokens,
        completion_tokens: usage.completion_tokens.unwrap_or(0.0),
        reasoning_tokens: usage.reasoning_tokens,
        total_tokens: usage.total_tokens,
        cost: usage.cost,
        list_cost: usage.list_cost,
        allowance: usage.allowance,
        billing_source: usage.billing_source.clone(),
    }
}

// ── OpenAI Admin aggregation ───────────────────────────────────────────────

/// One `organization.costs.result` row.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrganizationCostsResult {
    pub amount_value: Option<f64>,
    pub currency: Option<String>,
    pub line_item: Option<String>,
    pub quantity: Option<f64>,
}

/// One `organization.costs` bucket.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrganizationCostsBucket {
    pub start_time: i64,
    pub end_time: i64,
    pub results: Vec<OrganizationCostsResult>,
}

/// One `organization.usage.completions.result` row.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrganizationUsageResult {
    pub input_tokens: f64,
    pub output_tokens: f64,
    pub num_model_requests: f64,
    pub input_cached_tokens: Option<f64>,
    pub model: Option<String>,
}

/// One `organization.usage.completions` bucket.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OrganizationUsageBucket {
    pub start_time: i64,
    pub end_time: i64,
    pub results: Vec<OrganizationUsageResult>,
}

/// `buildUsageMetrics` input.
#[derive(Debug, Clone, Default)]
pub struct BuildUsageMetricsInput {
    pub range_days: u32,
    pub start_time: i64,
    pub end_time: i64,
    pub cost_buckets: Vec<OrganizationCostsBucket>,
    pub usage_buckets: Vec<OrganizationUsageBucket>,
    pub now: Option<i64>,
}

/// `buildUsageMetrics`: daily cost, service split and per-model estimates.
pub fn build_usage_metrics(input: &BuildUsageMetricsInput) -> UsageMetrics {
    let mut sorted_costs = input.cost_buckets.clone();
    sorted_costs.sort_by_key(|bucket| bucket.start_time);
    let daily: Vec<UsageCostPoint> = sorted_costs
        .iter()
        .map(|bucket| UsageCostPoint {
            start_time: bucket.start_time,
            end_time: bucket.end_time,
            amount: bucket
                .results
                .iter()
                .map(|result| result.amount_value.unwrap_or(0.0))
                .sum(),
        })
        .collect();

    let mut service_totals: std::collections::BTreeMap<String, (f64, f64)> =
        std::collections::BTreeMap::new();
    let mut currency = "usd".to_string();
    for bucket in &input.cost_buckets {
        for result in &bucket.results {
            let label = result
                .line_item
                .as_deref()
                .map(str::trim)
                .filter(|label| !label.is_empty())
                .unwrap_or("Other")
                .to_string();
            let entry = service_totals.entry(label).or_insert((0.0, 0.0));
            entry.0 += result.amount_value.unwrap_or(0.0);
            entry.1 += result.quantity.unwrap_or(0.0);
            if let Some(code) = result.currency.as_deref().filter(|code| !code.is_empty()) {
                currency = code.to_lowercase();
            }
        }
    }

    let mut by_service: Vec<UsageServiceBreakdown> = service_totals
        .into_iter()
        .map(|(label, (amount, quantity))| UsageServiceBreakdown {
            label,
            amount,
            quantity: if quantity == 0.0 {
                None
            } else {
                Some(quantity)
            },
        })
        .collect();
    by_service.sort_by(|a, b| {
        b.amount
            .partial_cmp(&a.amount)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut model_totals: std::collections::BTreeMap<String, (f64, f64, f64, f64)> =
        std::collections::BTreeMap::new();
    let mut total_requests = 0.0;
    let mut total_input_tokens = 0.0;
    let mut total_output_tokens = 0.0;

    for bucket in &input.usage_buckets {
        for result in &bucket.results {
            let model = result
                .model
                .as_deref()
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .unwrap_or("Unknown")
                .to_string();
            let entry = model_totals.entry(model).or_insert((0.0, 0.0, 0.0, 0.0));
            let input_tokens = result.input_tokens;
            let cached_input_tokens = result.input_cached_tokens.unwrap_or(0.0).min(input_tokens);
            entry.0 += result.num_model_requests;
            entry.1 += input_tokens;
            entry.2 += cached_input_tokens;
            entry.3 += result.output_tokens;

            total_requests += result.num_model_requests;
            total_input_tokens += input_tokens;
            total_output_tokens += result.output_tokens;
        }
    }

    let mut by_model: Vec<UsageModelBreakdown> = model_totals
        .into_iter()
        .map(
            |(model, (requests, input_tokens, cached_input_tokens, output_tokens))| {
                let pricing = resolve_model_pricing(Some(&model));
                let estimated_cost = pricing.map(|pricing| {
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
    by_model.sort_by(|a, b| {
        let cost_a = a.estimated_cost.unwrap_or(-1.0);
        let cost_b = b.estimated_cost.unwrap_or(-1.0);
        if cost_b != cost_a {
            return cost_b
                .partial_cmp(&cost_a)
                .unwrap_or(std::cmp::Ordering::Equal);
        }
        let tokens_a = a.input_tokens + a.output_tokens;
        let tokens_b = b.input_tokens + b.output_tokens;
        tokens_b
            .partial_cmp(&tokens_a)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let total_cost: f64 = daily.iter().map(|point| point.amount).sum();

    UsageMetrics {
        range_days: input.range_days,
        start_time: input.start_time,
        end_time: input.end_time,
        fetched_at: input.now.unwrap_or(0),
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

/// Parses an `organization/costs` response page into buckets.
pub fn parse_organization_costs_response(raw: Option<&Value>) -> Vec<OrganizationCostsBucket> {
    find_array(raw, &["data", "buckets", "items"])
        .iter()
        .filter_map(|bucket| {
            let bucket = as_record(Some(bucket));
            let start_time =
                num(bucket.get("start_time")).or_else(|| num(bucket.get("startTime")))?;
            let end_time = num(bucket.get("end_time"))
                .or_else(|| num(bucket.get("endTime")))
                .unwrap_or(start_time);
            let results = bucket
                .get("results")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| {
                            let entry = as_record(Some(item));
                            let amount = as_record(entry.get("amount"));
                            OrganizationCostsResult {
                                amount_value: num(amount.get("value")),
                                currency: amount
                                    .get("currency")
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                                line_item: entry
                                    .get("line_item")
                                    .or_else(|| entry.get("lineItem"))
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                                quantity: num(entry.get("quantity")),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(OrganizationCostsBucket {
                start_time: start_time as i64,
                end_time: end_time as i64,
                results,
            })
        })
        .collect()
}

/// Parses an `organization/usage/completions` response page into buckets.
pub fn parse_organization_usage_response(raw: Option<&Value>) -> Vec<OrganizationUsageBucket> {
    find_array(raw, &["data", "buckets", "items"])
        .iter()
        .filter_map(|bucket| {
            let bucket = as_record(Some(bucket));
            let start_time =
                num(bucket.get("start_time")).or_else(|| num(bucket.get("startTime")))?;
            let end_time = num(bucket.get("end_time"))
                .or_else(|| num(bucket.get("endTime")))
                .unwrap_or(start_time);
            let results = bucket
                .get("results")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| {
                            let entry = as_record(Some(item));
                            OrganizationUsageResult {
                                input_tokens: num(entry.get("input_tokens"))
                                    .or_else(|| num(entry.get("inputTokens")))
                                    .unwrap_or(0.0),
                                output_tokens: num(entry.get("output_tokens"))
                                    .or_else(|| num(entry.get("outputTokens")))
                                    .unwrap_or(0.0),
                                num_model_requests: num(entry.get("num_model_requests"))
                                    .or_else(|| num(entry.get("numModelRequests")))
                                    .unwrap_or(0.0),
                                input_cached_tokens: num(entry.get("input_cached_tokens"))
                                    .or_else(|| num(entry.get("inputCachedTokens"))),
                                model: entry
                                    .get("model")
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(OrganizationUsageBucket {
                start_time: start_time as i64,
                end_time: end_time as i64,
                results,
            })
        })
        .collect()
}

/// The model catalogue, exposed for UI code that needs labels next to numbers.
pub fn model_option(model_id: &str) -> Option<&'static AiModelOption> {
    OPENCODE_MODEL_OPTIONS
        .iter()
        .find(|option| option.id == model_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{ChatMessage, ChatUsage};
    use serde_json::json;

    fn entry(id: &str, overrides: Value) -> AiUsageEntry {
        let mut base = json!({
            "id": id,
            "timestamp": 0,
            "provider": "opencode",
            "model": "gpt-6-luna",
            "kind": "chat",
            "promptTokens": 100,
            "completionTokens": 50,
            "totalTokens": 150
        });
        if let (Some(base), Some(overrides)) = (base.as_object_mut(), overrides.as_object()) {
            for (key, value) in overrides {
                base.insert(key.clone(), value.clone());
            }
        }
        serde_json::from_value(base).unwrap()
    }

    fn message(model: &str, usage: Value) -> ChatMessage {
        serde_json::from_value(json!({
            "id": "m1",
            "role": "assistant",
            "content": "hello",
            "createdAt": 0,
            "model": model,
            "usage": usage
        }))
        .unwrap()
    }

    #[test]
    fn usage_range_days_normalize() {
        assert_eq!(normalize_usage_range_days(Some(&json!(7))), 7);
        assert_eq!(normalize_usage_range_days(Some(&json!(30))), 30);
        assert_eq!(normalize_usage_range_days(Some(&json!(90))), 90);
        assert_eq!(
            normalize_usage_range_days(Some(&json!(14))),
            DEFAULT_USAGE_RANGE_DAYS
        );
        assert_eq!(normalize_usage_range_days(Some(&json!("90"))), 90);
        assert_eq!(
            normalize_usage_range_days(Some(&json!("nope"))),
            DEFAULT_USAGE_RANGE_DAYS
        );
        assert_eq!(normalize_usage_range_days(None), DEFAULT_USAGE_RANGE_DAYS);
        assert_eq!(USAGE_RANGE_OPTIONS, [7, 30, 90]);
    }

    #[test]
    fn pricing_resolves_exact_undated_and_prefix() {
        let luna = resolve_model_pricing(Some("gpt-6-luna")).unwrap();
        assert_eq!(luna.input_per_million, 0.1);
        assert_eq!(luna.output_per_million, 0.5);

        let dated = resolve_model_pricing(Some("gpt-6-luna-2026-01-15")).unwrap();
        assert_eq!(dated, luna);

        let prefixed = resolve_model_pricing(Some("gpt-6.1-sol-preview")).unwrap();
        assert_eq!(prefixed.input_per_million, 2.0);

        assert_eq!(resolve_model_pricing(Some("  gpt-6-luna  ")), Some(luna));
        assert_eq!(resolve_model_pricing(Some("")), None);
        assert_eq!(resolve_model_pricing(Some("   ")), None);
        assert_eq!(resolve_model_pricing(None), None);
        assert_eq!(resolve_model_pricing(Some("gpt-3.5")), None);

        // OpenCode catalog pricing treats cache writes as free.
        let opencode = opencode_model_pricing("gpt-6-luna").or_else(|| {
            OPENCODE_MODEL_OPTIONS
                .iter()
                .find(|option| option.pricing.is_some())
                .and_then(|option| opencode_model_pricing(&option.id))
        });
        let opencode = opencode.expect("an OpenCode model with pricing");
        assert_eq!(opencode.cache_write_per_million, 0.0);
    }

    #[test]
    fn usage_cost_prefers_reported_and_clamps_buckets() {
        let pricing = Some(ModelPricing {
            input_per_million: 1.0,
            cached_input_per_million: 0.5,
            cache_write_per_million: 2.0,
            output_per_million: 4.0,
        });
        let usage = ChatUsage {
            prompt_tokens: Some(1_000_000.0),
            cached_prompt_tokens: Some(400_000.0),
            cache_write_prompt_tokens: Some(100_000.0),
            completion_tokens: Some(500_000.0),
            ..ChatUsage::default()
        };
        // 500k input @1 + 400k cached @0.5 + 100k cache-write @2 + 500k output @4
        let cost = compute_usage_cost(&usage, pricing).unwrap();
        assert!((cost - (0.5 + 0.2 + 0.2 + 2.0)).abs() < 1e-9);

        let reported = ChatUsage {
            cost: Some(0.42),
            ..usage.clone()
        };
        assert_eq!(compute_usage_cost(&reported, pricing), Some(0.42));
        assert_eq!(compute_usage_cost(&usage, None), None);

        // Cached + cache-write never exceed the prompt total.
        let over = ChatUsage {
            prompt_tokens: Some(10.0),
            cached_prompt_tokens: Some(100.0),
            cache_write_prompt_tokens: Some(100.0),
            completion_tokens: Some(0.0),
            ..ChatUsage::default()
        };
        let cost = compute_usage_cost(&over, pricing).unwrap();
        assert!((cost - 10.0 * 0.5 / 1_000_000.0).abs() < 1e-12);
    }

    #[test]
    fn context_stats_sum_only_reported_usage() {
        let messages = vec![
            message(
                "gpt-6-luna",
                json!({"promptTokens": 1000, "completionTokens": 500, "totalTokens": 1500}),
            ),
            message(
                "gpt-6-luna",
                json!({"promptTokens": 2000, "completionTokens": 1000}),
            ),
        ];
        let stats = compute_context_stats(&messages, "gpt-6-luna");
        assert_eq!(stats.total_input_tokens, 3000.0);
        assert_eq!(stats.total_output_tokens, 1500.0);
        assert_eq!(stats.total_tokens, 4500.0);
        assert_eq!(stats.message_count, 2);
        assert_eq!(stats.max_tokens, 1_050_000);
        // Two luna calls: 3000 input @0.1 + 1500 output @0.5 per million.
        let expected = (3000.0 * 0.1 + 1500.0 * 0.5) / 1_000_000.0;
        assert!((stats.total_cost - expected).abs() < 1e-12);

        let unknown = compute_context_stats(&[], "nope");
        assert_eq!(unknown.max_tokens, DEFAULT_MAX_CONTEXT_TOKENS);
        assert_eq!(unknown.total_tokens, 0.0);
        assert_eq!(unknown.message_count, 0);
    }

    #[test]
    fn usage_summary_matches_the_footer_format() {
        let with_price = message(
            "gpt-6-luna",
            json!({"promptTokens": 1200, "completionTokens": 300, "totalTokens": 1500}),
        );
        assert_eq!(
            format_usage_summary(&with_price).as_deref(),
            Some(">1,200tk · 300tk · $0.0003")
        );

        let without_price = message(
            "unknown-model",
            json!({"promptTokens": 10, "completionTokens": 5, "totalTokens": 15}),
        );
        assert_eq!(
            format_usage_summary(&without_price).as_deref(),
            Some(">10tk · 5tk · 15tk")
        );

        let no_usage: ChatMessage = serde_json::from_value(json!({
            "id": "m2", "role": "assistant", "content": "", "createdAt": 0
        }))
        .unwrap();
        assert_eq!(format_usage_summary(&no_usage), None);

        assert_eq!(format_token_count(0.0), "0");
        assert_eq!(format_token_count(999.6), "1,000");
        assert_eq!(format_token_count(1_234_567.0), "1,234,567");
        assert_eq!(format_currency(0.0), "$0.0000");
        assert_eq!(format_currency(0.00005), "$0.0001");
        assert_eq!(format_currency(1234.5), "$1,234.5000");
        assert_eq!(format_currency(-0.25), "-$0.2500");
    }

    #[test]
    fn go_usage_meters_parse() {
        let go = parse_go_usage_response(Some(&json!({
            "usage": {
                "rolling": {"status": "ok", "percent": 12.5, "resetsAt": "2026-11-10T12:00:00Z"},
                "weekly": {"status": "ok", "percent": 40, "resetsAt": "2026-11-14T00:00:00Z"},
                "monthly": {"status": "ok", "percent": 75, "resetsAt": "2026-12-01T00:00:00Z"}
            }
        })))
        .unwrap();
        assert_eq!(go.meters.five_hour.as_ref().unwrap().percent, 12.5);
        assert_eq!(go.meters.week.as_ref().unwrap().percent, 40.0);
        assert_eq!(go.meters.month.as_ref().unwrap().percent, 75.0);
        assert_eq!(
            go.meters.month.as_ref().unwrap().resets_at,
            Some(1_796_083_200_000)
        );
        assert_eq!(go.product, None);

        // Clamped percent, `limited` flag and an alternative field name.
        let clamped = parse_go_usage_response(Some(&json!({
            "rolling": {"usagePercent": 150, "resetAt": 1_800_000_000}
        })))
        .unwrap();
        let meter = clamped.meters.five_hour.unwrap();
        assert_eq!(meter.percent, 100.0);
        assert_eq!(meter.limited, Some(true));
        assert_eq!(meter.resets_at, Some(1_800_000_000_000));

        assert_eq!(parse_go_usage_response(None), None);
        assert_eq!(parse_go_usage_response(Some(&json!({}))), None);
        assert_eq!(
            parse_go_usage_response(Some(&json!({"usage": {"other": 1}}))),
            None
        );
    }

    #[test]
    fn go_status_micro_cents_and_merge() {
        let status = parse_go_status_response(Some(&json!({
            "product": "go",
            "access": {
                "endsAt": "2026-12-01T00:00:00Z",
                "meters": {
                    "fiveHour": {"usedMicroCents": "500000000", "limitMicroCents": "2000000000",
                                 "resetsAt": "2026-11-10T12:00:00Z"},
                    "month": {"usedMicroCents": "3000000000", "limitMicroCents": "6000000000"}
                }
            }
        })))
        .unwrap();
        assert_eq!(status.product.as_deref(), Some("Go"));
        let five = status.meters.five_hour.as_ref().unwrap();
        assert_eq!(five.percent, 25.0);
        assert_eq!(five.used_usd, Some(5.0));
        assert_eq!(five.limit_usd, Some(20.0));
        assert_eq!(five.limited, Some(false));
        assert_eq!(status.meters.month.as_ref().unwrap().percent, 50.0);
        assert_eq!(
            status.meters.month.as_ref().unwrap().resets_at,
            Some(1_796_083_200_000)
        );
        assert_eq!(status.access_ends_at, Some(1_796_083_200_000));
        assert_eq!(status.cancel_at_period_end, None);
        assert_eq!(status.use_balance, None);

        let usage = parse_go_usage_response(Some(&json!({
            "usage": {"rolling": {"percent": 26, "resetsAt": "2026-11-10T13:00:00Z"}}
        })));
        let merged = merge_go_usage(Some(&status), usage.as_ref()).unwrap();
        let five = merged.meters.five_hour.as_ref().unwrap();
        assert_eq!(five.percent, 26.0);
        assert_eq!(five.used_usd, Some(5.0));
        assert_eq!(five.limit_usd, Some(20.0));
        assert_eq!(five.resets_at, Some(1_794_315_600_000));
        assert_eq!(merged.product.as_deref(), Some("Go"));

        // Status-only and usage-only merges keep what they have.
        let usage_only = merge_go_usage(None, usage.as_ref()).unwrap();
        assert_eq!(usage_only.product, None);
        assert_eq!(usage_only.meters.five_hour.unwrap().used_usd, None);
        assert_eq!(merge_go_usage(None, None), None);

        // A product name alone is enough to count as data.
        let product_only = parse_go_status_response(Some(&json!({"plan": "go-plus"}))).unwrap();
        assert_eq!(product_only.product.as_deref(), Some("Go Plus"));
        assert_eq!(
            parse_go_status_response(Some(
                &json!({"product": "go", "cancel_at_period_end": true})
            ))
            .unwrap()
            .cancel_at_period_end,
            Some(true)
        );
        assert_eq!(parse_go_status_response(Some(&json!({}))), None);
        assert_eq!(parse_go_status_response(None), None);
    }

    #[test]
    fn console_usage_parsers_are_defensive() {
        let summary = parse_usage_summary(Some(&json!({
            "totalCostMicroCents": "1517249626",
            "totalRequests": "7591",
            "totalInputTokens": "28079397",
            "totalOutputTokens": "6432151",
            "totalCacheReadTokens": "1390845838",
            "services": []
        })))
        .unwrap();
        assert!((summary.total_cost.unwrap() - 15.17249626).abs() < 1e-9);
        assert_eq!(summary.total_requests, Some(7591.0));
        assert_eq!(summary.total_cached_input_tokens, Some(1_390_845_838.0));
        assert_eq!(summary.services, None);

        let with_services = parse_usage_summary(Some(&json!({
            "data": {
                "summary": {
                    "cost": 1.5,
                    "services": [
                        {"lineItem": "Chat", "amount": 1.25, "requests": 3},
                        {"label": "OCR", "totalCostMicroCents": "50000000"}
                    ]
                }
            }
        })))
        .unwrap();
        assert_eq!(with_services.total_cost, Some(1.5));
        let services = with_services.services.unwrap();
        assert_eq!(services.len(), 2);
        assert_eq!(services[0].label, "Chat");
        assert_eq!(services[0].amount, 1.25);
        assert_eq!(services[0].quantity, Some(3.0));
        assert!((services[1].amount - 0.5).abs() < 1e-9);
        assert_eq!(with_services.total_input_tokens, None);

        assert_eq!(parse_usage_summary(Some(&json!({}))), None);
        assert_eq!(parse_usage_summary(None), None);

        let daily = parse_cost_by_day_response(Some(&json!([
            {"date": "2026-11-08", "totalCostMicroCents": "50000000", "totalRequests": "12"},
            {"date": "2026-11-09", "totalCostMicroCents": "25000000", "totalRequests": "3"}
        ])));
        assert_eq!(daily.len(), 2);
        assert!((daily[0].amount - 0.5).abs() < 1e-9);
        assert!((daily[1].amount - 0.25).abs() < 1e-9);
        assert_eq!(daily[0].end_time - daily[0].start_time, DAY_SECONDS);
        assert!(daily[0].start_time < daily[1].start_time);

        let models = parse_models_response(Some(&json!({
            "items": [{
                "model": "deepseek-v4.1-flash",
                "provider": "opencode-go",
                "totalRequests": "10",
                "totalInputTokens": "2000",
                "totalCacheReadTokens": "500",
                "totalOutputTokens": "300",
                "totalCostMicroCents": "40000000"
            }]
        })));
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].model, "deepseek-v4.1-flash");
        assert_eq!(models[0].requests, 10.0);
        assert_eq!(models[0].input_tokens, 2000.0);
        assert_eq!(models[0].cached_input_tokens, 500.0);
        assert_eq!(models[0].output_tokens, 300.0);
        assert!((models[0].estimated_cost.unwrap() - 0.4).abs() < 1e-9);

        assert!(parse_cost_by_day_response(Some(&json!({"data": "nope"}))).is_empty());
        assert!(parse_models_response(None).is_empty());
    }

    #[test]
    fn opencode_spend_prefers_summary_totals() {
        let metrics = build_opencode_spend(&BuildOpenCodeSpendInput {
            range_days: 30,
            start_time: 1,
            end_time: 2,
            now: Some(3),
            summary: Some(ParsedUsageSummary {
                total_cost: Some(12.5),
                total_requests: Some(20.0),
                total_input_tokens: Some(100.0),
                total_output_tokens: Some(50.0),
                ..ParsedUsageSummary::default()
            }),
            daily: vec![UsageCostPoint {
                start_time: 10,
                end_time: 20,
                amount: 5.0,
            }],
            models: vec![UsageModelBreakdown {
                model: "glm-5.3".to_string(),
                requests: 4.0,
                input_tokens: 1000.0,
                cached_input_tokens: 0.0,
                output_tokens: 200.0,
                estimated_cost: Some(1.0),
                allowance: None,
            }],
            services: Vec::new(),
        });
        assert_eq!(metrics.total_cost, 12.5);
        assert_eq!(metrics.total_requests, 20.0);
        assert_eq!(metrics.total_input_tokens, 100.0);
        assert_eq!(metrics.by_model.len(), 1);
        assert_eq!(metrics.fetched_at, 3);
        assert_eq!(metrics.currency, "usd");

        let fallback = build_opencode_spend(&BuildOpenCodeSpendInput {
            range_days: 7,
            start_time: 1,
            end_time: 2,
            daily: vec![UsageCostPoint {
                start_time: 10,
                end_time: 20,
                amount: 3.5,
            }],
            ..BuildOpenCodeSpendInput::default()
        });
        assert_eq!(fallback.total_cost, 3.5);
        assert_eq!(fallback.daily.len(), 7);
        let summed: f64 = fallback.daily.iter().map(|point| point.amount).sum();
        assert!((summed - 3.5).abs() < 1e-9);

        // No daily detail at all: a single point spanning the whole range.
        let empty = build_opencode_spend(&BuildOpenCodeSpendInput {
            range_days: 7,
            start_time: 100,
            end_time: 200,
            ..BuildOpenCodeSpendInput::default()
        });
        assert_eq!(empty.daily.len(), 1);
        assert_eq!(empty.daily[0].start_time, 100);
        assert_eq!(empty.total_cost, 0.0);
    }

    #[test]
    fn local_metrics_aggregate_requests_tokens_cost_and_allowance() {
        let now = 1_800_000_000_000;
        let metrics = build_local_usage_metrics(
            &[
                entry(
                    "a",
                    json!({"timestamp": now, "cost": 0.01, "allowance": 0.02}),
                ),
                entry(
                    "b",
                    json!({
                        "timestamp": now,
                        "model": "deepseek-v4.1-flash",
                        "promptTokens": 200,
                        "completionTokens": 100,
                        "cost": 0.03,
                        "allowance": 0.04
                    }),
                ),
            ],
            30,
            now,
            None,
        );
        assert_eq!(metrics.total_requests, 2.0);
        assert_eq!(metrics.total_input_tokens, 300.0);
        assert_eq!(metrics.total_output_tokens, 150.0);
        assert!((metrics.total_cost - 0.04).abs() < 1e-9);
        assert!((metrics.allowance.unwrap() - 0.06).abs() < 1e-9);
        assert_eq!(metrics.by_model.len(), 2);
        assert_eq!(metrics.daily.len(), 30);
        assert_eq!(metrics.fetched_at, now);
        assert!((metrics.daily.iter().map(|point| point.amount).sum::<f64>() - 0.04).abs() < 1e-9);
        assert_eq!(metrics.by_service[0].label, "Chat");
        assert_eq!(metrics.by_service[0].quantity, Some(2.0));
    }

    #[test]
    fn local_metrics_filter_by_range_and_provider() {
        let now = 1_800_000_000_000;
        let old = now - 40 * 24 * 60 * 60 * 1000;
        let entries = vec![
            entry("old", json!({"timestamp": old})),
            entry("new", json!({"timestamp": now})),
            entry("openai", json!({"timestamp": now, "provider": "openai"})),
        ];
        assert_eq!(
            build_local_usage_metrics(&entries, 7, now, None).total_requests,
            2.0
        );
        let opencode = build_local_usage_metrics(&entries, 30, now, Some("opencode"));
        assert_eq!(opencode.total_requests, 1.0);
        assert_eq!(opencode.by_model.len(), 1);
        assert_eq!(opencode.by_model[0].model, "gpt-6-luna");
        assert_eq!(
            build_local_usage_metrics(&entries, 90, now, Some("opencode")).total_requests,
            2.0
        );
        assert_eq!(
            build_local_usage_metrics(&entries, 30, now, Some("openai")).total_requests,
            1.0
        );
    }

    #[test]
    fn local_metrics_group_by_feature_and_sort_by_cost() {
        let now = 1_800_000_000_000;
        let metrics = build_local_usage_metrics(
            &[
                entry(
                    "chat",
                    json!({"timestamp": now, "kind": "chat", "cost": 1.0}),
                ),
                entry(
                    "note",
                    json!({"timestamp": now, "kind": "note", "cost": 3.0}),
                ),
                entry(
                    "recap",
                    json!({"timestamp": now, "kind": "recap", "cost": 2.0}),
                ),
                entry("ocr", json!({"timestamp": now, "kind": "ocr"})),
            ],
            30,
            now,
            None,
        );
        let labels: Vec<&str> = metrics
            .by_service
            .iter()
            .map(|service| service.label.as_str())
            .collect();
        assert_eq!(labels, vec!["Notes", "Meeting recaps", "Chat", "OCR"]);
        assert_eq!(metrics.by_model[0].requests, 4.0);
        // Cost falls back to listCost when `cost` is absent.
        let listed = build_local_usage_metrics(
            &[entry("l", json!({"timestamp": now, "listCost": 0.5}))],
            30,
            now,
            None,
        );
        assert_eq!(listed.total_cost, 0.5);
    }

    #[test]
    fn admin_metrics_build_daily_services_and_models() {
        let costs = parse_organization_costs_response(Some(&json!({
            "data": [
                {"start_time": 200, "end_time": 300, "results": [
                    {"amount": {"value": 1.5, "currency": "usd"}, "line_item": "Chat", "quantity": 4},
                    {"amount": {"value": 0.5, "currency": "usd"}, "line_item": "  ", "quantity": 0}
                ]},
                {"start_time": 100, "end_time": 200, "results": [
                    {"amount": {"value": 2.0}, "line_item": "Chat", "quantity": 1}
                ]}
            ]
        })));
        let usage = parse_organization_usage_response(Some(&json!({
            "data": [
                {"start_time": 100, "end_time": 200, "results": [
                    {"input_tokens": 1_000_000, "output_tokens": 0, "num_model_requests": 1,
                     "model": "gpt-6-luna"},
                    {"input_tokens": 500_000, "input_cached_tokens": 400_000, "output_tokens": 100_000,
                     "num_model_requests": 2, "model": "gpt-6.1-sol-2026-01-01"}
                ]}
            ]
        })));
        assert_eq!(costs.len(), 2);
        assert_eq!(usage.len(), 1);

        let metrics = build_usage_metrics(&BuildUsageMetricsInput {
            range_days: 30,
            start_time: 100,
            end_time: 300,
            cost_buckets: costs,
            usage_buckets: usage,
            now: Some(42),
        });
        assert_eq!(metrics.daily.len(), 2);
        assert_eq!(metrics.daily[0].start_time, 100);
        assert!((metrics.total_cost - 4.0).abs() < 1e-9);
        assert_eq!(metrics.currency, "usd");
        assert_eq!(metrics.total_requests, 3.0);
        assert_eq!(metrics.total_input_tokens, 1_500_000.0);
        assert_eq!(metrics.total_output_tokens, 100_000.0);
        assert_eq!(metrics.by_service.len(), 2);
        assert_eq!(metrics.by_service[0].label, "Chat");
        assert_eq!(metrics.by_service[0].quantity, Some(5.0));
        assert_eq!(metrics.by_service[1].label, "Other");
        assert_eq!(metrics.by_service[1].quantity, None);
        assert_eq!(metrics.fetched_at, 42);

        // gpt-6.1-sol: 100k uncached @2 + 400k cached @0.1 + 100k output @10.
        let sol = metrics
            .by_model
            .iter()
            .find(|model| model.model.starts_with("gpt-6.1-sol"))
            .unwrap();
        let expected = (100_000.0 * 2.0 + 400_000.0 * 0.1 + 100_000.0 * 10.0) / 1_000_000.0;
        assert!((sol.estimated_cost.unwrap() - expected).abs() < 1e-12);
        let unknown = UsageModelBreakdown {
            model: "unknown".to_string(),
            estimated_cost: None,
            ..sol.clone()
        };
        assert_eq!(unknown.estimated_cost, None);

        assert!(parse_organization_costs_response(None).is_empty());
        assert!(parse_organization_usage_response(Some(&json!({"data": 1}))).is_empty());
    }

    #[test]
    fn ledger_append_trims_and_prunes() {
        let now = 1_800_000_000_000;
        let mut entries: Vec<AiUsageEntry> = (0..MAX_LEDGER_ENTRIES)
            .map(|index| entry(&format!("e{index}"), json!({"timestamp": now})))
            .collect();
        assert_eq!(entries.len(), MAX_LEDGER_ENTRIES);
        append_entry(&mut entries, entry("fresh", json!({"timestamp": now})), now);
        assert_eq!(entries.len(), MAX_LEDGER_ENTRIES);
        assert_eq!(entries.last().unwrap().id, "fresh");
        assert_eq!(entries.first().unwrap().id, "e1");

        let mut small = vec![
            entry("stale", json!({"timestamp": now - LEDGER_MAX_AGE_MS - 1})),
            entry("keep", json!({"timestamp": now})),
        ];
        append_entry(&mut small, entry("new", json!({"timestamp": now})), now);
        assert_eq!(small.len(), 2);
        assert_eq!(small[0].id, "keep");
        assert_eq!(small[1].id, "new");

        assert_eq!(
            trim_ledger(vec![entry("stale", json!({"timestamp": 0}))], now).len(),
            0
        );
        assert_eq!(recent_entries(&small, now).len(), 2);
        assert_eq!(recent_entries(&small, now).len(), 2);
        assert_eq!(
            recent_entries(
                &[entry(
                    "old",
                    json!({"timestamp": now - LEDGER_MAX_AGE_MS - 5})
                )],
                now
            )
            .len(),
            0
        );
    }

    #[test]
    fn ledger_entries_come_from_chat_usage() {
        let usage = ChatUsage {
            prompt_tokens: Some(120.0),
            cached_prompt_tokens: Some(20.0),
            cache_write_prompt_tokens: None,
            completion_tokens: Some(30.0),
            reasoning_tokens: Some(5.0),
            total_tokens: Some(150.0),
            cost: Some(0.01),
            list_cost: None,
            allowance: None,
            billing_source: Some("go".to_string()),
        };
        let entry = usage_entry_from_chat(
            "id-1",
            "opencode",
            "gpt-6-luna",
            AiUsageKind::Chat,
            &usage,
            7,
        );
        assert_eq!(entry.id, "id-1");
        assert_eq!(entry.prompt_tokens, 120.0);
        assert_eq!(entry.cached_prompt_tokens, Some(20.0));
        assert_eq!(entry.completion_tokens, 30.0);
        assert_eq!(entry.total_tokens, Some(150.0));
        assert_eq!(entry.billing_source.as_deref(), Some("go"));
        assert_eq!(entry.billable_cost(), 0.01);
        assert_eq!(entry.provider_id(), "opencode");

        let sparse = usage_entry_from_chat(
            "id-2",
            "openai",
            "gpt-6.1-sol",
            AiUsageKind::Ocr,
            &ChatUsage::default(),
            8,
        );
        assert_eq!(sparse.prompt_tokens, 0.0);
        assert_eq!(sparse.completion_tokens, 0.0);
        assert_eq!(sparse.billable_cost(), 0.0);
        assert_eq!(AiUsageKind::Ocr.service_label(), "OCR");
        assert_eq!(AiUsageKind::parse(Some("recap")), AiUsageKind::Recap);
        assert_eq!(AiUsageKind::parse(None), AiUsageKind::Chat);
    }

    #[test]
    fn ledger_totals_reuse_the_local_aggregation() {
        let now = 1_800_000_000_000;
        let entries = vec![
            entry(
                "a",
                json!({"timestamp": now, "cost": 0.5, "model": "glm-5.3"}),
            ),
            entry(
                "b",
                json!({"timestamp": now, "cost": 1.5, "model": "gpt-6-luna"}),
            ),
        ];
        let daily = ledger_daily_totals(&entries, 7, now);
        assert_eq!(daily.len(), 7);
        assert!((daily[6].amount - 2.0).abs() < 1e-9);
        let models = ledger_model_totals(&entries);
        assert_eq!(models[0].model, "gpt-6-luna");
        assert!((models[0].estimated_cost.unwrap() - 1.5).abs() < 1e-9);
        assert_eq!(models[1].model, "glm-5.3");
        assert_eq!(models.len(), 2);
    }

    #[test]
    fn serialization_is_camel_case_and_omits_none() {
        let entry = entry("id", json!({}));
        let value = serde_json::to_value(&entry).unwrap();
        assert!(value.get("promptTokens").is_some());
        assert!(value.get("cacheWritePromptTokens").is_none());
        assert!(value.get("cachedPromptTokens").is_none());
        assert_eq!(value["kind"], "chat");

        let metrics = build_local_usage_metrics(&[], 7, 1_800_000_000_000, None);
        let value = serde_json::to_value(&metrics).unwrap();
        assert!(value.get("rangeDays").is_some());
        assert!(value.get("allowance").is_none());
        assert!(value.get("totalCachedInputTokens").is_none());
        assert_eq!(value["currency"], "usd");
        assert_eq!(value["daily"].as_array().unwrap().len(), 7);

        assert_eq!(
            UsageErrorCode::AdminKeyMissing.as_str(),
            "ADMIN_KEY_MISSING"
        );
        assert_eq!(OpenCodeUsageErrorCode::Network.as_str(), "NETWORK");
        assert_eq!(
            model_option("gpt-6-luna").map(|option| option.id.as_str()),
            Some("gpt-6-luna")
        );
        assert!(model_option("nope").is_none());
    }
}
