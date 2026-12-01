//! Local AI usage ledger (`usage-ledger.json`).
//!
//! One JSON array of [`AiUsageEntry`], append-only with bounded retention:
//! entries older than [`LEDGER_MAX_AGE_DAYS`] are pruned and the file never
//! keeps more than [`MAX_LEDGER_ENTRIES`] rows. Writes are atomic; the
//! aggregation helpers are pure and reusable from `covenant-core::usage`.
//!
//! Aggregation mirrors `buildLocalUsageMetrics`: UTC-midnight day buckets for
//! exactly `rangeDays` days ending today, cost = `cost ?? listCost ?? 0`,
//! per-model and per-provider breakdowns sorted by cost.

use std::path::{Path, PathBuf};

use chrono::{Days, NaiveDate, TimeZone, Utc};
use covenant_core::usage::{AiUsageEntry, AiUsageKind};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::atomic::{self, ReadStatus};
use crate::paths::StorePaths;
use crate::StoreError;

/// Entries kept on disk.
pub const MAX_LEDGER_ENTRIES: usize = 5_000;
/// Entries older than this many days are pruned.
pub const LEDGER_MAX_AGE_DAYS: i64 = 90;
/// Widest aggregation window accepted; longer ranges are clamped.
pub const MAX_USAGE_RANGE_DAYS: u32 = 365;

/// Builds a ledger entry with a fresh id and `totalTokens` from the parts.
pub fn usage_entry(
    provider: impl Into<String>,
    model: impl Into<String>,
    kind: AiUsageKind,
    prompt_tokens: f64,
    completion_tokens: f64,
    timestamp: i64,
) -> AiUsageEntry {
    AiUsageEntry {
        id: Uuid::new_v4().to_string(),
        timestamp,
        provider: provider.into(),
        model: model.into(),
        kind,
        prompt_tokens,
        cached_prompt_tokens: None,
        cache_write_prompt_tokens: None,
        completion_tokens,
        reasoning_tokens: None,
        total_tokens: Some(prompt_tokens + completion_tokens),
        cost: None,
        list_cost: None,
        allowance: None,
        billing_source: None,
    }
}

/// One UTC day of local usage.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDayBucket {
    /// `YYYY-MM-DD` (UTC).
    pub day: String,
    /// Inclusive start, epoch milliseconds (UTC midnight).
    pub start_time: i64,
    /// Exclusive end, epoch milliseconds.
    pub end_time: i64,
    /// Calls recorded that day.
    pub requests: f64,
    /// Prompt tokens.
    pub input_tokens: f64,
    /// Cached prompt tokens.
    pub cached_input_tokens: f64,
    /// Completion tokens.
    pub output_tokens: f64,
    /// Cost in USD.
    pub cost: f64,
}

/// Usage for one `(provider, model)` pair.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageModelBucket {
    /// `openai` or `opencode`.
    pub provider: String,
    /// Model id.
    pub model: String,
    /// Calls recorded.
    pub requests: f64,
    /// Prompt tokens.
    pub input_tokens: f64,
    /// Cached prompt tokens.
    pub cached_input_tokens: f64,
    /// Completion tokens.
    pub output_tokens: f64,
    /// Cost in USD.
    pub estimated_cost: f64,
    /// Allowance consumed, when the provider reports one.
    pub allowance: f64,
}

/// Usage for one provider.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageProviderBucket {
    /// Provider id.
    pub provider: String,
    /// Calls recorded.
    pub requests: f64,
    /// Cost in USD.
    pub cost: f64,
}

