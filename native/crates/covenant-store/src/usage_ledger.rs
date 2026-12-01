//! Local AI usage ledger (`ai-usage.json`).
//!
//! Chat, note, recap and OCR calls append an [`AiUsageEntry`]. Entries are kept
//! in memory, pruned to **10 000** rows / **90 days**, and persisted on an
//! explicit [`UsageLedger::flush`] (the app calls it on quit), matching the
//! 2-second debounce of `usageLedger.ts` without owning a timer.
//!
//! Aggregations feed the Settings charts: day buckets, per-model, per-provider
//! and per-kind summaries, plus the local [`UsageMetrics`] shape used by the
//! OpenAI usage page.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use covenant_core::chat::ChatUsage;
use covenant_core::models::ChatProviderId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::json::{now_ms, read_value, write_json, StoreError};
use crate::paths::DataPaths;

/// Maximum number of ledger rows retained.
pub const MAX_USAGE_ENTRIES: usize = 10_000;
/// Retention window in milliseconds (90 days).
pub const MAX_USAGE_AGE_MS: i64 = 90 * 24 * 60 * 60 * 1000;
/// Ranges offered by the Settings usage charts.
pub const USAGE_RANGE_OPTIONS: [u32; 3] = [7, 30, 90];
/// Range used when the requested one is not offered.
pub const DEFAULT_USAGE_RANGE_DAYS: u32 = 30;

const DAY_SECONDS: i64 = 24 * 60 * 60;

/// Kind of AI call that produced a ledger entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiUsageKind {
    /// Command-bar chat.
    #[default]
    Chat,
    /// Meeting/note transcription.
    Note,
    /// Meeting recap.
    Recap,
    /// Image OCR.
    Ocr,
}

impl AiUsageKind {
    /// Every kind, in ledger order.
    pub const ALL: [AiUsageKind; 4] = [
        AiUsageKind::Chat,
        AiUsageKind::Note,
        AiUsageKind::Recap,
        AiUsageKind::Ocr,
    ];

    /// Persisted id (`chat` / `note` / `recap` / `ocr`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Note => "note",
            Self::Recap => "recap",
            Self::Ocr => "ocr",
        }
    }

    /// Parses a persisted id; unknown values become [`AiUsageKind::Chat`].
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("note") => Self::Note,
            Some("recap") => Self::Recap,
            Some("ocr") => Self::Ocr,
            _ => Self::Chat,
        }
    }

    /// Chart label used by the local usage breakdown.
    pub fn service_label(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Note => "Notes",
            Self::Recap => "Meeting recaps",
            Self::Ocr => "OCR",
        }
    }
}

/// One persisted AI call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiUsageEntry {
    /// Stable entry id (UUID v4).
    pub id: String,
    /// Call timestamp in epoch milliseconds.
    pub timestamp: i64,
    /// Gateway that served the call.
    pub provider: ChatProviderId,
    /// Model id.
    pub model: String,
    /// Call kind.
    pub kind: AiUsageKind,
    /// Input tokens.
    pub prompt_tokens: i64,
    /// Cache-read input tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_prompt_tokens: Option<i64>,
    /// Cache-write input tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_prompt_tokens: Option<i64>,
    /// Output tokens.
    pub completion_tokens: i64,
    /// Reasoning tokens (subset of output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<i64>,
    /// Total tokens reported by the provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<i64>,
    /// Actual billed cost in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    /// Estimated list cost in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_cost: Option<f64>,
    /// Subscription allowance consumed, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowance: Option<f64>,
    /// Billing source reported by the gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing_source: Option<String>,
}

/// Input for [`UsageLedger::record`].
#[derive(Debug, Clone, PartialEq)]
pub struct RecordUsageInput {
    /// Gateway that served the call.
    pub provider: ChatProviderId,
    /// Model id.
    pub model: String,
    /// Call kind.
    pub kind: AiUsageKind,
    /// Raw chat usage counters.
    pub usage: ChatUsage,
    /// Timestamp override; defaults to now.
    pub timestamp: Option<i64>,
}

impl RecordUsageInput {
    /// Creates a record input with the current timestamp.
    pub fn new(
        provider: ChatProviderId,
        model: impl Into<String>,
        kind: AiUsageKind,
        usage: ChatUsage,
    ) -> Self {
        Self {
            provider,
            model: model.into(),
            kind,
            usage,
            timestamp: None,
        }
    }
}

