//! Text helpers: streaming markdown splitting, truncation and message order.
//!
//! Ported from `src/renderer/src/chat/markdownStream.ts`,
//! `src/shared/notes/prompts.ts` (`truncateMiddle`) and the pure helpers of
//! `src/renderer/src/app/utils/chat.ts` (`normalizeMessageOrder`,
//! `resolveSubmitSystemPrompt`). See
//! `docs/rust-port/02-business-core-audit.md` §3.4 and
//! `docs/rust-port/04-ux-flows-audit.md` §4.7.
//!
//! [`split_streamed_markdown_blocks`] is a line-for-line port of
//! `splitStreamedMarkdown`: it cuts a streaming answer into completed
//! top-level blocks plus the block currently being written. The cut rules are
//! conservative (never inside a fenced code block, a `$$` math block, a loose
//! list, a blockquote, an indented code block, or a document using reference
//! link definitions), so rendering the blocks separately produces exactly the
//! same DOM as parsing the whole answer.

use std::cmp::Ordering;
use std::sync::LazyLock;

use regex::Regex;

use crate::chat::{ChatMessage, ChatRole};

/// Marker inserted by [`truncate_middle`] (`truncateMiddle` in the TS source).
pub const TRUNCATE_MIDDLE_MARKER: &str = "\n\n…[truncated]…\n\n";

/// Completed top-level blocks plus the block being written.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StreamedMarkdown {
    /// Complete top-level blocks, oldest first. Each one is final.
    pub blocks: Vec<String>,
    /// The block currently being written (may still be inside a code/math block).
    pub tail: String,
}

impl StreamedMarkdown {
    /// Shared empty result, mirroring `EMPTY_STREAMED_MARKDOWN`.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Rebuilds the source text: `blocks.join("\n") + "\n" + tail`.
    ///
    /// The split is lossless, which the tests assert for every fixture.
    pub fn reconstruct(&self) -> String {
        let mut out = self.blocks.join("\n");
        if !self.blocks.is_empty() && !self.tail.is_empty() {
            out.push('\n');
        }
        out.push_str(&self.tail);
        out
    }
}

/// `[label]: destination` definitions resolve against the whole document, so
/// any document that uses them is kept in one piece.
static REFERENCE_DEFINITION: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?m)^ {0,3}\[[^\]\n]+\]:\s").ok());

/// Index of the first non-space character, when the indentation is at most
/// three spaces (the CommonMark limit for block markers).
fn strip_up_to_three_spaces(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        None
    } else {
        Some(trimmed)
    }
}

/// Fence opening/closing line: `^ {0,3}(`{3,}|~{3,})`, with the end offset of
/// the fence run so the caller can check that nothing follows it.
fn fence_run(line: &str) -> Option<(char, usize, usize)> {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    if indent > 3 {
        return None;
    }
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == first {
            count += 1;
        } else {
            break;
        }
    }
    if count < 3 {
        return None;
    }
    Some((first, count, indent + count))
}

/// `^ {0,3}\$\$`: a `$$` math fence, alone or opening a block.
fn is_math_fence(line: &str) -> bool {
    strip_up_to_three_spaces(line)
        .map(|trimmed| trimmed.starts_with("$$"))
        .unwrap_or(false)
}

/// `^ {0,3}\[[^\]\n]+\]:\s` (multiline): a reference link definition.
fn has_reference_definition(content: &str) -> bool {
    if let Some(pattern) = REFERENCE_DEFINITION.as_ref() {
        return pattern.is_match(content);
    }
    // Defensive fallback: a hand-written check, used only if the regex failed
    // to compile (impossible in practice, keeps the module panic-free).
    content.lines().any(|line| {
        let Some(rest) = strip_up_to_three_spaces(line) else {
            return false;
        };
        let Some(after_bracket) = rest.strip_prefix('[') else {
            return false;
        };
        let Some(close) = after_bracket.find(']') else {
            return false;
        };
        if close == 0 {
            return false;
        }
        let Some(after_colon) = after_bracket[close + 1..].strip_prefix(':') else {
            return false;
        };
        after_colon
            .chars()
            .next()
            .map(char::is_whitespace)
            .unwrap_or(false)
    })
}

