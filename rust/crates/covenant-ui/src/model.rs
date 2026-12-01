//! Conversions between `covenant_core` domain types and the Slint view model.
//!
//! Everything here is pure and deterministic so it can be unit-tested without
//! a window: the UI crate owns presentation-only logic (Markdown block
//! splitting, meta lines, badges) that has no equivalent in the core.

use covenant_core::chat::{ChatMessage, ChatRole};
use covenant_core::tasks::{GamificationState, Task};
use std::rc::Rc;

use slint::{ModelRc, VecModel};

use crate::{ChatBlock, ChatBubble, GamificationView, ResultRow, TaskRow, ToastView};

/// Splits Markdown into the block kinds the renderer can paint.
///
/// `StyledText` handles inline Markdown (emphasis, inline code, links, lists)
/// but not headings, fenced code, tables, quotes or rules, so those are
/// promoted to dedicated components. The splitter is intentionally line-based:
/// it never reflows text and therefore never loses bytes.
pub fn markdown_blocks(markdown: &str) -> Vec<ChatBlock> {
    let mut blocks: Vec<ChatBlock> = Vec::new();
    let mut lines = markdown.lines().peekable();

    while let Some(line) = lines.next() {
        let trimmed = line.trim_end();

        // Fenced code block.
        if let Some(rest) = trimmed.trim_start().strip_prefix("```") {
            let language = rest.trim().to_string();
            let mut body = String::new();
            for inner in lines.by_ref() {
                if inner.trim_start().starts_with("```") {
                    break;
                }
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(inner);
            }
            blocks.push(ChatBlock {
                kind: "code".into(),
                level: 0,
                text: body.into(),
                language: language.into(),
                table: "".into(),
            });
            continue;
        }

        // Horizontal rule.
        let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.len() >= 3
            && (compact.chars().all(|c| c == '-')
                || compact.chars().all(|c| c == '*')
                || compact.chars().all(|c| c == '_'))
        {
            blocks.push(ChatBlock {
                kind: "rule".into(),
                level: 0,
                text: "".into(),
                language: "".into(),
                table: "".into(),
            });
            continue;
        }

        // ATX heading.
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && trimmed.chars().nth(hashes) == Some(' ') {
            blocks.push(ChatBlock {
                kind: "heading".into(),
                level: hashes as i32,
                text: trimmed[hashes..].trim().into(),
                language: "".into(),
                table: "".into(),
            });
            continue;
        }

        // Table: consecutive `|` lines.
        if trimmed.starts_with('|') {
            let mut rows: Vec<String> = Vec::new();
            rows.push(trimmed.to_string());
            while let Some(next) = lines.peek() {
                if next.trim_start().starts_with('|') {
                    rows.push(lines.next().unwrap_or_default().trim_end().to_string());
                } else {
                    break;
                }
            }
            let table = rows
                .iter()
                .filter(|row| !is_table_separator(row))
                .map(|row| {
                    row.trim()
                        .trim_matches('|')
                        .split('|')
                        .map(str::trim)
                        .collect::<Vec<_>>()
                        .join("\u{1e}")
                })
                .collect::<Vec<_>>()
                .join("\u{1f}");
            blocks.push(ChatBlock {
                kind: "table".into(),
                level: 0,
                text: "".into(),
                language: "".into(),
                table: table.into(),
            });
            continue;
        }

        // Block quote: merge consecutive `>` lines.
        if trimmed.starts_with('>') {
            let mut body = String::new();
            let mut push = |line: &str, body: &mut String| {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(line.trim_start_matches('>').trim_start());
            };
            push(trimmed, &mut body);
            while let Some(next) = lines.peek() {
                if next.trim_start().starts_with('>') {
                    let line = lines.next().unwrap_or_default().trim_end().to_string();
                    push(&line, &mut body);
                } else {
                    break;
                }
            }
            blocks.push(ChatBlock {
                kind: "quote".into(),
                level: 0,
                text: body.into(),
                language: "".into(),
                table: "".into(),
            });
            continue;
        }

        if trimmed.trim().is_empty() {
            continue;
        }

        // Lists and paragraphs: accumulate until a blank line or a new block.
        let mut body = String::from(trimmed);
        let mut is_list = is_list_item(trimmed);
        while let Some(next) = lines.peek() {
            let next_trimmed = next.trim_end();
            if next_trimmed.trim().is_empty()
                || next_trimmed.starts_with('#')
                || next_trimmed.starts_with('|')
                || next_trimmed.starts_with('>')
                || next_trimmed.trim_start().starts_with("```")
            {
                break;
            }
            let line = lines.next().unwrap_or_default().trim_end().to_string();
            is_list = is_list || is_list_item(&line);
            body.push('\n');
            body.push_str(&line);
        }
        blocks.push(ChatBlock {
            kind: if is_list { "list" } else { "paragraph" }.into(),
            level: 0,
            text: body.into(),
            language: "".into(),
            table: "".into(),
        });
    }

    blocks
}