/// `ai-usage.json` document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageStoreDoc {
    /// Append-only entries (oldest first).
    pub ai_usage_entries: Vec<AiUsageEntry>,
}

/// One day bucket for the local usage chart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDayPoint {
    /// `YYYY-MM-DD` (UTC).
    pub day: String,
    /// Bucket start in Unix seconds.
    pub start_time: i64,
    /// Bucket end in Unix seconds.
    pub end_time: i64,
    /// Number of calls in the bucket.
    pub requests: usize,
    /// Input tokens in the bucket.
    pub prompt_tokens: i64,
    /// Output tokens in the bucket.
    pub completion_tokens: i64,
    /// Cost in USD (`cost` or `listCost`).
    pub cost: f64,
}

/// Grouped totals for provider/kind/model charts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageGroup {
    /// Group key (`openai`, `chat`, model id, …).
    pub key: String,
    /// Number of calls.
    pub requests: usize,
    /// Input tokens.
    pub prompt_tokens: i64,
    /// Cache-read input tokens.
    pub cached_prompt_tokens: i64,
    /// Output tokens.
    pub completion_tokens: i64,
    /// Cost in USD.
    pub cost: f64,
    /// Allowance consumed.
    pub allowance: f64,
}

/// Service (kind) breakdown, matching `UsageServiceBreakdown`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageServiceBreakdown {
    /// Human label (`Chat`, `Notes`, `Meeting recaps`, `OCR`).
    pub label: String,
    /// Cost in USD.
    pub amount: f64,
    /// Number of calls.
    pub quantity: usize,
}

/// Model breakdown, matching `UsageModelBreakdown`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageModelBreakdown {
    /// Model id.
    pub model: String,
    /// Number of calls.
    pub requests: usize,
    /// Input tokens.
    pub input_tokens: i64,
    /// Cache-read input tokens.
    pub cached_input_tokens: i64,
    /// Output tokens.
    pub output_tokens: i64,
    /// Cost in USD.
    pub estimated_cost: f64,
    /// Allowance consumed.
    pub allowance: f64,
}

/// Local metrics for the Settings usage page (`buildLocalUsageMetrics`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageMetrics {
    /// Requested range (7 / 30 / 90 days).
    pub range_days: u32,
    /// Inclusive start of the range in Unix seconds.
    pub start_time: i64,
    /// Exclusive end of the range in Unix seconds.
    pub end_time: i64,
    /// Aggregation timestamp in epoch milliseconds.
    pub fetched_at: i64,
    /// Currency (always `usd` locally).
    pub currency: String,
    /// Total cost.
    pub total_cost: f64,
    /// Total calls.
    pub total_requests: usize,
    /// Total input tokens.
    pub total_input_tokens: i64,
    /// Total output tokens.
    pub total_output_tokens: i64,
    /// One bucket per day, oldest first.
    pub daily: Vec<UsageDayPoint>,
    /// Cost by kind, highest first.
    pub by_service: Vec<UsageServiceBreakdown>,
    /// Cost by model, highest first.
    pub by_model: Vec<UsageModelBreakdown>,
    /// Allowance consumed, when any entry reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowance: Option<f64>,
}

/// Normalizes the chart range to one of [`USAGE_RANGE_OPTIONS`].
pub fn normalize_usage_range_days(value: u32) -> u32 {
    if USAGE_RANGE_OPTIONS.contains(&value) {
        value
    } else {
        DEFAULT_USAGE_RANGE_DAYS
    }
}