/// `markBlockBodies`: marks the lines that sit *inside* a fenced code block or
/// a `$$` math block. Fence/math delimiter lines themselves are not marked: a
/// cut immediately before or after a whole block is fine.
fn mark_block_bodies(lines: &[&str]) -> Vec<bool> {
    let mut flags = vec![false; lines.len()];
    let mut fence: Option<(char, usize)> = None;
    let mut in_math = false;

    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();

        if let Some((fence_char, fence_length)) = fence {
            let is_closing = match fence_run(line) {
                Some((char, length, end)) => {
                    char == fence_char && length >= fence_length && line[end..].trim().is_empty()
                }
                None => false,
            };
            if is_closing {
                fence = None;
                continue;
            }
            flags[index] = true;
            continue;
        }

        if in_math {
            if trimmed == "$$" {
                in_math = false;
                continue;
            }
            flags[index] = true;
            continue;
        }

        if let Some((char, length, _)) = fence_run(line) {
            // An opening fence carries an optional info string (```ts), so it
            // can never close on the same line.
            fence = Some((char, length));
            continue;
        }

        if is_math_fence(line) {
            let rest = trimmed.strip_prefix("$$").unwrap_or_default();
            // `$$formula$$` is complete on its own line; `$$` alone opens a block.
            if rest.is_empty() || !rest.ends_with("$$") {
                in_math = true;
            }
        }
    }

    flags
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

fn previous_non_blank(lines: &[&str], from: usize) -> Option<usize> {
    (0..=from).rev().find(|index| !is_blank(lines[*index]))
}

/// `^ {0,3}(?:[-*+]|\d{1,9}[.)])(?:\s|$)`.
fn is_list_item(line: &str) -> bool {
    let Some(rest) = strip_up_to_three_spaces(line) else {
        return false;
    };
    let mut chars = rest.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if matches!(first, '-' | '*' | '+') {
        return chars.next().map(char::is_whitespace).unwrap_or(true);
    }
    if !first.is_ascii_digit() {
        return false;
    }
    let mut digits = 1usize;
    let mut next = chars.next();
    while let Some(ch) = next {
        if ch.is_ascii_digit() && digits < 9 {
            digits += 1;
            next = chars.next();
            continue;
        }
        if ch == '.' || ch == ')' {
            return chars.next().map(char::is_whitespace).unwrap_or(true);
        }
        return false;
    }
    false
}

/// `^ {0,3}>`.
fn is_blockquote(line: &str) -> bool {
    strip_up_to_three_spaces(line)
        .map(|trimmed| trimmed.starts_with('>'))
        .unwrap_or(false)
}

fn starts_with_whitespace(line: &str) -> bool {
    line.chars()
        .next()
        .map(char::is_whitespace)
        .unwrap_or(false)
}

/// `isSafeCut`: a top-level block may start at `index`.
///
/// A loose list (`- a`, blank line, `- b`), a blockquote split by a blank line
/// and two indented code blocks separated by a blank line are single blocks in
/// CommonMark, so a cut is only taken when the line above cannot be continued.
fn is_safe_cut(lines: &[&str], index: usize, flags: &[bool]) -> bool {
    if index == 0 || index >= lines.len() {
        return false;
    }
    if is_blank(lines[index]) || !is_blank(lines[index - 1]) {
        return false;
    }
    if flags[index] {
        return false;
    }

    let Some(before) = previous_non_blank(lines, index - 1) else {
        return false;
    };
    if flags[before] {
        return false;
    }

    let previous_line = lines[before];
    // A list or a quote can continue across a blank line; keep it in the tail.
    if is_list_item(previous_line) || is_blockquote(previous_line) {
        return false;
    }
    // Indented lines are item continuations or indented code.
    if starts_with_whitespace(previous_line) {
        return false;
    }

    true
}