fn is_list_item(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
        return true;
    }
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    !digits.is_empty() && trimmed[digits.len()..].starts_with(". ")
}

fn is_table_separator(row: &str) -> bool {
    let cells: Vec<&str> = row.trim().trim_matches('|').split('|').collect();
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let cell = cell.trim();
            !cell.is_empty() && cell.chars().all(|c| c == '-' || c == ':')
        })
}

/// Formats the meta line under an assistant message (`gpt-6-luna · 1.2 s`).
pub fn message_meta(message: &ChatMessage, now_ms: i64) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(model) = &message.model {
        if !model.is_empty() {
            parts.push(model.clone());
        }
    }
    if let Some(usage) = &message.usage {
        if let Some(tokens) = usage.total_tokens {
            if tokens > 0.0 {
                parts.push(format!("{} tokens", tokens as i64));
            }
        }
    }
    if message.stopped {
        parts.push("stopped".into());
    }
    let _ = now_ms;
    parts.join(" · ")
}

/// Builds the transcript view model.
pub fn chat_bubbles(messages: &[ChatMessage], now_ms: i64) -> Vec<ChatBubble> {
    messages
        .iter()
        .filter(|message| message.role != ChatRole::System)
        .map(|message| ChatBubble {
            id: message.id.clone().into(),
            role: match message.role {
                ChatRole::User => "user".into(),
                ChatRole::Assistant => "assistant".into(),
                ChatRole::System => "system".into(),
            },
            text: message.content.clone().into(),
            meta: message_meta(message, now_ms).into(),
            reasoning: message.reasoning.clone().unwrap_or_default().into(),
            reasoning_label: message
                .reasoning_title
                .clone()
                .unwrap_or_else(|| "Reasoning".into())
                .into(),
            streaming: false,
            stopped: message.stopped,
            has_sources: message
                .sources
                .as_ref()
                .map(|sources| !sources.is_empty())
                .unwrap_or(false),
            tool_count: message
                .steps
                .as_ref()
                .map(|steps| steps.len() as i32)
                .unwrap_or(0),
            blocks: VecModel::from(markdown_blocks(&message.content)).into(),
        })
        .collect()
}

pub fn chat_model(messages: &[ChatMessage], now_ms: i64) -> ModelRc<ChatBubble> {
    ModelRc::from(Rc::new(VecModel::from(chat_bubbles(messages, now_ms))))
}

/// Launcher result rows.
pub fn result_row(
    id: impl Into<slint::SharedString>,
    kind: impl Into<slint::SharedString>,
    title: impl Into<slint::SharedString>,
    subtitle: impl Into<slint::SharedString>,
    badge: impl Into<slint::SharedString>,
    icon: impl Into<slint::SharedString>,
    selected: bool,
) -> ResultRow {
    ResultRow {
        id: id.into(),
        kind: kind.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        badge: badge.into(),
        icon: icon.into(),
        selected,
    }
}