/// Leniently normalizes one persisted ledger entry.
pub fn normalize_usage_entry(raw: &Value) -> Option<AiUsageEntry> {
    let object = raw.as_object()?;
    let id = object.get("id").and_then(Value::as_str)?.trim();
    if id.is_empty() {
        return None;
    }
    let timestamp = finite_i64(object.get("timestamp"))?;
    let model = object
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let billing_source = object
        .get("billingSource")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.is_empty());

    Some(AiUsageEntry {
        id: id.to_string(),
        timestamp,
        provider: ChatProviderId::normalize(object.get("provider").and_then(Value::as_str)),
        model,
        kind: AiUsageKind::parse(object.get("kind").and_then(Value::as_str)),
        prompt_tokens: token_value(object.get("promptTokens")),
        cached_prompt_tokens: optional_tokens(object.get("cachedPromptTokens")),
        cache_write_prompt_tokens: optional_tokens(object.get("cacheWritePromptTokens")),
        completion_tokens: token_value(object.get("completionTokens")),
        reasoning_tokens: optional_tokens(object.get("reasoningTokens")),
        total_tokens: optional_tokens(object.get("totalTokens")),
        cost: finite_f64(object.get("cost")),
        list_cost: finite_f64(object.get("listCost")),
        allowance: finite_f64(object.get("allowance")),
        billing_source,
    })
}

fn finite_i64(value: Option<&Value>) -> Option<i64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
        .map(|number| number as i64)
}

fn finite_f64(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

fn token_value(value: Option<&Value>) -> i64 {
    finite_i64(value).unwrap_or(0).max(0)
}

fn optional_tokens(value: Option<&Value>) -> Option<i64> {
    finite_i64(value).filter(|tokens| *tokens >= 0)
}

fn from_chat_usage(value: Option<f64>) -> Option<i64> {
    value
        .filter(|number| number.is_finite())
        .map(|number| number.max(0.0).round() as i64)
}

fn chat_tokens(value: Option<f64>) -> i64 {
    from_chat_usage(value).unwrap_or(0)
}

/// Buffered, append-only local usage ledger.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageLedger {
    path: PathBuf,
    entries: Vec<AiUsageEntry>,
    dirty: bool,
}

