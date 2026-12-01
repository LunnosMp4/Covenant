//! Conversation history helpers, ported from the pure half of
//! `src/renderer/src/app/utils/chat.ts`.
//!
//! Covers the local fallback title, history sorting/grouping (recency buckets
//! and calendar days), row/day timestamps, message search text, occurrence
//! counting and snippets. The ordering and submit-prompt helpers that the same
//! TypeScript module owns live in [`crate::text`] and are re-exported here so
//! callers have one conversation-facing entry point.
//!
//! Everything is clock-injected: callers pass `now` in epoch milliseconds, and
//! grouping uses the **local** calendar day like `new Date(...).setHours(0,0,0,0)`.

use chrono::{Datelike, Local, TimeZone, Timelike};
use serde_json::Value;

use crate::chat::{ChatConversation, ChatMessage, ChatRole, DEFAULT_CONVERSATION_TITLE};
use crate::text::collapse_whitespace;

pub use crate::text::{
    is_message_order_normalized, normalize_message_order, resolve_submit_system_prompt,
    SubmitSystemPromptInput, CHAT_ROLE_ORDER,
};

/// `MAX_CONVERSATION_TITLE_LENGTH`: local titles are cut at 48 characters.
pub const MAX_CONVERSATION_TITLE_LENGTH: usize = 48;

/// `DEFAULT_CONVERSATION_TITLE`.
pub const FALLBACK_CONVERSATION_TITLE: &str = DEFAULT_CONVERSATION_TITLE;

/// Length of a search snippet (`buildSearchSnippet(text, query)` default).
pub const DEFAULT_SEARCH_SNIPPET_LENGTH: usize = 96;

/// Characters of context kept on each side of a search hit (28 in the TS code).
const SEARCH_SNIPPET_CONTEXT: usize = 28;

const DAY_MS: i64 = 86_400_000;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

// ── Titles ────────────────────────────────────────────────────────────────────

/// `createConversationTitle(prompt)`: first line, max 48 characters, overflow
/// rendered as `...`, empty prompts become `New chat`.
pub fn create_conversation_title(prompt: &str) -> String {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return FALLBACK_CONVERSATION_TITLE.to_string();
    }
    let first_line = trimmed.split('\n').next().unwrap_or(trimmed);
    let chars: Vec<char> = first_line.chars().collect();
    if chars.len() <= MAX_CONVERSATION_TITLE_LENGTH {
        return first_line.to_string();
    }
    let mut title: String = chars[..MAX_CONVERSATION_TITLE_LENGTH - 3].iter().collect();
    title.push_str("...");
    title
}

// ── Calendar helpers ──────────────────────────────────────────────────────────

fn local(ms: i64) -> Option<chrono::DateTime<Local>> {
    Local.timestamp_millis_opt(ms).single()
}

/// `startOfDay(timestamp)`: local midnight.
///
/// Zones that skip midnight on a DST transition (`LocalResult::None`) fall back
/// to the raw timestamp instead of panicking; the difference is one hour, and
/// [`days_before`] rounds the result to whole days.
fn start_of_day(timestamp: i64) -> i64 {
    let Some(date) = local(timestamp) else {
        return timestamp;
    };
    date.date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|naive| naive.and_local_timezone(Local).single())
        .map(|start| start.timestamp_millis())
        .unwrap_or(timestamp)
}

/// Whole calendar days between `timestamp` and `now` (today = 0).
fn days_before(timestamp: i64, now: i64) -> i64 {
    let difference = start_of_day(now).saturating_sub(start_of_day(timestamp));
    (difference as f64 / DAY_MS as f64).round() as i64
}

/// Local (not UTC) day key, `YYYY-MM-DD`.
fn day_key(timestamp: i64) -> String {
    match local(timestamp) {
        Some(date) => format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day()),
        None => String::new(),
    }
}

fn format_time(date: &chrono::DateTime<Local>) -> String {
    format!("{:02}:{:02}", date.hour(), date.minute())
}

fn weekday_label(date: &chrono::DateTime<Local>) -> &'static str {
    WEEKDAYS[date.weekday().num_days_from_monday() as usize]
}