/// Local usage metrics for one range, shaped like the core `UsageMetrics`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageAggregate {
    /// Requested window, clamped to `1..=365` days.
    pub range_days: u32,
    /// Inclusive start, epoch milliseconds.
    pub start_time: i64,
    /// Exclusive end, epoch milliseconds.
    pub end_time: i64,
    /// Total cost in USD.
    pub total_cost: f64,
    /// Total calls.
    pub total_requests: f64,
    /// Total prompt tokens.
    pub total_input_tokens: f64,
    /// Total cached prompt tokens.
    pub total_cached_input_tokens: f64,
    /// Total completion tokens.
    pub total_output_tokens: f64,
    /// Day buckets, oldest first, one per day of the window.
    pub daily: Vec<UsageDayBucket>,
    /// Per-model rows, cost descending.
    pub by_model: Vec<UsageModelBucket>,
    /// Per-provider rows, cost descending.
    pub by_provider: Vec<UsageProviderBucket>,
}

/// Aggregates entries for the last `range_days` UTC days ending today.
///
/// Pure: no clock, no I/O. `now` is epoch milliseconds and `provider` filters
/// the rows before aggregation.
pub fn aggregate(
    entries: &[AiUsageEntry],
    range_days: u32,
    now: i64,
    provider: Option<&str>,
) -> UsageAggregate {
    let range_days = range_days.clamp(1, MAX_USAGE_RANGE_DAYS);
    let Some(now_time) = Utc.timestamp_millis_opt(now).single() else {
        return UsageAggregate {
            range_days,
            ..UsageAggregate::default()
        };
    };
    let today = now_time.date_naive();
    let Some(start_day) = today.checked_sub_days(Days::new(u64::from(range_days) - 1)) else {
        return UsageAggregate {
            range_days,
            ..UsageAggregate::default()
        };
    };
    let Some(start_time) = day_start(start_day) else {
        return UsageAggregate {
            range_days,
            ..UsageAggregate::default()
        };
    };
    let end_time = today
        .checked_add_days(Days::new(1))
        .and_then(day_start)
        .unwrap_or(now);

    let mut daily = Vec::with_capacity(range_days as usize);
    let mut bucket_index = std::collections::HashMap::new();
    let mut cursor = start_day;
    while let Some(bucket_start) = day_start(cursor) {
        let Some(bucket_end) = cursor.checked_add_days(Days::new(1)).and_then(day_start) else {
            break;
        };
        bucket_index.insert(bucket_start, daily.len());
        daily.push(UsageDayBucket {
            day: cursor.format("%Y-%m-%d").to_string(),
            start_time: bucket_start,
            end_time: bucket_end,
            ..UsageDayBucket::default()
        });
        if cursor >= today {
            break;
        }
        let Some(next) = cursor.checked_add_days(Days::new(1)) else {
            break;
        };
        cursor = next;
    }

    let mut by_model: Vec<UsageModelBucket> = Vec::new();
    let mut by_provider: Vec<UsageProviderBucket> = Vec::new();
    let mut total_cost = 0.0;
    let mut total_requests = 0.0;
    let mut total_input_tokens = 0.0;
    let mut total_cached_input_tokens = 0.0;
    let mut total_output_tokens = 0.0;

    for entry in entries {
        if provider.is_some_and(|filter| entry.provider != filter) {
            continue;
        }
        if entry.timestamp < start_time || entry.timestamp >= end_time {
            continue;
        }
        let Some(entry_time) = Utc.timestamp_millis_opt(entry.timestamp).single() else {
            continue;
        };
        let Some(entry_day) = day_start(entry_time.date_naive()) else {
            continue;
        };
        let Some(index) = bucket_index.get(&entry_day).copied() else {
            continue;
        };

        let cost = entry_cost(entry);
        let allowance = finite(entry.allowance);
        let cached = finite(entry.cached_prompt_tokens);
        let bucket = &mut daily[index];
        bucket.requests += 1.0;
        bucket.input_tokens += finite(Some(entry.prompt_tokens));
        bucket.cached_input_tokens += cached;
        bucket.output_tokens += finite(Some(entry.completion_tokens));
        bucket.cost += cost;

        total_requests += 1.0;
        total_input_tokens += finite(Some(entry.prompt_tokens));
        total_cached_input_tokens += cached;
        total_output_tokens += finite(Some(entry.completion_tokens));
        total_cost += cost;

        match by_model
            .iter_mut()
            .find(|row| row.provider == entry.provider && row.model == entry.model)
        {
            Some(row) => {
                row.requests += 1.0;
                row.input_tokens += finite(Some(entry.prompt_tokens));
                row.cached_input_tokens += cached;
                row.output_tokens += finite(Some(entry.completion_tokens));
                row.estimated_cost += cost;
                row.allowance += allowance;
            }
            None => by_model.push(UsageModelBucket {
                provider: entry.provider.clone(),
                model: entry.model.clone(),
                requests: 1.0,
                input_tokens: finite(Some(entry.prompt_tokens)),
                cached_input_tokens: cached,
                output_tokens: finite(Some(entry.completion_tokens)),
                estimated_cost: cost,
                allowance,
            }),
        }

        match by_provider
            .iter_mut()
            .find(|row| row.provider == entry.provider)
        {
            Some(row) => {
                row.requests += 1.0;
                row.cost += cost;
            }
            None => by_provider.push(UsageProviderBucket {
                provider: entry.provider.clone(),
                requests: 1.0,
                cost,
            }),
        }
    }

    by_model.sort_by(|left, right| {
        right
            .estimated_cost
            .total_cmp(&left.estimated_cost)
            .then_with(|| left.provider.cmp(&right.provider))
            .then_with(|| left.model.cmp(&right.model))
    });
    by_provider.sort_by(|left, right| {
        right
            .cost
            .total_cmp(&left.cost)
            .then_with(|| left.provider.cmp(&right.provider))
    });

    UsageAggregate {
        range_days,
        start_time,
        end_time,
        total_cost,
        total_requests,
        total_input_tokens,
        total_cached_input_tokens,
        total_output_tokens,
        daily,
        by_model,
        by_provider,
    }
}