impl UsageLedger {
    /// Opens `path`, normalizing the file and pruning stale entries.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, StoreError> {
        Self::open_at(path, now_ms())
    }

    /// Opens `path` with an injected clock (deterministic tests).
    pub fn open_at(path: impl Into<PathBuf>, now_ms: i64) -> Result<Self, StoreError> {
        let path = path.into();
        let entries = load_entries(&path)?;
        let mut ledger = Self {
            path,
            entries,
            dirty: false,
        };
        let removed = ledger.prune(now_ms);
        ledger.dirty = removed > 0;
        Ok(ledger)
    }

    /// Opens the standard `ai-usage.json` under `paths`.
    pub fn from_paths(paths: &DataPaths) -> Result<Self, StoreError> {
        Self::open(paths.usage_file())
    }

    /// The `ai-usage.json` path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Entries currently in memory (oldest first).
    pub fn entries(&self) -> &[AiUsageEntry] {
        &self.entries
    }

    /// Whether a [`Self::flush`] would write anything.
    pub fn pending(&self) -> bool {
        self.dirty
    }

    /// Records one call. The entry is visible immediately but persisted on the
    /// next [`Self::flush`].
    pub fn record(&mut self, input: RecordUsageInput) -> AiUsageEntry {
        self.record_at(input, now_ms())
    }

    /// Records one call with an injected prune clock.
    pub fn record_at(&mut self, input: RecordUsageInput, now_ms: i64) -> AiUsageEntry {
        let usage = &input.usage;
        let entry = AiUsageEntry {
            id: Uuid::new_v4().to_string(),
            timestamp: input.timestamp.unwrap_or(now_ms),
            provider: input.provider,
            model: input.model,
            kind: input.kind,
            prompt_tokens: chat_tokens(usage.prompt_tokens),
            cached_prompt_tokens: from_chat_usage(usage.cached_prompt_tokens),
            cache_write_prompt_tokens: from_chat_usage(usage.cache_write_prompt_tokens),
            completion_tokens: chat_tokens(usage.completion_tokens),
            reasoning_tokens: from_chat_usage(usage.reasoning_tokens),
            total_tokens: from_chat_usage(usage.total_tokens),
            cost: usage.cost.filter(|value| value.is_finite()),
            list_cost: usage.list_cost.filter(|value| value.is_finite()),
            allowance: usage.allowance.filter(|value| value.is_finite()),
            billing_source: usage
                .billing_source
                .clone()
                .filter(|value| !value.is_empty()),
        };
        self.entries.push(entry.clone());
        self.prune(now_ms);
        self.dirty = true;
        entry
    }

    /// Seeds an empty ledger from the legacy `preprompts.aiUsageEntries` key
    /// and persists immediately. Returns whether it wrote anything.
    pub fn seed_from_legacy(
        &mut self,
        legacy: &[AiUsageEntry],
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        if legacy.is_empty() || !self.entries.is_empty() {
            return Ok(false);
        }
        self.entries = legacy.to_vec();
        self.prune(now_ms);
        self.dirty = true;
        self.flush()?;
        Ok(true)
    }

    /// Drops entries older than 90 days and keeps the newest 10 000 rows.
    /// Returns how many entries were removed.
    pub fn prune(&mut self, now_ms: i64) -> usize {
        let before = self.entries.len();
        let cutoff = now_ms.saturating_sub(MAX_USAGE_AGE_MS);
        self.entries.retain(|entry| entry.timestamp >= cutoff);
        if self.entries.len() > MAX_USAGE_ENTRIES {
            let excess = self.entries.len() - MAX_USAGE_ENTRIES;
            for _ in self.entries.drain(..excess) {}
        }
        let removed = before - self.entries.len();
        if removed > 0 {
            self.dirty = true;
        }
        removed
    }

    /// Persists pending entries as pretty JSON. Returns whether a write
    /// happened; a clean ledger is a no-op.
    pub fn flush(&mut self) -> Result<bool, StoreError> {
        if !self.dirty {
            return Ok(false);
        }
        write_json(
            &self.path,
            &UsageStoreDoc {
                ai_usage_entries: self.entries.clone(),
            },
        )?;
        self.dirty = false;
        Ok(true)
    }

    /// Reloads the file from disk, discarding pending in-memory changes.
    pub fn reload(&mut self, now_ms: i64) -> Result<(), StoreError> {
        *self = Self::open_at(self.path.clone(), now_ms)?;
        Ok(())
    }

    /// Entries within the retention window at `now_ms`.
    pub fn recent(&self, now_ms: i64) -> Vec<AiUsageEntry> {
        let cutoff = now_ms.saturating_sub(MAX_USAGE_AGE_MS);
        self.entries
            .iter()
            .filter(|entry| entry.timestamp >= cutoff)
            .cloned()
            .collect()
    }

    /// Entries within the chart window and optional provider filter.
    pub fn window(
        &self,
        range_days: u32,
        now_ms: i64,
        provider: Option<ChatProviderId>,
    ) -> Vec<&AiUsageEntry> {
        let range_days = normalize_usage_range_days(range_days);
        let (start, _) = range_window(range_days, now_ms);
        self.entries
            .iter()
            .filter(|entry| entry.timestamp.div_euclid(1000) >= start)
            .filter(|entry| provider.is_none_or(|provider| entry.provider == provider))
            .collect()
    }

    /// Builds the local usage metrics used by the Settings page.
    pub fn aggregate(
        &self,
        range_days: u32,
        now_ms: i64,
        provider: Option<ChatProviderId>,
    ) -> UsageMetrics {
        let range_days = normalize_usage_range_days(range_days);
        let (start_time, end_time) = range_window(range_days, now_ms);
        let entries = self.window(range_days, now_ms, provider);

        let mut daily: Vec<UsageDayPoint> = (0..range_days)
            .map(|index| {
                let start = start_time + index as i64 * DAY_SECONDS;
                UsageDayPoint {
                    day: day_label(start),
                    start_time: start,
                    end_time: start + DAY_SECONDS,
                    requests: 0,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    cost: 0.0,
                }
            })
            .collect();
        let day_index: HashMap<i64, usize> = daily
            .iter()
            .enumerate()
            .map(|(index, point)| (point.start_time, index))
            .collect();

        let mut total_cost = 0.0;
        let mut total_requests = 0usize;
        let mut total_input_tokens = 0i64;
        let mut total_output_tokens = 0i64;
        let mut total_allowance = 0.0;
        let mut models: HashMap<String, UsageModelBreakdown> = HashMap::new();
        let mut services: HashMap<&'static str, UsageServiceBreakdown> = HashMap::new();

        for entry in entries {
            let cost = entry.cost.or(entry.list_cost).unwrap_or(0.0);
            total_cost += cost;
            total_requests += 1;
            total_input_tokens += entry.prompt_tokens;
            total_output_tokens += entry.completion_tokens;
            total_allowance += entry.allowance.unwrap_or(0.0);

            let bucket_start = utc_day_start_seconds(entry.timestamp);
            if let Some(index) = day_index.get(&bucket_start).copied() {
                let bucket = &mut daily[index];
                bucket.requests += 1;
                bucket.prompt_tokens += entry.prompt_tokens;
                bucket.completion_tokens += entry.completion_tokens;
                bucket.cost += cost;
            }

            let model = models
                .entry(entry.model.clone())
                .or_insert_with(|| UsageModelBreakdown {
                    model: entry.model.clone(),
                    requests: 0,
                    input_tokens: 0,
                    cached_input_tokens: 0,
                    output_tokens: 0,
                    estimated_cost: 0.0,
                    allowance: 0.0,
                });
            model.requests += 1;
            model.input_tokens += entry.prompt_tokens;
            model.cached_input_tokens += entry.cached_prompt_tokens.unwrap_or(0);
            model.output_tokens += entry.completion_tokens;
            model.estimated_cost += cost;
            model.allowance += entry.allowance.unwrap_or(0.0);

            let label = entry.kind.service_label();
            let service = services
                .entry(label)
                .or_insert_with(|| UsageServiceBreakdown {
                    label: label.to_string(),
                    amount: 0.0,
                    quantity: 0,
                });
            service.amount += cost;
            service.quantity += 1;
        }

        let mut by_model: Vec<UsageModelBreakdown> = models.into_values().collect();
        by_model.sort_by(|a, b| {
            b.estimated_cost
                .total_cmp(&a.estimated_cost)
                .then_with(|| b.requests.cmp(&a.requests))
                .then_with(|| a.model.cmp(&b.model))
        });
        let mut by_service: Vec<UsageServiceBreakdown> = services.into_values().collect();
        by_service.sort_by(|a, b| {
            b.amount
                .total_cmp(&a.amount)
                .then_with(|| a.label.cmp(&b.label))
        });

        UsageMetrics {
            range_days,
            start_time,
            end_time,
            fetched_at: now_ms,
            currency: "usd".into(),
            total_cost,
            total_requests,
            total_input_tokens,
            total_output_tokens,
            daily,
            by_service,
            by_model,
            allowance: (total_allowance > 0.0).then_some(total_allowance),
        }
    }

    /// Daily buckets (oldest first) for the chart window.
    pub fn aggregate_by_day(
        &self,
        range_days: u32,
        now_ms: i64,
        provider: Option<ChatProviderId>,
    ) -> Vec<UsageDayPoint> {
        self.aggregate(range_days, now_ms, provider).daily
    }

    /// Per-provider totals for the chart window.
    pub fn aggregate_by_provider(&self, range_days: u32, now_ms: i64) -> Vec<UsageGroup> {
        let entries = self.window(range_days, now_ms, None);
        group_entries(&entries, |entry| entry.provider.as_str().to_string())
    }

    /// Per-kind totals for the chart window.
    pub fn aggregate_by_kind(&self, range_days: u32, now_ms: i64) -> Vec<UsageGroup> {
        let entries = self.window(range_days, now_ms, None);
        group_entries(&entries, |entry| entry.kind.as_str().to_string())
    }

    /// Per-model totals for the chart window.
    pub fn aggregate_by_model(
        &self,
        range_days: u32,
        now_ms: i64,
        provider: Option<ChatProviderId>,
    ) -> Vec<UsageGroup> {
        let entries = self.window(range_days, now_ms, provider);
        group_entries(&entries, |entry| entry.model.clone())
    }
}