fn month_label(date: &chrono::DateTime<Local>) -> &'static str {
    MONTHS[date.month0() as usize]
}

fn same_year(left: &chrono::DateTime<Local>, now: i64) -> bool {
    local(now)
        .map(|now| now.year() == left.year())
        .unwrap_or(false)
}

// ── Sorting and grouping ──────────────────────────────────────────────────────

/// `sortConversations`: newest first, without mutating the input.
pub fn sort_conversations(conversations: &[ChatConversation]) -> Vec<&ChatConversation> {
    let mut sorted: Vec<&ChatConversation> = conversations.iter().collect();
    // Stable, like `Array.prototype.sort`: ties keep the incoming order.
    sorted.sort_by_key(|conversation| std::cmp::Reverse(conversation.updated_at));
    sorted
}

/// One recency bucket ("Today", "Yesterday", …).
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationGroup<'a> {
    pub label: &'static str,
    pub conversations: Vec<&'a ChatConversation>,
}

/// `groupConversationsByRecency`: buckets by calendar day, dropping empty
/// groups, newest-first inside each bucket.
pub fn group_conversations_by_recency<'a>(
    conversations: &'a [ChatConversation],
    now: i64,
) -> Vec<ConversationGroup<'a>> {
    const TODAY: &str = "Today";
    const YESTERDAY: &str = "Yesterday";
    const PREVIOUS_7: &str = "Previous 7 days";
    const PREVIOUS_30: &str = "Previous 30 days";
    const OLDER: &str = "Older";

    let mut groups: Vec<ConversationGroup<'a>> = vec![
        ConversationGroup {
            label: TODAY,
            conversations: Vec::new(),
        },
        ConversationGroup {
            label: YESTERDAY,
            conversations: Vec::new(),
        },
        ConversationGroup {
            label: PREVIOUS_7,
            conversations: Vec::new(),
        },
        ConversationGroup {
            label: PREVIOUS_30,
            conversations: Vec::new(),
        },
        ConversationGroup {
            label: OLDER,
            conversations: Vec::new(),
        },
    ];

    for conversation in sort_conversations(conversations) {
        let days = days_before(conversation.updated_at, now);
        let index = if days <= 0 {
            0
        } else if days == 1 {
            1
        } else if days <= 7 {
            2
        } else if days <= 30 {
            3
        } else {
            4
        };
        groups[index].conversations.push(conversation);
    }

    groups.retain(|group| !group.conversations.is_empty());
    groups
}

/// Compact timestamp for a history row: time today, "Yesterday", weekday this
/// week, then the month/day (with the year when it is not the current one).
pub fn format_conversation_row_timestamp(timestamp: i64, now: i64) -> String {
    let Some(date) = local(timestamp) else {
        return String::new();
    };
    let days = days_before(timestamp, now);

    if days <= 0 {
        return format_time(&date);
    }
    if days == 1 {
        return "Yesterday".to_string();
    }
    if days <= 7 {
        return weekday_label(&date).to_string();
    }
    if same_year(&date, now) {
        return format!("{} {}", month_label(&date), date.day());
    }
    format!("{} {}, {}", month_label(&date), date.day(), date.year())
}

/// One calendar-day group (`ConversationDayGroup`).
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationDayGroup<'a> {
    /// Stable key for the local calendar day (`YYYY-MM-DD`).
    pub key: String,
    pub label: String,
    pub conversations: Vec<&'a ChatConversation>,
}

/// `formatConversationDayLabel`: "Today", "Yesterday", "Sat, Oct 31" or
/// "Sat, Oct 31, 2025" when the day belongs to another year.
pub fn format_conversation_day_label(timestamp: i64, now: i64) -> String {
    let days = days_before(timestamp, now);
    if days <= 0 {
        return "Today".to_string();
    }
    if days == 1 {
        return "Yesterday".to_string();
    }
    let Some(date) = local(timestamp) else {
        return "Today".to_string();
    };
    let weekday = weekday_label(&date);
    if same_year(&date, now) {
        return format!("{weekday}, {} {}", month_label(&date), date.day());
    }
    format!(
        "{weekday}, {} {}, {}",
        month_label(&date),
        date.day(),
        date.year()
    )
}