/// `preprocessLatexDelimiters(content)` from
/// `src/renderer/src/chat/AssistantMarkdown.tsx`.
///
/// `\[` becomes a `$$` block opening, `\]` its closing line, and `\(`/`\)`
/// become inline `$` delimiters. The renderer runs this **before**
/// `splitStreamedMarkdown`, so display math written with LaTeX delimiters is
/// recognised as a math block by [`split_streamed_markdown_blocks`]; do the
/// same here.
pub fn preprocess_latex_delimiters(content: &str) -> String {
    content
        .replace("\\[", "$$\n")
        .replace("\\]", "\n$$")
        .replace("\\(", "$")
        .replace("\\)", "$")
}

/// `splitStreamedMarkdown(content)`.
///
/// Concatenating `blocks` and `tail` with the separating newlines always
/// reproduces the input exactly, so no content is dropped or reordered.
pub fn split_streamed_markdown_blocks(content: &str) -> StreamedMarkdown {
    if content.is_empty() {
        return StreamedMarkdown::empty();
    }
    if has_reference_definition(content) {
        return StreamedMarkdown {
            blocks: Vec::new(),
            tail: content.to_string(),
        };
    }

    let lines: Vec<&str> = content.split('\n').collect();
    if lines.len() < 3 {
        return StreamedMarkdown {
            blocks: Vec::new(),
            tail: content.to_string(),
        };
    }

    let flags = mark_block_bodies(&lines);
    let cuts: Vec<usize> = (1..lines.len())
        .filter(|index| is_safe_cut(&lines, *index, &flags))
        .collect();
    if cuts.is_empty() {
        return StreamedMarkdown {
            blocks: Vec::new(),
            tail: content.to_string(),
        };
    }

    let mut blocks = Vec::new();
    let mut start = 0usize;
    for cut in cuts {
        let block = lines[start..cut].join("\n");
        start = cut;
        if !block.trim().is_empty() {
            blocks.push(block);
        }
    }

    let tail = lines[start..].join("\n");
    if tail.trim().is_empty() {
        // Never drop the last block: keep the whole answer in the tail.
        return StreamedMarkdown {
            blocks: Vec::new(),
            tail: content.to_string(),
        };
    }

    StreamedMarkdown { blocks, tail }
}

/// Render-oriented split: `(safe_prefix, tail)`.
///
/// `safe_prefix` is the markup of the completed top-level blocks (already
/// memoizable) and `tail` is everything that can still change. The two halves
/// are lossless: `safe_prefix + "\n" + tail == markdown` whenever
/// `safe_prefix` is non-empty.
///
/// `is_complete` is used by the streaming surface: once the stream finished,
/// the whole answer is final and no tail is needed, so the split is skipped
/// and `(markdown, "")` is returned.
pub fn split_streamed_markdown(markdown: &str, is_complete: bool) -> (String, String) {
    if is_complete {
        return (markdown.to_string(), String::new());
    }
    let split = split_streamed_markdown_blocks(markdown);
    if split.blocks.is_empty() {
        return (String::new(), markdown.to_string());
    }
    (split.blocks.join("\n"), split.tail)
}

/// `truncateMiddle(text, maxChars)` from `src/shared/notes/prompts.ts`.
///
/// Keeps 60 % of the budget at the head and 40 % at the tail, with
/// [`TRUNCATE_MIDDLE_MARKER`] in between. Lengths are counted in characters
/// (the TS version counts UTF-16 code units; identical for BMP text).
pub fn truncate_middle(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if max_chars == 0 || chars.len() <= max_chars {
        return text.to_string();
    }
    let marker_length = TRUNCATE_MIDDLE_MARKER.chars().count();
    if max_chars <= marker_length {
        return chars[..max_chars].iter().collect();
    }
    let budget = max_chars - marker_length;
    let head = (budget * 3).div_ceil(5); // ceil(0.6 * budget)
    let tail = budget - head;

    let mut out: String = chars[..head].iter().collect();
    out.push_str(TRUNCATE_MIDDLE_MARKER);
    out.extend(chars[chars.len() - tail..].iter());
    out
}