fn group_entries(
    entries: &[&AiUsageEntry],
    key_of: impl Fn(&AiUsageEntry) -> String,
) -> Vec<UsageGroup> {
    let mut groups: HashMap<String, UsageGroup> = HashMap::new();
    for entry in entries {
        let entry = *entry;
        let key = key_of(entry);
        let group = groups.entry(key.clone()).or_insert_with(|| UsageGroup {
            key,
            requests: 0,
            prompt_tokens: 0,
            cached_prompt_tokens: 0,
            completion_tokens: 0,
            cost: 0.0,
            allowance: 0.0,
        });
        group.requests += 1;
        group.prompt_tokens += entry.prompt_tokens;
        group.cached_prompt_tokens += entry.cached_prompt_tokens.unwrap_or(0);
        group.completion_tokens += entry.completion_tokens;
        group.cost += entry.cost.or(entry.list_cost).unwrap_or(0.0);
        group.allowance += entry.allowance.unwrap_or(0.0);
    }
    let mut groups: Vec<UsageGroup> = groups.into_values().collect();
    groups.sort_by(|a, b| {
        b.cost
            .total_cmp(&a.cost)
            .then_with(|| b.requests.cmp(&a.requests))
            .then_with(|| a.key.cmp(&b.key))
    });
    groups
}