/// `groupConversationsByDay`: one group per local calendar day, newest first.
pub fn group_conversations_by_day<'a>(
    conversations: &'a [ChatConversation],
    now: i64,
) -> Vec<ConversationDayGroup<'a>> {
    let mut groups: Vec<ConversationDayGroup<'a>> = Vec::new();
    let mut current_key: Option<String> = None;

    for conversation in sort_conversations(conversations) {
        let day_start = start_of_day(conversation.updated_at);
        let key = day_key(day_start);

        if current_key.as_deref() == Some(key.as_str()) {
            if let Some(last) = groups.last_mut() {
                last.conversations.push(conversation);
                continue;
            }
        }

        current_key = Some(key.clone());
        groups.push(ConversationDayGroup {
            key,
            label: format_conversation_day_label(day_start, now),
            conversations: vec![conversation],
        });
    }

    groups
}

// ── Search ────────────────────────────────────────────────────────────────────

/// `countOccurrences(text, query)`: case-insensitive, non-overlapping.
pub fn count_occurrences(text: &str, query: &str) -> usize {
    count_occurrences_lower(&text.to_lowercase(), &query.to_lowercase())
}

fn count_occurrences_lower(lower_text: &str, lower_query: &str) -> usize {
    if lower_query.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    let mut from = 0usize;
    while from <= lower_text.len() {
        let Some(index) = lower_text[from..].find(lower_query) else {
            break;
        };
        count += 1;
        from += index + lower_query.len();
    }
    count
}

fn find_chars(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len()).find(|&start| {
        haystack[start..start + needle.len()]
            .iter()
            .eq(needle.iter())
    })
}

/// `buildSearchSnippet(text, query, maxLength = 96)`: up to 28 characters of
/// context around the first hit, with `…` on the truncated sides.
pub fn build_search_snippet(text: &str, query: &str, max_length: usize) -> String {
    build_search_snippet_from_lower(
        text,
        &text.to_lowercase(),
        &query.to_lowercase(),
        max_length,
    )
}

fn build_search_snippet_from_lower(
    text: &str,
    lower_text: &str,
    lower_query: &str,
    max_length: usize,
) -> String {
    let original: Vec<char> = text.chars().collect();
    let lower: Vec<char> = lower_text.chars().collect();
    let query: Vec<char> = lower_query.chars().collect();

    let Some(index) = find_chars(&lower, &query) else {
        return collapse_whitespace(text).chars().take(max_length).collect();
    };

    let start = index
        .saturating_sub(SEARCH_SNIPPET_CONTEXT)
        .min(original.len());
    let end = (index + query.len() + SEARCH_SNIPPET_CONTEXT).min(original.len());
    let end = end.max(start);
    let prefix = if start > 0 { "…" } else { "" };
    let suffix = if end < original.len() { "…" } else { "" };

    let window: String = original[start..end].iter().collect();
    format!("{prefix}{}{suffix}", collapse_whitespace(&window))
}

/// Collects the textual leaves of a generative-UI spec.
///
/// `getMessageSearchText` uses `describeUiSpec(part.surface.spec)`; the Rust
/// `ui_spec` module is not ported yet, so this walks the JSON and keeps every
/// string value (titles, labels, values) — enough for search without matching
/// property names, which `JSON.stringify` would.
fn describe_spec_text(value: &Value) -> String {
    fn collect(value: &Value, depth: usize, out: &mut Vec<String>) {
        if depth > 8 || out.len() >= 512 {
            return;
        }
        match value {
            Value::String(text) => {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect(item, depth + 1, out);
                }
            }
            Value::Object(map) => {
                for item in map.values() {
                    collect(item, depth + 1, out);
                }
            }
            _ => {}
        }
    }

    let mut parts = Vec::new();
    collect(value, 0, &mut parts);
    parts.join(" ")
}