/// Append-only ledger with an in-memory cache.
pub struct Ledger {
    path: PathBuf,
    entries: Mutex<Option<Vec<AiUsageEntry>>>,
}

impl Ledger {
    /// Ledger at `<userData>/usage-ledger.json`.
    pub fn new(paths: &StorePaths) -> Self {
        Self::from_path(paths.usage_ledger_file())
    }

    /// Ledger at an explicit path.
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            entries: Mutex::new(None),
        }
    }

    /// Backing file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// All stored entries, oldest first.
    pub fn entries(&self) -> Result<Vec<AiUsageEntry>, StoreError> {
        let mut guard = self.entries.lock();
        if guard.is_none() {
            *guard = Some(self.load_unlocked()?);
        }
        Ok(guard.as_ref().cloned().unwrap_or_default())
    }

    /// Appends one entry, prunes old rows and caps the file.
    pub fn append(&self, entry: AiUsageEntry) -> Result<(), StoreError> {
        let mut guard = self.entries.lock();
        let mut entries = match guard.as_ref() {
            Some(entries) => entries.clone(),
            None => self.load_unlocked()?,
        };
        entries.push(entry);
        let reference = entries
            .iter()
            .map(|entry| entry.timestamp)
            .max()
            .unwrap_or_default();
        prune_entries(&mut entries, reference);
        atomic::write_json_atomic(&self.path, &entries)?;
        *guard = Some(entries);
        Ok(())
    }

    /// Applies the retention policy relative to `now`; returns rows removed.
    pub fn trim(&self, now: i64) -> Result<usize, StoreError> {
        let mut guard = self.entries.lock();
        let mut entries = match guard.as_ref() {
            Some(entries) => entries.clone(),
            None => self.load_unlocked()?,
        };
        let before = entries.len();
        prune_entries(&mut entries, now);
        if entries.len() == before {
            return Ok(0);
        }
        atomic::write_json_atomic(&self.path, &entries)?;
        let removed = before - entries.len();
        *guard = Some(entries);
        Ok(removed)
    }

    /// Drops every entry.
    pub fn clear(&self) -> Result<(), StoreError> {
        let mut guard = self.entries.lock();
        atomic::write_json_atomic(&self.path, &Vec::<AiUsageEntry>::new())?;
        *guard = Some(Vec::new());
        Ok(())
    }

    /// Local metrics for the last `range_days` days, optionally filtered.
    pub fn aggregate(
        &self,
        range_days: u32,
        now: i64,
        provider: Option<&str>,
    ) -> Result<UsageAggregate, StoreError> {
        let entries = self.entries()?;
        Ok(aggregate(&entries, range_days, now, provider))
    }

    fn load_unlocked(&self) -> Result<Vec<AiUsageEntry>, StoreError> {
        let outcome = atomic::read_json_tolerant::<Value>(&self.path)?;
        if outcome.status == ReadStatus::Recovered {
            tracing::warn!(
                path = %self.path.display(),
                "usage ledger was corrupt; starting from an empty ledger"
            );
        }
        let items = outcome.value.as_array().or_else(|| {
            outcome
                .value
                .get("aiUsageEntries")
                .and_then(Value::as_array)
        });
        let Some(items) = items else {
            return Ok(Vec::new());
        };
        let mut entries: Vec<AiUsageEntry> = items
            .iter()
            .filter_map(|item| serde_json::from_value::<AiUsageEntry>(item.clone()).ok())
            .collect();
        entries.sort_by_key(|entry| entry.timestamp);
        Ok(entries)
    }
}