fn load_entries(path: &Path) -> Result<Vec<AiUsageEntry>, StoreError> {
    let Some(value) = read_value(path)? else {
        return Ok(Vec::new());
    };
    let items = match value {
        Value::Object(mut object) => object
            .remove("aiUsageEntries")
            .and_then(|entries| entries.as_array().cloned())
            .unwrap_or_default(),
        Value::Array(items) => items,
        _ => Vec::new(),
    };
    Ok(items.iter().filter_map(normalize_usage_entry).collect())
}

fn range_window(range_days: u32, now_ms_value: i64) -> (i64, i64) {
    let range_days = range_days.max(1) as i64;
    let end_day = utc_day_start_seconds(now_ms_value);
    let end_time = end_day + DAY_SECONDS;
    let start_time = end_day - (range_days - 1) * DAY_SECONDS;
    (start_time, end_time)
}

/// UTC midnight (in Unix seconds) of the day containing `timestamp_ms`.
fn utc_day_start_seconds(timestamp_ms_value: i64) -> i64 {
    let seconds = timestamp_ms_value.div_euclid(1000);
    seconds.div_euclid(DAY_SECONDS) * DAY_SECONDS
}

fn day_label(timestamp_seconds: i64) -> String {
    DateTime::<Utc>::from_timestamp(timestamp_seconds, 0)
        .map(|date| date.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    const DAY_MS: i64 = 24 * 60 * 60 * 1000;

    fn ledger() -> (TempDir, UsageLedger) {
        let dir = TempDir::new().expect("temp dir");
        let now = 1_780_000_000_000i64;
        let ledger = UsageLedger::open_at(dir.path().join("ai-usage.json"), now).expect("open");
        (dir, ledger)
    }

    fn entry(
        id: &str,
        timestamp: i64,
        provider: ChatProviderId,
        kind: AiUsageKind,
        model: &str,
        prompt: i64,
        completion: i64,
        cost: Option<f64>,
    ) -> AiUsageEntry {
        AiUsageEntry {
            id: id.into(),
            timestamp,
            provider,
            model: model.into(),
            kind,
            prompt_tokens: prompt,
            cached_prompt_tokens: None,
            cache_write_prompt_tokens: None,
            completion_tokens: completion,
            reasoning_tokens: None,
            total_tokens: None,
            cost,
            list_cost: None,
            allowance: None,
            billing_source: None,
        }
    }

    fn usage(prompt: f64, completion: f64, cost: f64) -> ChatUsage {
        ChatUsage {
            prompt_tokens: Some(prompt),
            completion_tokens: Some(completion),
            total_tokens: Some(prompt + completion),
            cost: Some(cost),
            list_cost: Some(cost + 1.0),
            ..Default::default()
        }
    }

    #[test]
    fn records_are_buffered_until_flush() {
        let (_dir, mut ledger) = ledger();
        let entry = ledger.record_at(
            RecordUsageInput {
                timestamp: Some(1_780_000_000_000),
                ..RecordUsageInput::new(
                    ChatProviderId::Openai,
                    "gpt-6-luna",
                    AiUsageKind::Chat,
                    usage(10.0, 20.0, 0.25),
                )
            },
            1_780_000_000_000,
        );
        assert_eq!(entry.prompt_tokens, 10);
        assert_eq!(entry.completion_tokens, 20);
        assert_eq!(entry.cost, Some(0.25));
        assert_eq!(entry.list_cost, Some(1.25));
        assert!(ledger.pending());
        assert!(!ledger.path().exists());

        assert!(ledger.flush().expect("flush"));
        assert!(!ledger.pending());
        assert!(!ledger.flush().expect("second flush"));

        let reloaded =
            UsageLedger::open_at(ledger.path().to_path_buf(), 1_780_000_000_000).expect("reload");
        assert_eq!(reloaded.entries().len(), 1);
        assert_eq!(reloaded.entries()[0].id, entry.id);
    }

    #[test]
    fn prune_enforces_the_age_window_and_entry_cap() {
        let (_dir, mut ledger) = ledger();
        let now = 1_780_000_000_000i64;
        let old = now - MAX_USAGE_AGE_MS - DAY_MS;
        ledger.entries.push(entry(
            "old",
            old,
            ChatProviderId::Openai,
            AiUsageKind::Chat,
            "m",
            1,
            1,
            None,
        ));
        for index in 0..(MAX_USAGE_ENTRIES + 5) {
            ledger.entries.push(entry(
                &format!("e{index}"),
                now - index as i64,
                ChatProviderId::Openai,
                AiUsageKind::Chat,
                "m",
                1,
                1,
                None,
            ));
        }
        let removed = ledger.prune(now);
        assert!(removed >= 6);
        assert_eq!(ledger.entries().len(), MAX_USAGE_ENTRIES);
        assert!(!ledger.entries().iter().any(|entry| entry.id == "old"));
    }

    #[test]
    fn aggregate_builds_daily_model_and_service_totals() {
        let now = 1_780_000_000_000i64;
        let day = utc_day_start_seconds(now) * 1000;
        let (_dir, mut ledger) = ledger();
        ledger.entries = vec![
            entry(
                "a",
                day,
                ChatProviderId::Openai,
                AiUsageKind::Chat,
                "gpt-6-luna",
                100,
                50,
                Some(0.5),
            ),
            entry(
                "b",
                day + 10,
                ChatProviderId::Openai,
                AiUsageKind::Note,
                "gpt-6-luna",
                20,
                10,
                Some(0.1),
            ),
            entry(
                "c",
                day - DAY_MS,
                ChatProviderId::Opencode,
                AiUsageKind::Recap,
                "qwen",
                5,
                5,
                None,
            ),
        ];
        let metrics = ledger.aggregate(30, now, None);
        assert_eq!(metrics.total_requests, 3);
        assert_eq!(metrics.total_input_tokens, 125);
        assert_eq!(metrics.total_output_tokens, 65);
        assert!((metrics.total_cost - 0.6).abs() < f64::EPSILON);
        assert_eq!(metrics.by_model.len(), 2);
        assert_eq!(metrics.by_model[0].model, "gpt-6-luna");
        assert_eq!(metrics.by_model[0].requests, 2);
        assert!((metrics.by_model[0].estimated_cost - 0.6).abs() < f64::EPSILON);
        assert_eq!(metrics.by_service.len(), 3);
        assert_eq!(metrics.by_service[0].label, "Chat");
        assert_eq!(metrics.daily.len(), 30);
        assert_eq!(
            metrics
                .daily
                .iter()
                .map(|point| point.requests)
                .sum::<usize>(),
            3
        );
        assert!(metrics.daily.iter().any(|point| point.day.len() == 10));
    }

    #[test]
    fn provider_filter_and_groups() {
        let now = 1_780_000_000_000i64;
        let (_dir, mut ledger) = ledger();
        ledger.entries = vec![
            entry(
                "a",
                now,
                ChatProviderId::Openai,
                AiUsageKind::Chat,
                "gpt-6-luna",
                10,
                5,
                Some(0.2),
            ),
            entry(
                "b",
                now,
                ChatProviderId::Opencode,
                AiUsageKind::Ocr,
                "qwen",
                20,
                10,
                Some(0.4),
            ),
        ];

        let openai = ledger.aggregate(7, now, Some(ChatProviderId::Openai));
        assert_eq!(openai.total_requests, 1);
        assert_eq!(openai.by_model.len(), 1);

        let providers = ledger.aggregate_by_provider(7, now);
        assert_eq!(providers.len(), 2);
        assert_eq!(providers[0].key, "opencode");
        assert_eq!(providers[0].cost, 0.4);

        let kinds = ledger.aggregate_by_kind(7, now);
        assert_eq!(kinds.len(), 2);
        assert!(kinds.iter().any(|group| group.key == "chat"));
        let models = ledger.aggregate_by_model(7, now, None);
        assert_eq!(models.len(), 2);
    }

    #[test]
    fn legacy_entries_seed_an_empty_ledger_and_persist() {
        let (_dir, mut ledger) = ledger();
        let legacy = [entry(
            "legacy",
            1_780_000_000_000,
            ChatProviderId::Openai,
            AiUsageKind::Chat,
            "m",
            1,
            2,
            None,
        )];
        assert!(ledger
            .seed_from_legacy(&legacy, 1_780_000_000_000)
            .expect("seed"));
        assert!(!ledger
            .seed_from_legacy(&legacy, 1_780_000_000_000)
            .expect("second"));
        assert!(ledger.path().exists());
        assert_eq!(ledger.entries().len(), 1);
    }

    #[test]
    fn corrupt_ledger_falls_back_to_empty() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("ai-usage.json");
        std::fs::write(&path, b"{not json").expect("seed");
        let ledger = UsageLedger::open_at(&path, 1_780_000_000_000).expect("open");
        assert!(ledger.entries().is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn partial_entries_are_repaired_or_dropped() {
        let raw = json!({
            "aiUsageEntries": [
                {"id": "ok", "timestamp": 10, "provider": "opencode", "model": "m", "kind": "ocr", "promptTokens": 5, "completionTokens": -3},
                {"timestamp": 10, "model": "m"},
                {"id": "bad-time", "timestamp": "soon"},
                "nonsense"
            ]
        });
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("ai-usage.json");
        std::fs::write(&path, serde_json::to_vec(&raw).expect("json")).expect("seed");
        // Open with a clock close to the fixture so the 90-day prune keeps it.
        let ledger = UsageLedger::open_at(&path, 0).expect("open");
        assert_eq!(ledger.entries().len(), 1);
        let entry = &ledger.entries()[0];
        assert_eq!(entry.id, "ok");
        assert_eq!(entry.provider, ChatProviderId::Opencode);
        assert_eq!(entry.kind, AiUsageKind::Ocr);
        assert_eq!(entry.prompt_tokens, 5);
        assert_eq!(entry.completion_tokens, 0);
    }

    #[test]
    fn range_normalization_matches_the_settings_options() {
        assert_eq!(normalize_usage_range_days(7), 7);
        assert_eq!(normalize_usage_range_days(90), 90);
        assert_eq!(normalize_usage_range_days(12), DEFAULT_USAGE_RANGE_DAYS);
    }

    #[test]
    fn recent_filters_old_entries_without_mutating() {
        let now = 1_780_000_000_000i64;
        let (_dir, mut ledger) = ledger();
        ledger.entries = vec![
            entry(
                "fresh",
                now,
                ChatProviderId::Openai,
                AiUsageKind::Chat,
                "m",
                1,
                1,
                None,
            ),
            entry(
                "stale",
                now - MAX_USAGE_AGE_MS - 1,
                ChatProviderId::Openai,
                AiUsageKind::Chat,
                "m",
                1,
                1,
                None,
            ),
        ];
        let recent = ledger.recent(now);
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].id, "fresh");
        assert_eq!(ledger.entries().len(), 2);
    }

    #[test]
    fn daily_aggregation_is_utc_and_ordered() {
        let now = 1_780_000_000_000i64;
        let day_start = utc_day_start_seconds(now);
        let (_dir, mut ledger) = ledger();
        ledger.entries = vec![
            entry(
                "today",
                day_start * 1000 + 1,
                ChatProviderId::Openai,
                AiUsageKind::Chat,
                "m",
                1,
                1,
                Some(1.0),
            ),
            entry(
                "yesterday",
                (day_start - DAY_SECONDS) * 1000 + 1,
                ChatProviderId::Openai,
                AiUsageKind::Chat,
                "m",
                1,
                1,
                Some(2.0),
            ),
        ];
        let daily = ledger.aggregate_by_day(7, now, None);
        assert_eq!(daily.len(), 7);
        assert!(daily
            .windows(2)
            .all(|pair| pair[0].start_time < pair[1].start_time));
        assert_eq!(daily[6].cost, 1.0);
        assert_eq!(daily[5].cost, 2.0);
    }
}