/// `text.replace(/\s+/g, ' ').trim()`.
pub fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct StripPatterns {
    fence: Regex,
    image: Regex,
    link: Regex,
    reference_link: Regex,
    autolink: Regex,
    inline_code: Regex,
    heading: Regex,
    blockquote: Regex,
    list_item: Regex,
    html_tag: Regex,
}

impl StripPatterns {
    fn new() -> Option<Self> {
        Some(Self {
            fence: Regex::new(r"(?m)^ {0,3}(?:`{3,}|~{3,}).*$").ok()?,
            image: Regex::new(r"!\[([^\]]*)\]\([^)]*\)").ok()?,
            link: Regex::new(r"\[([^\]]*)\]\([^)]*\)").ok()?,
            reference_link: Regex::new(r"\[([^\]]*)\]\[[^\]]*\]").ok()?,
            autolink: Regex::new(r"<((?:https?|mailto):[^>\s]+)>").ok()?,
            inline_code: Regex::new(r"`+([^`]*)`+").ok()?,
            heading: Regex::new(r"(?m)^ {0,3}#{1,6}\s+").ok()?,
            blockquote: Regex::new(r"(?m)^ {0,3}>\s?").ok()?,
            list_item: Regex::new(r"(?m)^ {0,3}(?:[-*+]|\d{1,9}[.)])\s+").ok()?,
            html_tag: Regex::new(r"<[^>]+>").ok()?,
        })
    }

    fn strip(&self, markdown: &str) -> String {
        let mut text = self.fence.replace_all(markdown, "").into_owned();
        // Order matters: images before links, or `![alt](url)` loses its `!`.
        text = self.image.replace_all(&text, "$1").into_owned();
        text = self.link.replace_all(&text, "$1").into_owned();
        text = self.reference_link.replace_all(&text, "$1").into_owned();
        text = self.autolink.replace_all(&text, "$1").into_owned();
        text = self.inline_code.replace_all(&text, "$1").into_owned();
        text = self.heading.replace_all(&text, "").into_owned();
        text = self.blockquote.replace_all(&text, "").into_owned();
        text = self.list_item.replace_all(&text, "").into_owned();
        text = self.html_tag.replace_all(&text, " ").into_owned();
        collapse_whitespace(&strip_emphasis(&text))
    }
}

static STRIP_PATTERNS: LazyLock<Option<StripPatterns>> = LazyLock::new(StripPatterns::new);

/// Drops `*`, `~~` and delimiter `_` runs, keeping intraword underscores
/// (`snake_case` is not emphasis in CommonMark).
fn strip_emphasis(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;

    while index < chars.len() {
        match chars[index] {
            '*' => {
                while index < chars.len() && chars[index] == '*' {
                    index += 1;
                }
            }
            '~' if chars.get(index + 1) == Some(&'~') => {
                while index < chars.len() && chars[index] == '~' {
                    index += 1;
                }
            }
            '_' => {
                let previous = index.checked_sub(1).map(|i| chars[i]);
                let next = chars.get(index + 1).copied();
                let at_boundary = previous.map(|ch| !ch.is_alphanumeric()).unwrap_or(true)
                    || next.map(|ch| !ch.is_alphanumeric()).unwrap_or(true);
                if at_boundary {
                    while index < chars.len() && chars[index] == '_' {
                        index += 1;
                    }
                } else {
                    out.push(chars[index]);
                    index += 1;
                }
            }
            ch => {
                out.push(ch);
                index += 1;
            }
        }
    }

    out
}