/// `getMessageSearchText(message)`: content, described UI parts, reasoning.
pub fn message_search_text(message: &ChatMessage) -> String {
    let mut parts = vec![message.content.clone()];

    if let Some(ui_parts) = message.parts.as_ref() {
        if !ui_parts.is_empty() {
            for part in ui_parts {
                let Some(spec) = part.get("surface").and_then(|surface| surface.get("spec")) else {
                    continue;
                };
                let described = describe_spec_text(spec);
                if !described.is_empty() {
                    parts.push(described);
                }
            }
        }
    }

    if let Some(reasoning) = message.reasoning.as_deref() {
        let trimmed = reasoning.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
    }

    parts.join("\n")
}

/// One search hit (`SearchMatch`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    pub conversation_id: String,
    pub conversation_title: String,
    pub message_id: String,
    pub role: ChatRole,
    pub snippet: String,
    pub count: usize,
}

fn role_rank(role: ChatRole) -> u8 {
    match role {
        ChatRole::System => 0,
        ChatRole::User => 1,
        ChatRole::Assistant => 2,
    }
}

/// `ensureMessageOrder`: sorts only when the messages are out of display order.
fn messages_in_display_order(messages: &[&ChatMessage]) -> bool {
    messages
        .windows(2)
        .all(|pair| pair[0].created_at <= pair[1].created_at)
}

/// `buildSearchMatches`: every message matching `query`, across all
/// conversations plus the active one, in display order.
///
/// The TypeScript version memoizes each message's search text in a `WeakMap`
/// because search re-runs on every keystroke. Rust callers that do the same
/// should cache [`message_search_text`] results by message id and stop at the
/// first streamed token change; this function recomputes them.
pub fn build_search_matches(
    conversations: &[ChatConversation],
    active_conversation: Option<&ChatConversation>,
    query: &str,
) -> Vec<SearchMatch> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let lower_query = trimmed.to_lowercase();

    let mut all: Vec<&ChatConversation> = conversations.iter().collect();
    if let Some(active) = active_conversation {
        if !all.iter().any(|item| item.id == active.id) {
            all.insert(0, active);
        }
    }

    let mut matches = Vec::new();
    for conversation in all {
        let mut messages: Vec<&ChatMessage> = conversation.messages.iter().collect();
        if !messages_in_display_order(&messages) {
            messages.sort_by(|left, right| {
                left.created_at
                    .cmp(&right.created_at)
                    .then_with(|| role_rank(left.role).cmp(&role_rank(right.role)))
            });
        }

        for message in messages {
            let text = message_search_text(message);
            let lower = text.to_lowercase();
            let count = count_occurrences_lower(&lower, &lower_query);
            if count == 0 {
                continue;
            }

            let conversation_title = if conversation.title.is_empty() {
                FALLBACK_CONVERSATION_TITLE.to_string()
            } else {
                conversation.title.clone()
            };

            matches.push(SearchMatch {
                conversation_id: conversation.id.clone(),
                conversation_title,
                message_id: message.id.clone(),
                role: message.role,
                snippet: build_search_snippet_from_lower(
                    &text,
                    &lower,
                    &lower_query,
                    DEFAULT_SEARCH_SNIPPET_LENGTH,
                ),
                count,
            });
        }
    }

    matches
}