pub fn result_model(rows: Vec<ResultRow>) -> ModelRc<ResultRow> {
    ModelRc::from(Rc::new(VecModel::from(rows)))
}

/// Tasks popup rows.
pub fn task_rows(tasks: &[Task]) -> Vec<TaskRow> {
    tasks
        .iter()
        .map(|task| TaskRow {
            id: task.id.clone().into(),
            title: task.title.clone().into(),
            done: task.done,
            tier: task
                .tier
                .map(|tier| format!("{tier:?}").to_uppercase())
                .unwrap_or_default()
                .into(),
            xp: task.xp_reward.unwrap_or(0) as i32,
            category: task
                .category_tag
                .map(|category| format!("{category:?}"))
                .unwrap_or_default()
                .into(),
            evaluating: task.evaluating.unwrap_or(false),
        })
        .collect()
}

pub fn task_model(tasks: &[Task]) -> ModelRc<TaskRow> {
    ModelRc::from(Rc::new(VecModel::from(task_rows(tasks))))
}

pub fn gamification_view(state: &GamificationState) -> GamificationView {
    let level = state.current_level as i32;
    let to_next = covenant_core::tasks::get_xp_for_level(state.current_level as f64);
    GamificationView {
        level,
        xp: state.current_xp as i32,
        xp_to_next: to_next as i32,
        streak: state.streak_days as i32,
        rank: covenant_core::tasks::get_rank_title(state.current_level).into(),
        total_xp: state.total_lifetime_xp as i32,
    }
}

pub fn toast(message: impl Into<slint::SharedString>, kind: &str) -> ToastView {
    ToastView {
        message: message.into(),
        kind: kind.into(),
        visible: true,
    }
}

pub fn empty_toast() -> ToastView {
    ToastView {
        message: "".into(),
        kind: "info".into(),
        visible: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(markdown: &str) -> Vec<String> {
        markdown_blocks(markdown)
            .into_iter()
            .map(|block| block.kind.to_string())
            .collect()
    }

    #[test]
    fn splits_headings_code_and_paragraphs() {
        let blocks = markdown_blocks("# Title\n\nHello **world**\n\n```rust\nfn main() {}\n```");
        assert_eq!(
            blocks.iter().map(|b| b.kind.to_string()).collect::<Vec<_>>(),
            vec!["heading", "paragraph", "code"]
        );
        assert_eq!(blocks[0].level, 1);
        assert_eq!(blocks[2].language, "rust");
        assert_eq!(blocks[2].text, "fn main() {}");
    }

    #[test]
    fn keeps_list_items_together() {
        let blocks = markdown_blocks("- one\n- two\n\nAfter");
        assert_eq!(kinds("- one\n- two\n\nAfter"), vec!["list", "paragraph"]);
        assert!(blocks[0].text.contains("- two"));
    }

    #[test]
    fn detects_tables_and_drops_separator_rows() {
        let blocks = markdown_blocks("| a | b |\n|---|---|\n| 1 | 2 |");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].kind, "table");
        assert_eq!(blocks[0].table, "a\u{1e}b\u{1f}1\u{1e}2");
    }

    #[test]
    fn quotes_and_rules() {
        assert_eq!(kinds("> quoted\n> more\n\n---"), vec!["quote", "rule"]);
    }

    #[test]
    fn empty_markdown_has_no_blocks() {
        assert!(markdown_blocks("").is_empty());
        assert!(markdown_blocks("\n\n  \n").is_empty());
    }

    #[test]
    fn code_fence_without_language_and_unterminated() {
        let blocks = markdown_blocks("```\nabc");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].language, "");
        assert_eq!(blocks[0].text, "abc");
    }

    #[test]
    fn message_meta_joins_model_and_tokens() {
        let mut message = ChatMessage::default();
        message.model = Some("gpt-6-luna".into());
        assert_eq!(message_meta(&message, 0), "gpt-6-luna");
        message.stopped = true;
        assert!(message_meta(&message, 0).ends_with("stopped"));
    }
}