/// Plain-text rendering of a markdown answer for previews and search.
///
/// The renderer's previews show readable text rather than raw markup; this is
/// the native equivalent (code fences, emphasis, headings, list/quote markers,
/// inline code, links and HTML tags removed, whitespace collapsed).
pub fn strip_markdown(markdown: &str) -> String {
    match STRIP_PATTERNS.as_ref() {
        Some(patterns) => patterns.strip(markdown),
        None => collapse_whitespace(markdown),
    }
}

/// `CHAT_ROLE_ORDER = ['system', 'user', 'assistant']`.
pub const CHAT_ROLE_ORDER: [ChatRole; 3] = [ChatRole::System, ChatRole::User, ChatRole::Assistant];

fn role_rank(role: ChatRole) -> u8 {
    match role {
        ChatRole::System => 0,
        ChatRole::User => 1,
        ChatRole::Assistant => 2,
    }
}

/// `normalizeMessageOrder`'s fast path: is the slice already display-ordered
/// (ascending `createdAt`, then `system < user < assistant`)?
pub fn is_message_order_normalized(messages: &[ChatMessage]) -> bool {
    messages.windows(2).all(|pair| {
        let previous = &pair[0];
        let current = &pair[1];
        match current.created_at.cmp(&previous.created_at) {
            Ordering::Less => false,
            Ordering::Equal => role_rank(current.role) >= role_rank(previous.role),
            Ordering::Greater => true,
        }
    })
}

/// `normalizeMessageOrder(messages)`: sorts by `createdAt`, then by role rank.
///
/// Sorts in place and leaves the input untouched when it is already ordered
/// (the TS version returns the same array instance, which callers rely on to
/// skip re-renders). The sort is stable, like `Array.prototype.sort`.
pub fn normalize_message_order(messages: &mut [ChatMessage]) {
    if is_message_order_normalized(messages) {
        return;
    }
    messages.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| role_rank(left.role).cmp(&role_rank(right.role)))
    });
}

/// Input of [`resolve_submit_system_prompt`] (`SubmitSystemPromptInput`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SubmitSystemPromptInput<'a> {
    /// True when the submit will create a conversation instead of continuing one.
    pub is_new_conversation: bool,
    /// True when the composer currently holds an `@instruction` chip.
    pub mentions_instruction: bool,
    pub composer_prompt: Option<&'a str>,
    pub conversation_prompt: Option<&'a str>,
}

