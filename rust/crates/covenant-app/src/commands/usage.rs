//! `ipc/usage.ts` — usage and billing.
//!
//! The live OpenAI admin / OpenCode Console clients belong to `covenant-ai` and
//! are not wired yet, but the local usage ledger is fully ported: the
//! `usage:get-metrics` shape is rebuilt offline from `usage-ledger.json` with
//! [`covenant_core::usage::build_local_usage_metrics`], exactly like the
//! Electron fallback when the network call fails.

use std::sync::Arc;

use covenant_core::protocol::{UsageCommand, UsageEvent};
use covenant_core::usage::{build_local_usage_metrics, UsageSnapshot};

use crate::commands::Dispatcher;

/// Accepted range, matching `normalizeUsageRangeDays`.
pub const MIN_RANGE_DAYS: u32 = 1;
/// Upper bound of the range picker.
pub const MAX_RANGE_DAYS: u32 = 90;

impl Dispatcher {
    pub(crate) async fn usage(&self, command: UsageCommand) {
        let range_days = match command {
            UsageCommand::Load { range_days } | UsageCommand::Refresh { range_days } => {
                range_days.clamp(MIN_RANGE_DAYS, MAX_RANGE_DAYS)
            }
        };
        let ledger = Arc::clone(&self.services.ledger);
        let now = covenant_store::now_ms();
        // TODO(live-ai): fan out to the OpenAI admin and OpenCode Console
        // clients from `covenant-ai::usage` for `Refresh`; `Load` stays local.
        let result = self
            .blocking("read usage ledger", move || {
                let entries = ledger.entries()?;
                Ok(build_local_usage_metrics(&entries, range_days, now, None))
            })
            .await;
        match result {
            Ok(metrics) => {
                self.ui.usage(UsageEvent::Loaded(Box::new(UsageSnapshot {
                    fetched_at: now,
                    range_days,
                    go: None,
                    spend: Some(metrics),
                    errors: Vec::new(),
                })));
            }
            Err(error) => self.ui.error(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::commands::test_support::{temp_root, Harness};
    use covenant_core::protocol::{AppCommand, AppEvent, UsageCommand, UsageEvent};
    use covenant_core::usage::{AiUsageEntry, AiUsageKind};

    fn entry(id: &str) -> AiUsageEntry {
        AiUsageEntry {
            id: id.to_string(),
            timestamp: covenant_store::now_ms(),
            provider: "openai".to_string(),
            model: "gpt-6-luna".to_string(),
            kind: AiUsageKind::Chat,
            prompt_tokens: 100.0,
            cached_prompt_tokens: None,
            cache_write_prompt_tokens: None,
            completion_tokens: 50.0,
            reasoning_tokens: None,
            total_tokens: Some(150.0),
            cost: Some(0.25),
            list_cost: None,
            allowance: None,
            billing_source: None,
        }
    }

    #[tokio::test]
    async fn usage_is_rebuilt_from_the_ledger() {
        let mut harness = Harness::new(temp_root("usage"), crate::chat_backend::default_backend());
        harness
            .dispatcher
            .services
            .ledger
            .append(entry("e1"))
            .expect("append");

        harness
            .run(AppCommand::Usage(UsageCommand::Load { range_days: 7 }))
            .await;
        let events = harness.events();
        let snapshot = events.iter().find_map(|event| match event {
            AppEvent::Usage(UsageEvent::Loaded(snapshot)) => Some(snapshot.clone()),
            _ => None,
        });
        let snapshot = *snapshot.expect("snapshot");
        assert_eq!(snapshot.range_days, 7);
        let spend = snapshot.spend.expect("spend");
        assert_eq!(spend.total_requests, 1.0);
        assert!(spend.total_cost > 0.0);
    }

    #[tokio::test]
    async fn the_range_is_clamped() {
        let mut harness = Harness::new(
            temp_root("usage-range"),
            crate::chat_backend::default_backend(),
        );
        harness
            .run(AppCommand::Usage(UsageCommand::Load { range_days: 0 }))
            .await;
        let events = harness.events();
        let snapshot = events.iter().find_map(|event| match event {
            AppEvent::Usage(UsageEvent::Loaded(snapshot)) => Some(snapshot.clone()),
            _ => None,
        });
        assert_eq!(*snapshot.expect("snapshot").range_days, MIN_RANGE_DAYS);
    }
}