/// Sorts, prunes anything older than [`LEDGER_MAX_AGE_DAYS`] relative to
/// `reference`, then keeps the newest [`MAX_LEDGER_ENTRIES`].
fn prune_entries(entries: &mut Vec<AiUsageEntry>, reference: i64) {
    entries.sort_by_key(|entry| entry.timestamp);
    let cutoff = reference.saturating_sub(LEDGER_MAX_AGE_DAYS.saturating_mul(crate::MS_PER_DAY));
    entries.retain(|entry| entry.timestamp >= cutoff);
    if entries.len() > MAX_LEDGER_ENTRIES {
        let excess = entries.len() - MAX_LEDGER_ENTRIES;
        entries.drain(0..excess);
    }
}

fn finite(value: Option<f64>) -> f64 {
    value.filter(|value| value.is_finite()).unwrap_or(0.0)
}

fn entry_cost(entry: &AiUsageEntry) -> f64 {
    finite(entry.cost.or(entry.list_cost))
}

fn day_start(day: NaiveDate) -> Option<i64> {
    day.and_hms_opt(0, 0, 0)
        .map(|midnight| midnight.and_utc().timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(year: i32, month: u32, day: u32, hour: u32) -> i64 {
        Utc.with_ymd_and_hms(year, month, day, hour, 0, 0)
            .single()
            .expect("valid date")
            .timestamp_millis()
    }

    fn entry(provider: &str, model: &str, timestamp: i64, cost: Option<f64>) -> AiUsageEntry {
        let mut entry = usage_entry(provider, model, AiUsageKind::Chat, 100.0, 20.0, timestamp);
        entry.cost = cost;
        entry
    }

    #[test]
    fn append_persists_and_reloads() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("usage-ledger.json");
        let ledger = Ledger::from_path(path.clone());
        let first = entry("openai", "gpt-6-luna", 1_000, Some(0.5));
        let second = entry("opencode", "gpt-6-luna", 2_000, None);
        ledger.append(first.clone()).expect("append");
        ledger.append(second.clone()).expect("append");

        let reloaded = Ledger::from_path(path.clone());
        assert_eq!(reloaded.entries().expect("entries"), vec![first, second]);
        let raw: Vec<AiUsageEntry> = atomic::read_json(&path).expect("read").expect("file");
        assert_eq!(raw.len(), 2);
    }

    #[test]
    fn retention_prunes_age_and_caps_the_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("usage-ledger.json");
        let now = 1_000 * crate::MS_PER_DAY;

        let mut seeded: Vec<AiUsageEntry> = (0..(MAX_LEDGER_ENTRIES + 100))
            .map(|index| {
                entry(
                    "openai",
                    "gpt-6-luna",
                    now - crate::MS_PER_DAY + index as i64,
                    Some(0.001),
                )
            })
            .collect();
        seeded.push(entry(
            "openai",
            "gpt-6-luna",
            now - 200 * crate::MS_PER_DAY,
            Some(1.0),
        ));
        atomic::write_json_atomic(&path, &seeded).expect("seed");

        let ledger = Ledger::from_path(path.clone());
        ledger
            .append(entry("openai", "gpt-6-luna", now, Some(2.0)))
            .expect("append");
        let entries = ledger.entries().expect("entries");
        assert_eq!(entries.len(), MAX_LEDGER_ENTRIES);
        assert!(entries
            .iter()
            .all(|entry| entry.timestamp >= now - 90 * crate::MS_PER_DAY));
        assert_eq!(entries.last().expect("last").timestamp, now);

        let removed = ledger.trim(now).expect("trim");
        assert_eq!(removed, 0);
    }

    #[test]
    fn trim_removes_old_rows() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("usage-ledger.json");
        let now = 1_000 * crate::MS_PER_DAY;
        atomic::write_json_atomic(
            &path,
            &[
                entry("openai", "old", now - 100 * crate::MS_PER_DAY, None),
                entry("openai", "new", now - crate::MS_PER_DAY, None),
            ],
        )
        .expect("seed");

        let ledger = Ledger::from_path(path.clone());
        let removed = ledger.trim(now).expect("trim");
        assert_eq!(removed, 1);
        let entries = ledger.entries().expect("entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].model, "new");
    }

    #[test]
    fn aggregation_buckets_days_models_and_providers() {
        let now = at(2026, 5, 10, 18);
        let entries = vec![
            entry("openai", "gpt-6-luna", at(2026, 5, 10, 10), Some(0.5)),
            {
                let mut item = entry("openai", "gpt-6-luna", at(2026, 5, 10, 11), None);
                item.list_cost = Some(0.25);
                item
            },
            entry("opencode", "sol", at(2026, 5, 9, 12), Some(1.0)),
            entry("openai", "gpt-6-luna", at(2026, 4, 20, 12), Some(9.0)),
        ];

        let metrics = aggregate(&entries, 7, now, None);
        assert_eq!(metrics.range_days, 7);
        assert_eq!(metrics.daily.len(), 7);
        assert_eq!(metrics.total_requests, 3.0);
        assert!((metrics.total_cost - 1.75).abs() < 1e-9);
        assert!((metrics.daily[6].cost - 0.75).abs() < 1e-9);
        assert!((metrics.daily[5].cost - 1.0).abs() < 1e-9);
        assert_eq!(metrics.by_model.len(), 2);
        assert_eq!(metrics.by_model[0].model, "sol");
        assert_eq!(metrics.by_model[1].requests, 2.0);
        assert_eq!(metrics.by_provider.len(), 2);
        assert_eq!(metrics.by_provider[0].provider, "opencode");

        let filtered = aggregate(&entries, 7, now, Some("openai"));
        assert_eq!(filtered.total_requests, 2.0);
        assert!((filtered.total_cost - 0.75).abs() < 1e-9);
        assert_eq!(filtered.by_provider.len(), 1);
    }

    #[test]
    fn corrupt_ledger_is_backed_up() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("usage-ledger.json");
        std::fs::write(&path, b"[ not json").expect("seed");
        let ledger = Ledger::from_path(path.clone());
        assert!(ledger.entries().expect("entries").is_empty());
        assert!(atomic::backup_path(&path).is_file());
    }

    #[test]
    fn clear_empties_the_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("usage-ledger.json");
        let ledger = Ledger::from_path(path.clone());
        ledger
            .append(entry("openai", "gpt", 1, None))
            .expect("append");
        ledger.clear().expect("clear");
        assert!(ledger.entries().expect("entries").is_empty());
        let raw: Vec<AiUsageEntry> = atomic::read_json(&path).expect("read").expect("file");
        assert!(raw.is_empty());
    }
}