/// `resolveSubmitSystemPrompt`: decides which system prompt a submitted prompt
/// carries.
///
/// A brand-new conversation only inherits an instruction the user explicitly
/// mentioned in the composer; otherwise the previous conversation's prompt
/// would leak into every new thread. Existing conversations keep their stored
/// prompt for follow-up messages.
pub fn resolve_submit_system_prompt(input: SubmitSystemPromptInput<'_>) -> String {
    let composer = input.composer_prompt.unwrap_or_default().trim();
    if input.is_new_conversation {
        return if input.mentions_instruction {
            composer.to_string()
        } else {
            String::new()
        };
    }
    if !composer.is_empty() {
        return composer.to_string();
    }
    input
        .conversation_prompt
        .unwrap_or_default()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expect_lossless(content: &str) {
        let split = split_streamed_markdown_blocks(content);
        assert_eq!(
            split.reconstruct(),
            content,
            "lossless split of {content:?}"
        );
        let (prefix, tail) = split_streamed_markdown(content, false);
        if !prefix.is_empty() {
            assert_eq!(format!("{prefix}\n{tail}"), content);
        }
    }

    fn block_texts(content: &str) -> Vec<String> {
        split_streamed_markdown_blocks(content)
            .blocks
            .iter()
            .map(|block| block.trim().to_string())
            .collect()
    }

    #[test]
    fn single_block_stays_in_the_tail() {
        let content = "# A title\n\nstill being written";
        let split = split_streamed_markdown_blocks(content);
        expect_lossless(content);
        assert_eq!(
            split.blocks.iter().map(|b| b.trim()).collect::<Vec<_>>(),
            vec!["# A title"]
        );
        assert_eq!(split.tail, "still being written");
    }

    #[test]
    fn one_block_per_completed_top_level_block() {
        let content = "First paragraph.\n\nSecond paragraph.\n\nThird still growing";
        let split = split_streamed_markdown_blocks(content);
        expect_lossless(content);
        assert_eq!(
            block_texts(content),
            vec!["First paragraph.", "Second paragraph."]
        );
        assert_eq!(split.tail, "Third still growing");
    }

    #[test]
    fn everything_stays_in_the_tail_until_a_boundary_exists() {
        let content = "one single paragraph with no blank line yet";
        let split = split_streamed_markdown_blocks(content);
        assert!(split.blocks.is_empty());
        assert_eq!(split.tail, content);
        assert_eq!(
            split_streamed_markdown(content, false),
            (String::new(), content.to_string())
        );
    }

    #[test]
    fn never_cuts_inside_a_fenced_code_block() {
        let content = "Intro.\n\n```ts\nconst a = 1\n\nconst b = 2\n```\n\nAfter the block";
        let split = split_streamed_markdown_blocks(content);
        expect_lossless(content);
        assert_eq!(
            split.blocks.iter().map(|b| b.trim()).collect::<Vec<_>>(),
            vec!["Intro.", "```ts\nconst a = 1\n\nconst b = 2\n```"]
        );
        assert_eq!(split.tail, "After the block");
    }

    #[test]
    fn never_cuts_inside_a_math_block() {
        let content = "Intro.\n\n$$\na + b\n\nc + d\n$$\n\nAfter";
        let split = split_streamed_markdown_blocks(content);
        expect_lossless(content);
        assert_eq!(split.tail, "After");
        assert_eq!(split.blocks.len(), 2);
    }

    #[test]
    fn keeps_a_loose_list_together() {
        let content = "Intro.\n\n- one\n\n- two\n\n- three";
        let split = split_streamed_markdown_blocks(content);
        expect_lossless(content);
        assert_eq!(block_texts(content), vec!["Intro."]);
        assert_eq!(split.tail, "- one\n\n- two\n\n- three");
    }

    #[test]
    fn keeps_blockquotes_together() {
        let content = "Intro.\n\n> quoted\n\n> still quoted";
        let split = split_streamed_markdown_blocks(content);
        expect_lossless(content);
        assert_eq!(block_texts(content), vec!["Intro."]);
        assert_eq!(split.tail, "> quoted\n\n> still quoted");
    }

    #[test]
    fn keeps_an_indented_code_block_together() {
        let content = "Intro.\n\n    const a = 1\n\n    const b = 2";
        let split = split_streamed_markdown_blocks(content);
        expect_lossless(content);
        assert_eq!(block_texts(content), vec!["Intro."]);
        assert_eq!(split.tail, "    const a = 1\n\n    const b = 2");
    }

    #[test]
    fn refuses_to_split_a_document_with_reference_links() {
        let content = "See [the docs][ref].\n\n[ref]: https://example.com\n\nMore text";
        let split = split_streamed_markdown_blocks(content);
        assert!(split.blocks.is_empty());
        assert_eq!(split.tail, content);
    }

    #[test]
    fn streaming_table_stays_in_one_piece() {
        let content =
            "Pricing:\n\n| Plan | Price |\n| --- | --- |\n| a | 1 |\n\nNotes still streaming";
        let split = split_streamed_markdown_blocks(content);
        expect_lossless(content);
        assert_eq!(
            block_texts(content),
            vec!["Pricing:", "| Plan | Price |\n| --- | --- |\n| a | 1 |"]
        );
        assert_eq!(split.tail, "Notes still streaming");
    }

    #[test]
    fn table_with_a_blank_separated_body_stays_whole() {
        let content = "| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |\n\nnext";
        let split = split_streamed_markdown_blocks(content);
        expect_lossless(content);
        assert_eq!(
            block_texts(content)[0],
            "| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |"
        );
        assert_eq!(split.tail, "next");
    }

    #[test]
    fn advances_monotonically_while_an_answer_streams() {
        let answer = [
            "# Report",
            "",
            "Intro paragraph.",
            "",
            "- one",
            "- two",
            "",
            "| a | b |",
            "| --- | --- |",
            "| 1 | 2 |",
            "",
            "```ts",
            "const x = 1",
            "```",
            "",
            "Final paragraph.",
        ]
        .join("\n");

        let mut previous_blocks: Vec<String> = Vec::new();
        for length in 1..=answer.len() {
            if !answer.is_char_boundary(length) {
                continue;
            }
            let chunk = &answer[..length];
            expect_lossless(chunk);
            let split = split_streamed_markdown_blocks(chunk);
            let stable = split.blocks.len() >= previous_blocks.len()
                && split.blocks[..previous_blocks.len()] == previous_blocks[..];
            assert!(
                stable,
                "completed blocks only accumulate at length {length}"
            );
            previous_blocks = split.blocks;
        }
    }

    #[test]
    fn tolerates_crlf_content() {
        let content = "First.\r\n\r\nSecond.\r\n\r\nThird";
        let split = split_streamed_markdown_blocks(content);
        assert_eq!(block_texts(content), vec!["First.", "Second."]);
        assert_eq!(split.tail, "Third");
    }

    #[test]
    fn splits_every_paragraph_of_a_long_answer() {
        let paragraphs: Vec<String> = (0..20).map(|i| format!("Paragraph {i}.")).collect();
        let document = format!("{}\n\ntail", paragraphs.join("\n\n"));
        let split = split_streamed_markdown_blocks(&document);
        assert_eq!(split.blocks.len(), 20);
        assert_eq!(split.blocks[0].trim(), "Paragraph 0.");
        assert_eq!(split.blocks[19].trim(), "Paragraph 19.");
        assert_eq!(split.tail, "tail");
    }

    #[test]
    fn complete_documents_are_fully_safe() {
        let content = "# Title\n\nbody";
        assert_eq!(
            split_streamed_markdown(content, true),
            (content.to_string(), String::new())
        );
        // An empty document has no tail either.
        assert_eq!(
            split_streamed_markdown("", true),
            (String::new(), String::new())
        );
    }

    #[test]
    fn preprocesses_latex_delimiters_before_splitting() {
        assert_eq!(
            preprocess_latex_delimiters("a \\[ x \\] b"),
            "a $$\n x \n$$ b"
        );
        assert_eq!(preprocess_latex_delimiters("\\(x\\)"), "$x$");
        assert_eq!(preprocess_latex_delimiters("plain"), "plain");

        // Display math is then a `$$` block so the splitter keeps it whole.
        let content = preprocess_latex_delimiters("Intro.\n\n\\[\na + b\n\nc + d\n\\]\n\nAfter");
        let split = split_streamed_markdown_blocks(&content);
        assert_eq!(split.tail, "After");
        assert_eq!(split.blocks.len(), 2);
    }

    #[test]
    fn truncate_middle_keeps_head_and_tail() {
        assert_eq!(truncate_middle("short note", 100), "short note");
        let text = format!("{}MIDDLE{}", "a".repeat(4000), "b".repeat(4000));
        let result = truncate_middle(&text, 1000);
        assert!(result.chars().count() <= 1000);
        assert!(result.contains("[truncated]"));
        assert!(result.starts_with("aaaa"));
        assert!(result.ends_with("bbbb"));
        assert_eq!(truncate_middle("abcdef", 3), "abc");
        assert_eq!(truncate_middle("abcdef", 0), "abcdef");
    }

    #[test]
    fn collapse_whitespace_trims_and_collapses() {
        assert_eq!(collapse_whitespace("  hello\n world "), "hello world");
        assert_eq!(collapse_whitespace("a\t\tb\r\nc"), "a b c");
        assert_eq!(collapse_whitespace("   "), "");
    }

    #[test]
    fn strip_markdown_removes_markup_but_keeps_text() {
        assert_eq!(
            strip_markdown("# Title\n\nSome **bold** text."),
            "Title Some bold text."
        );
        assert_eq!(strip_markdown("- one\n- two\n\n> quote"), "one two quote");
        assert_eq!(
            strip_markdown("See [the docs](https://example.com) and `code`."),
            "See the docs and code."
        );
        assert_eq!(strip_markdown("![diagram](x.png) here"), "diagram here");
        assert_eq!(strip_markdown("```ts\nconst a = 1\n```"), "const a = 1");
        assert_eq!(
            strip_markdown("snake_case stays, _emphasis_ goes"),
            "snake_case stays, emphasis goes"
        );
        assert_eq!(
            strip_markdown("<p>HTML</p> and <https://x.dev> from ~~old~~"),
            "HTML and https://x.dev from old"
        );
        assert_eq!(strip_markdown(""), "");
    }

    fn message(id: &str, role: ChatRole, created_at: i64) -> ChatMessage {
        ChatMessage {
            id: id.to_string(),
            role,
            content: id.to_string(),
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

    #[test]
    fn message_order_is_left_untouched_when_already_ordered() {
        let mut messages = vec![
            message("a", ChatRole::User, 1),
            message("b", ChatRole::Assistant, 2),
        ];
        let snapshot = messages.clone();
        assert!(is_message_order_normalized(&messages));
        normalize_message_order(&mut messages);
        assert_eq!(messages, snapshot);
    }

    #[test]
    fn message_order_sorts_by_timestamp_then_role_rank() {
        let mut messages = vec![
            message("assistant", ChatRole::Assistant, 2),
            message("system", ChatRole::System, 2),
            message("first", ChatRole::User, 1),
            message("user-later", ChatRole::User, 2),
        ];
        normalize_message_order(&mut messages);
        assert_eq!(
            messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["first", "system", "user-later", "assistant"]
        );
        assert!(is_message_order_normalized(&messages));
    }

    #[test]
    fn message_order_is_idempotent() {
        let mut messages = vec![
            message("b", ChatRole::Assistant, 2),
            message("a", ChatRole::User, 1),
        ];
        normalize_message_order(&mut messages);
        let once = messages.clone();
        normalize_message_order(&mut messages);
        assert_eq!(messages, once);
    }

    #[test]
    fn submit_prompt_never_inherits_into_a_new_conversation() {
        assert_eq!(
            resolve_submit_system_prompt(SubmitSystemPromptInput {
                is_new_conversation: true,
                mentions_instruction: false,
                composer_prompt: Some("Previous instruction"),
                conversation_prompt: Some("Previous instruction"),
            }),
            ""
        );
    }

    #[test]
    fn submit_prompt_keeps_a_mentioned_instruction() {
        assert_eq!(
            resolve_submit_system_prompt(SubmitSystemPromptInput {
                is_new_conversation: true,
                mentions_instruction: true,
                composer_prompt: Some("  New instruction  "),
                conversation_prompt: None,
            }),
            "New instruction"
        );
    }

    #[test]
    fn submit_prompt_prefers_the_composer_inside_a_conversation() {
        assert_eq!(
            resolve_submit_system_prompt(SubmitSystemPromptInput {
                is_new_conversation: false,
                mentions_instruction: false,
                composer_prompt: Some("New instruction"),
                conversation_prompt: Some("Old instruction"),
            }),
            "New instruction"
        );
        assert_eq!(
            resolve_submit_system_prompt(SubmitSystemPromptInput {
                is_new_conversation: false,
                mentions_instruction: false,
                composer_prompt: None,
                conversation_prompt: Some(" Stored instruction "),
            }),
            "Stored instruction"
        );
        assert_eq!(
            resolve_submit_system_prompt(SubmitSystemPromptInput {
                is_new_conversation: false,
                mentions_instruction: false,
                composer_prompt: None,
                conversation_prompt: None,
            }),
            ""
        );
    }
}