/// Ordering helper kept next to the grouping code so callers can assert the
/// invariant the grouping functions rely on.
pub fn is_sorted_newest_first(conversations: &[ChatConversation]) -> bool {
    conversations
        .windows(2)
        .all(|pair| pair[0].updated_at >= pair[1].updated_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Days, NaiveDate};

    fn message(id: &str, role: ChatRole, content: &str, created_at: i64) -> ChatMessage {
        ChatMessage {
            id: id.to_string(),
            role,
            content: content.to_string(),
            created_at,
            reasoning: None,
            reasoning_title: None,
            steps: None,
            usage: None,
            model: None,
            sources: None,
            stopped: None,
            images: None,
            parts: None,
        }
    }

    fn conversation(id: &str, messages: Vec<ChatMessage>) -> ChatConversation {
        ChatConversation {
            id: id.to_string(),
            title: id.to_string(),
            created_at: 1,
            updated_at: 1,
            messages,
            system_prompt: None,
            terminal_session_id: None,
        }
    }

    fn dated(id: &str, updated_at: i64) -> ChatConversation {
        ChatConversation {
            id: id.to_string(),
            title: id.to_string(),
            created_at: updated_at,
            updated_at,
            messages: Vec::new(),
            system_prompt: None,
            terminal_session_id: None,
        }
    }

    /// Local timestamp, mirroring `new Date(2026, 9, 31, hour)`.
    fn at(days_ago: u64, hour: u32) -> i64 {
        NaiveDate::from_ymd_opt(2026, 10, 31)
            .and_then(|date| date.checked_sub_days(Days::new(days_ago)))
            .and_then(|date| date.and_hms_opt(hour, 0, 0))
            .and_then(|naive| naive.and_local_timezone(Local).single())
            .map(|date| date.timestamp_millis())
            .unwrap_or_default()
    }

    fn now() -> i64 {
        at(0, 15)
    }

    fn ids(group: &ConversationGroup<'_>) -> Vec<String> {
        group
            .conversations
            .iter()
            .map(|item| item.id.clone())
            .collect()
    }

    fn day_ids(group: &ConversationDayGroup<'_>) -> Vec<String> {
        group
            .conversations
            .iter()
            .map(|item| item.id.clone())
            .collect()
    }

    #[test]
    fn fallback_title_uses_the_first_line_and_caps_at_48() {
        assert_eq!(create_conversation_title("  Hello there "), "Hello there");
        assert_eq!(create_conversation_title("First\nSecond"), "First");
        assert_eq!(create_conversation_title("   "), "New chat");
        assert_eq!(create_conversation_title(""), "New chat");
        let long = "a".repeat(80);
        let title = create_conversation_title(&long);
        assert_eq!(title.chars().count(), 48);
        assert!(title.ends_with("..."));
        assert_eq!(create_conversation_title(&"b".repeat(48)), "b".repeat(48));
    }

    #[test]
    fn counts_non_overlapping_occurrences() {
        assert_eq!(count_occurrences("aaaa", "aa"), 2);
        assert_eq!(count_occurrences("abc", "z"), 0);
        assert_eq!(count_occurrences("abc", ""), 0);
        assert_eq!(count_occurrences("Needle and NEEDLE", "needle"), 2);
    }

    #[test]
    fn snippet_keeps_context_on_both_sides() {
        let text = format!("{}needle{}", "x".repeat(60), "y".repeat(60));
        let snippet = build_search_snippet(&text, "needle", DEFAULT_SEARCH_SNIPPET_LENGTH);
        assert!(snippet.contains("needle"));
        assert!(snippet.starts_with('…'));
        assert!(snippet.ends_with('…'));

        let short = "alpha needle beta";
        assert_eq!(
            build_search_snippet(short, "needle", DEFAULT_SEARCH_SNIPPET_LENGTH),
            "alpha needle beta"
        );
        // No hit: a collapsed prefix instead.
        assert_eq!(
            build_search_snippet("  hello \n world ", "absent", 20),
            "hello world"
        );
        assert_eq!(build_search_snippet("hello world", "absent", 5), "hello");
    }

    #[test]
    fn search_finds_matches_across_every_conversation() {
        let conversations = [
            conversation(
                "c1",
                vec![message("m1", ChatRole::User, "alpha needle beta", 1)],
            ),
            conversation(
                "c2",
                vec![message("m2", ChatRole::Assistant, "no match here", 2)],
            ),
        ];
        let matches = build_search_matches(&conversations, None, "needle");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].conversation_id, "c1");
        assert_eq!(matches[0].message_id, "m1");
        assert_eq!(matches[0].count, 1);
        assert_eq!(matches[0].role, ChatRole::User);
        assert_eq!(matches[0].conversation_title, "c1");
    }

    #[test]
    fn search_includes_reasoning_and_parts() {
        let mut with_reasoning = message("m1", ChatRole::Assistant, "content", 1);
        with_reasoning.reasoning = Some("reasoning needle".into());
        let conversations = [conversation("c1", vec![with_reasoning])];
        assert_eq!(
            build_search_matches(&conversations, None, "needle").len(),
            1
        );

        let mut with_part = message("m2", ChatRole::Assistant, "content", 2);
        with_part.parts = Some(vec![serde_json::json!({
            "surface": { "id": "s1", "spec": { "root": { "title": "quarterly needle" } } }
        })]);
        let conversations = [conversation("c1", vec![with_part])];
        assert_eq!(
            build_search_matches(&conversations, None, "needle").len(),
            1
        );
        assert_eq!(
            build_search_matches(&conversations, None, "surface").len(),
            0,
            "property names are not searchable"
        );
    }

    #[test]
    fn search_is_ordered_by_display_order_and_repeatable() {
        let conversations = [conversation(
            "c1",
            vec![
                message("m2", ChatRole::Assistant, "needle two", 20),
                message("m1", ChatRole::User, "needle one", 10),
            ],
        )];
        let first = build_search_matches(&conversations, None, "needle");
        let second = build_search_matches(&conversations, None, "needle");
        assert_eq!(
            first
                .iter()
                .map(|m| m.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["m1", "m2"]
        );
        assert_eq!(second, first);
    }

    #[test]
    fn search_includes_the_active_conversation_and_ignores_blank_queries() {
        let active = conversation("active", vec![message("m1", ChatRole::User, "needle", 1)]);
        assert_eq!(build_search_matches(&[], Some(&active), "needle").len(), 1);

        let conversations = [conversation(
            "c1",
            vec![message("m1", ChatRole::User, "needle", 1)],
        )];
        assert!(build_search_matches(&conversations, None, "   ").is_empty());
        // The active conversation is not duplicated when it is already listed.
        assert_eq!(
            build_search_matches(&conversations, Some(&conversations[0]), "needle").len(),
            1
        );
    }

    #[test]
    fn recency_grouping_buckets_by_calendar_day() {
        let conversations = [
            dated("today", at(0, 10)),
            dated("yesterday", at(1, 10)),
            dated("week", at(4, 10)),
            dated("month", at(12, 10)),
            dated("old", at(90, 10)),
        ];
        let groups = group_conversations_by_recency(&conversations, now());
        assert_eq!(
            groups.iter().map(|group| group.label).collect::<Vec<_>>(),
            vec![
                "Today",
                "Yesterday",
                "Previous 7 days",
                "Previous 30 days",
                "Older"
            ]
        );
        assert_eq!(
            groups.iter().map(ids).collect::<Vec<_>>(),
            vec![
                vec!["today".to_string()],
                vec!["yesterday".to_string()],
                vec!["week".to_string()],
                vec!["month".to_string()],
                vec!["old".to_string()],
            ]
        );
    }

    #[test]
    fn recency_grouping_keeps_newest_first_inside_a_group() {
        let conversations = [dated("older", at(0, 8)), dated("newer", at(0, 14))];
        let groups = group_conversations_by_recency(&conversations, now());
        assert_eq!(groups.len(), 1);
        assert_eq!(
            ids(&groups[0]),
            vec!["newer".to_string(), "older".to_string()]
        );
        assert!(group_conversations_by_recency(&[], now()).is_empty());
    }

    #[test]
    fn row_timestamps_follow_the_bucket_granularity() {
        let today = format_conversation_row_timestamp(at(0, 9), now());
        assert_eq!(today.len(), 5);
        assert_eq!(&today[2..3], ":");
        assert!(today.chars().all(|ch| ch.is_ascii_digit() || ch == ':'));

        assert_eq!(
            format_conversation_row_timestamp(at(1, 10), now()),
            "Yesterday"
        );

        let weekday = format_conversation_row_timestamp(at(3, 10), now());
        assert_eq!(weekday.len(), 3);
        assert!(weekday
            .chars()
            .next()
            .map(|ch| ch.is_uppercase())
            .unwrap_or(false));

        let month_day = format_conversation_row_timestamp(at(20, 10), now());
        assert!(month_day.starts_with("Oct "), "{month_day}");
        assert!(!month_day.contains(", 20"), "{month_day}");

        let previous_year = NaiveDate::from_ymd_opt(2025, 12, 30)
            .and_then(|date| date.and_hms_opt(10, 0, 0))
            .and_then(|naive| naive.and_local_timezone(Local).single())
            .map(|date| date.timestamp_millis())
            .unwrap_or_default();
        assert_eq!(
            format_conversation_row_timestamp(previous_year, now()),
            "Dec 30, 2025"
        );
    }

    #[test]
    fn sorting_is_newest_first_and_does_not_mutate() {
        let a = dated("a", at(2, 10));
        let b = dated("b", at(0, 10));
        let input = [a, b];

        assert_eq!(
            sort_conversations(&input)
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>(),
            vec!["b".to_string(), "a".to_string()]
        );
        assert_eq!(
            input.iter().map(|item| item.id.clone()).collect::<Vec<_>>(),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn day_grouping_is_newest_first_with_stable_local_keys() {
        let conversations = [
            dated("old", at(3, 9)),
            dated("today-early", at(0, 8)),
            dated("today-late", at(0, 14)),
            dated("yesterday", at(1, 12)),
        ];
        let groups = group_conversations_by_day(&conversations, now());

        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].label, "Today");
        assert_eq!(groups[1].label, "Yesterday");
        assert!(
            groups[2].label.starts_with("Wed, Oct "),
            "{}",
            groups[2].label
        );
        assert_eq!(
            groups.iter().map(day_ids).collect::<Vec<_>>(),
            vec![
                vec!["today-late".to_string(), "today-early".to_string()],
                vec!["yesterday".to_string()],
                vec!["old".to_string()],
            ]
        );
        assert_eq!(groups[0].key, "2026-10-31");
        assert_eq!(groups[1].key, "2026-10-30");
        assert_eq!(groups[2].key, "2026-10-28");
    }

    #[test]
    fn day_grouping_adds_the_year_for_another_year() {
        let december = NaiveDate::from_ymd_opt(2025, 12, 30)
            .and_then(|date| date.and_hms_opt(10, 0, 0))
            .and_then(|naive| naive.and_local_timezone(Local).single())
            .map(|date| date.timestamp_millis())
            .unwrap_or_default();
        let now = NaiveDate::from_ymd_opt(2026, 1, 5)
            .and_then(|date| date.and_hms_opt(12, 0, 0))
            .and_then(|naive| naive.and_local_timezone(Local).single())
            .map(|date| date.timestamp_millis())
            .unwrap_or_default();

        let conversations = [dated("december", december)];
        let groups = group_conversations_by_day(&conversations, now);
        assert_eq!(groups.len(), 1);
        assert!(groups[0].label.ends_with("2025"), "{}", groups[0].label);
        assert_eq!(groups[0].label, "Tue, Dec 30, 2025");
        assert!(group_conversations_by_day(&[], now).is_empty());
    }

    #[test]
    fn day_grouping_does_not_mutate_the_input_order() {
        let input = [dated("older", at(0, 8)), dated("newer", at(0, 14))];
        group_conversations_by_day(&input, now());
        assert_eq!(
            input.iter().map(|item| item.id.clone()).collect::<Vec<_>>(),
            vec!["older".to_string(), "newer".to_string()]
        );
        assert!(!is_sorted_newest_first(&input));
        let sorted = sort_conversations(&input);
        assert_eq!(
            sorted
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>(),
            vec!["newer".to_string(), "older".to_string()]
        );
    }

    #[test]
    fn ordering_and_submit_helpers_are_reachable_from_this_module() {
        let mut messages = vec![
            message("b", ChatRole::Assistant, "b", 2),
            message("a", ChatRole::User, "a", 1),
        ];
        assert!(!is_message_order_normalized(&messages));
        normalize_message_order(&mut messages);
        assert!(is_message_order_normalized(&messages));
        assert_eq!(
            resolve_submit_system_prompt(SubmitSystemPromptInput {
                is_new_conversation: true,
                mentions_instruction: false,
                composer_prompt: Some("leaked?"),
                conversation_prompt: Some("leaked?"),
            }),
            ""
        );
        assert_eq!(CHAT_ROLE_ORDER.len(), 3);
    }
}
