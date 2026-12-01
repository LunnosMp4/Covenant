//! Markdown parsing and egui layout for the chat transcript.
//!
//! The Electron renderer uses remark/rehype (GFM + math + KaTeX). This module
//! implements the subset the assistant actually emits — paragraphs, headings,
//! lists, blockquotes, fenced code, GFM tables, rules, links, emphasis, inline
//! code and `$…$` / `$$…$$` math — and lays it out with the transcript's exact
//! type scale. Unknown constructs degrade to their literal text instead of
//! being dropped.

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId};

use crate::theme::UiTheme;

#[derive(Debug, Clone, PartialEq)]
pub enum Inline {
    Text(String),
    Bold(Vec<Inline>),
    Italic(Vec<Inline>),
    Strike(Vec<Inline>),
    Code(String),
    Link { text: Vec<Inline>, url: String },
    Math(String),
    SoftBreak,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Paragraph(Vec<Inline>),
    Heading { level: u8, runs: Vec<Inline> },
    Code { language: String, code: String },
    List { ordered: bool, items: Vec<Vec<Block>> },
    Quote(Vec<Block>),
    Table { headers: Vec<String>, rows: Vec<Vec<String>> },
    Rule,
    Math(String),
}

/// Parses a Markdown document into top-level blocks. Fenced blocks are kept
/// verbatim; the parser is line-oriented and tolerant of partial streaming.
pub fn parse_markdown(input: &str) -> Vec<Block> {
    let lines: Vec<&str> = input.split('\n').collect();
    let mut blocks = Vec::new();
    let mut index = 0;

    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            index += 1;
            continue;
        }

        // Fenced code (``` or ~~~), closed or still streaming.
        if let Some((fence_char, fence_len)) = opening_fence(trimmed) {
            let language = trimmed[fence_len..].trim().to_string();
            let mut code = String::new();
            index += 1;
            while index < lines.len() {
                let candidate = lines[index].trim();
                if is_closing_fence(candidate, fence_char, fence_len) {
                    index += 1;
                    break;
                }
                if !code.is_empty() {
                    code.push('\n');
                }
                code.push_str(lines[index]);
                index += 1;
            }
            blocks.push(Block::Code { language, code });
            continue;
        }

        if trimmed == "$$" {
            let mut math = String::new();
            index += 1;
            while index < lines.len() && lines[index].trim() != "$$" {
                if !math.is_empty() {
                    math.push('\n');
                }
                math.push_str(lines[index]);
                index += 1;
            }
            index += 1;
            blocks.push(Block::Math(math));
            continue;
        }

        if let Some((level, rest)) = heading(trimmed) {
            blocks.push(Block::Heading {
                level,
                runs: parse_inline(rest),
            });
            index += 1;
            continue;
        }

        if is_rule(trimmed) {
            blocks.push(Block::Rule);
            index += 1;
            continue;
        }

        if trimmed.starts_with('>') {
            let mut quote_lines = Vec::new();
            while index < lines.len() {
                let candidate = lines[index].trim_start();
                if let Some(rest) = candidate.strip_prefix('>') {
                    quote_lines.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                    index += 1;
                } else {
                    break;
                }
            }
            blocks.push(Block::Quote(parse_markdown(&quote_lines.join("\n"))));
            continue;
        }

        if let Some((ordered, _)) = list_marker(trimmed) {
            let mut items: Vec<Vec<Block>> = Vec::new();
            while index < lines.len() {
                let candidate = lines[index];
                let candidate_trimmed = candidate.trim_start();
                let Some((candidate_ordered, marker_len)) = list_marker(candidate_trimmed) else {
                    if candidate_trimmed.is_empty() || !candidate.starts_with("  ") {
                        break;
                    }
                    // Continuation of the current item.
                    if let Some(last) = items.last_mut() {
                        let text = candidate.trim();
                        if !text.is_empty() {
                            last.push(Block::Paragraph(parse_inline(text)));
                        }
                    }
                    index += 1;
                    continue;
                };
                if candidate_ordered != ordered {
                    break;
                }
                let text = candidate_trimmed[marker_len..].trim_start();
                items.push(vec![Block::Paragraph(parse_inline(text))]);
                index += 1;
            }
            blocks.push(Block::List { ordered, items });
            continue;
        }

        // GFM table: a header row followed by a separator row.
        if trimmed.contains('|') && index + 1 < lines.len() {
            let separator = lines[index + 1].trim();
            if is_table_separator(separator) {
                let headers = split_table_row(trimmed);
                let mut rows = Vec::new();
                index += 2;
                while index < lines.len() {
                    let row = lines[index].trim();
                    if row.is_empty() || !row.contains('|') {
                        break;
                    }
                    rows.push(split_table_row(row));
                    index += 1;
                }
                blocks.push(Block::Table { headers, rows });
                continue;
            }
        }

        // Paragraph: consecutive non-special lines.
        let mut paragraph = String::new();
        while index < lines.len() {
            let candidate = lines[index];
            let candidate_trimmed = candidate.trim();
            if candidate_trimmed.is_empty()
                || opening_fence(candidate_trimmed).is_some()
                || candidate_trimmed == "$$"
                || heading(candidate_trimmed).is_some()
                || is_rule(candidate_trimmed)
                || candidate_trimmed.starts_with('>')
                || list_marker(candidate_trimmed).is_some()
            {
                break;
            }
            if !paragraph.is_empty() {
                paragraph.push(' ');
            }
            paragraph.push_str(candidate_trimmed);
            index += 1;
        }
        if !paragraph.is_empty() {
            blocks.push(Block::Paragraph(parse_inline(&paragraph)));
        }
    }

    blocks
}

fn opening_fence(line: &str) -> Option<(char, usize)> {
    let ch = line.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = line.chars().take_while(|candidate| *candidate == ch).count();
    (count >= 3).then_some((ch, count))
}

fn is_closing_fence(line: &str, fence_char: char, fence_len: usize) -> bool {
    let count = line.chars().take_while(|ch| *ch == fence_char).count();
    count >= fence_len && line[count..].trim().is_empty()
}

fn heading(line: &str) -> Option<(u8, &str)> {
    let hashes = line.chars().take_while(|ch| *ch == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &line[hashes..];
    rest.strip_prefix(' ').map(|text| (hashes as u8, text.trim()))
}

fn is_rule(line: &str) -> bool {
    let compact: String = line.chars().filter(|ch| !ch.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.chars().all(|ch| ch == '-')
            || compact.chars().all(|ch| ch == '*')
            || compact.chars().all(|ch| ch == '_'))
}

fn list_marker(line: &str) -> Option<(bool, usize)> {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    if indent > 6 {
        return None;
    }
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            if !rest.is_empty() {
                return Some((false, marker.len()));
            }
        }
    }
    let digits = trimmed.chars().take_while(|ch| ch.is_ascii_digit()).count();
    if digits > 0 && digits <= 9 {
        let rest = &trimmed[digits..];
        if let Some(after) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            if !after.is_empty() {
                return Some((true, digits + 2));
            }
        }
    }
    None
}

fn is_table_separator(line: &str) -> bool {
    if !line.contains('-') {
        return false;
    }
    split_table_row(line).iter().all(|cell| {
        let cell = cell.trim().trim_matches(':');
        !cell.is_empty() && cell.chars().all(|ch| ch == '-')
    })
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim().trim_matches('|');
    trimmed.split('|').map(|cell| cell.trim().to_string()).collect()
}

/// Parses inline Markdown into runs. Handles `**`/`__`, `*`/`_`, `~~`, code
/// spans, links, images (rendered as their alt text) and `$…$`.
pub fn parse_inline(input: &str) -> Vec<Inline> {
    let mut runs = Vec::new();
    let mut text = String::new();
    let mut chars = input.char_indices().peekable();

    while let Some((index, ch)) = chars.next() {
        match ch {
            '`' => {
                if !text.is_empty() {
                    runs.push(Inline::Text(std::mem::take(&mut text)));
                }
                let mut code = String::new();
                let mut closed = false;
                while let Some((_, next)) = chars.next() {
                    if next == '`' {
                        closed = true;
                        break;
                    }
                    code.push(next);
                }
                if closed {
                    runs.push(Inline::Code(code));
                } else {
                    runs.push(Inline::Text(format!("`{code}")));
                }
            }
            '$' => {
                // Inline math only when a closing `$` exists on the same line.
                let rest = &input[index + 1..];
                if let Some(end) = rest.find('$') {
                    let inner = &rest[..end];
                    if !inner.trim().is_empty()
                        && !inner.contains('\n')
                        && !inner.starts_with(char::is_whitespace)
                        && !inner.ends_with(char::is_whitespace)
                    {
                        if !text.is_empty() {
                            runs.push(Inline::Text(std::mem::take(&mut text)));
                        }
                        runs.push(Inline::Math(rest[..end].to_string()));
                        for _ in 0..end + 1 {
                            chars.next();
                        }
                        continue;
                    }
                }
                text.push('$');
            }
            '*' | '_' => {
                let double = chars.peek().map(|(_, next)| *next == ch).unwrap_or(false);
                if double {
                    chars.next();
                    let delimiter = if ch == '*' { "**" } else { "__" };
                    if let Some(end) = input[index + 2..].find(delimiter) {
                        if !text.is_empty() {
                            runs.push(Inline::Text(std::mem::take(&mut text)));
                        }
                        let inner = &input[index + 2..index + 2 + end];
                        runs.push(Inline::Bold(parse_inline(inner)));
                        for _ in 0..end + 2 {
                            chars.next();
                        }
                        continue;
                    }
                    text.push(ch);
                    text.push(ch);
                } else if let Some(end) = input[index + 1..].find(ch) {
                    if end > 0 {
                        if !text.is_empty() {
                            runs.push(Inline::Text(std::mem::take(&mut text)));
                        }
                        let inner = &input[index + 1..index + 1 + end];
                        runs.push(Inline::Italic(parse_inline(inner)));
                        for _ in 0..end + 1 {
                            chars.next();
                        }
                        continue;
                    }
                    text.push(ch);
                } else {
                    text.push(ch);
                }
            }
            '~' if chars.peek().map(|(_, next)| *next == '~').unwrap_or(false) => {
                chars.next();
                if let Some(end) = input[index + 2..].find("~~") {
                    if !text.is_empty() {
                        runs.push(Inline::Text(std::mem::take(&mut text)));
                    }
                    let inner = &input[index + 2..index + 2 + end];
                    runs.push(Inline::Strike(parse_inline(inner)));
                    for _ in 0..end + 2 {
                        chars.next();
                    }
                    continue;
                }
                text.push_str("~~");
            }
            '[' => {
                // Link `[label](url)` or image `![alt](url)`.
                if let Some((label, url, consumed)) = parse_link(&input[index..]) {
                    if !text.is_empty() {
                        runs.push(Inline::Text(std::mem::take(&mut text)));
                    }
                    runs.push(Inline::Link {
                        text: parse_inline(&label),
                        url,
                    });
                    for _ in 0..consumed.saturating_sub(1) {
                        chars.next();
                    }
                    continue;
                }
                text.push('[');
            }
            _ => text.push(ch),
        }
    }
    if !text.is_empty() {
        runs.push(Inline::Text(text));
    }
    runs
}

fn parse_link(input: &str) -> Option<(String, String, usize)> {
    let close = input.find(']')?;
    if !input[close..].starts_with("](") {
        return None;
    }
    let rest = &input[close + 2..];
    let url_end = rest.find(')')?;
    let label = input[1..close].to_string();
    let url = rest[..url_end].trim().to_string();
    if url.is_empty() {
        return None;
    }
    Some((label, url, close + 2 + url_end + 1))
}

/// Plain-text rendering used for copy, search and previews.
pub fn inline_plain(runs: &[Inline]) -> String {
    let mut out = String::new();
    for run in runs {
        match run {
            Inline::Text(text) => out.push_str(text),
            Inline::Bold(inner) | Inline::Italic(inner) | Inline::Strike(inner) => {
                out.push_str(&inline_plain(inner));
            }
            Inline::Code(text) => out.push_str(text),
            Inline::Link { text, .. } => out.push_str(&inline_plain(text)),
            Inline::Math(text) => {
                out.push('$');
                out.push_str(text);
                out.push('$');
            }
            Inline::SoftBreak => out.push('\n'),
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
pub struct MarkdownStyle {
    pub body_size: f32,
    pub code_size: f32,
    pub body: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub code_bg: Color32,
    pub code_fg: Color32,
    pub rule: Color32,
}

impl MarkdownStyle {
    pub fn from_theme(theme: &UiTheme) -> Self {
        Self {
            body_size: 13.0,
            code_size: 12.0,
            body: theme.assistant_text,
            muted: theme.meta_text,
            accent: theme.accent,
            code_bg: theme.n950(),
            code_fg: theme.n300(),
            rule: theme.assistant_border,
        }
    }
}

/// Builds an egui layout job for a paragraph-like run list. Line height follows
/// the 1.625 chat rhythm; headings use their own scale.
fn push_runs(
    job: &mut LayoutJob,
    runs: &[Inline],
    style: &MarkdownStyle,
    size: f32,
    color: Color32,
    weight_bold: bool,
    weight_italic: bool,
    strike: bool,
) {
    for run in runs {
        match run {
            Inline::Text(text) => {
                job.append(
                    text,
                    0.0,
                    TextFormat {
                        font_id: FontId::proportional(size),
                        color,
                        italics: weight_italic,
                        underline: egui::Stroke::NONE,
                        strikethrough: if strike {
                            egui::Stroke::new(1.0, color)
                        } else {
                            egui::Stroke::NONE
                        },
                        ..Default::default()
                    },
                );
            }
            Inline::Bold(inner) => push_runs(job, inner, style, size, color, true, weight_italic, strike),
            Inline::Italic(inner) => push_runs(job, inner, style, size, color, weight_bold, true, strike),
            Inline::Strike(inner) => push_runs(job, inner, style, size, color, weight_bold, weight_italic, true),
            Inline::Code(text) => job.append(
                text,
                0.0,
                TextFormat {
                    font_id: FontId::monospace(style.code_size),
                    color: style.code_fg,
                    background: style.code_bg,
                    ..Default::default()
                },
            ),
            Inline::Link { text, .. } => {
                let first_section = job.sections.len();
                push_runs(job, text, style, size, style.accent, weight_bold, weight_italic, strike);
                for section in &mut job.sections[first_section..] {
                    section.format.underline = egui::Stroke::new(1.0, style.accent);
                }
            }
            Inline::Math(text) => job.append(
                text,
                0.0,
                TextFormat {
                    font_id: FontId::monospace(style.code_size),
                    color: style.body,
                    italics: true,
                    ..Default::default()
                },
            ),
            Inline::SoftBreak => job.append(
                "\n",
                0.0,
                TextFormat {
                    font_id: FontId::proportional(size),
                    color,
                    ..Default::default()
                },
            ),
        }
    }
    let _ = weight_bold;
}

pub fn layout_block(block: &Block, style: &MarkdownStyle, max_width: f32) -> Option<LayoutJob> {
    let mut job = LayoutJob::default();
    job.wrap.max_width = max_width;
    job.wrap.break_anywhere = false;
    match block {
        Block::Paragraph(runs) => {
            push_runs(&mut job, runs, style, style.body_size, style.body, false, false, false);
        }
        Block::Heading { level, runs } => {
            let (size, top) = match level {
                1 => (18.0, 12.0),
                2 => (16.0, 10.0),
                3 => (15.0, 8.0),
                _ => (13.0, 6.0),
            };
            job.append(
                "\n",
                0.0,
                TextFormat {
                    font_id: FontId::proportional(top),
                    color: style.body,
                    ..Default::default()
                },
            );
            push_runs(&mut job, runs, style, size, style.body, true, false, false);
        }
        Block::Code { code, .. } => {
            job.append(
                code,
                0.0,
                TextFormat {
                    font_id: FontId::monospace(style.code_size),
                    color: style.code_fg,
                    background: style.code_bg,
                    ..Default::default()
                },
            );
        }
        Block::Math(math) => {
            job.append(
                math,
                0.0,
                TextFormat {
                    font_id: FontId::monospace(style.code_size + 1.0),
                    color: style.body,
                    italics: true,
                    background: style.code_bg,
                    ..Default::default()
                },
            );
        }
        Block::List { ordered, items } => {
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    job.append("\n", 0.0, TextFormat::simple(FontId::proportional(3.0), style.body));
                }
                let marker = if *ordered {
                    format!("{}. ", index + 1)
                } else {
                    "•  ".to_string()
                };
                job.append(
                    &marker,
                    0.0,
                    TextFormat {
                        font_id: FontId::proportional(style.body_size),
                        color: style.muted,
                        ..Default::default()
                    },
                );
                for part in item {
                    if let Block::Paragraph(runs) = part {
                        push_runs(&mut job, runs, style, style.body_size, style.body, false, false, false);
                    }
                }
            }
        }
        Block::Quote(inner) => {
            job.append(
                "│ ",
                0.0,
                TextFormat {
                    font_id: FontId::proportional(style.body_size),
                    color: style.muted,
                    ..Default::default()
                },
            );
            for part in inner {
                if let Block::Paragraph(runs) = part {
                    push_runs(&mut job, runs, style, style.body_size, style.muted, false, false, false);
                }
            }
        }
        Block::Table { headers, rows } => {
            job.append(
                &headers.join("   "),
                0.0,
                TextFormat {
                    font_id: FontId::monospace(style.code_size),
                    color: style.body,
                    ..Default::default()
                },
            );
            for row in rows {
                job.append(
                    &format!("\n{}", row.join("   ")),
                    0.0,
                    TextFormat {
                        font_id: FontId::monospace(style.code_size),
                        color: style.body,
                        ..Default::default()
                    },
                );
            }
        }
        Block::Rule => {
            job.append(
                "────────",
                0.0,
                TextFormat {
                    font_id: FontId::proportional(style.body_size),
                    color: style.rule,
                    ..Default::default()
                },
            );
        }
    }
    job.wrap.max_width = max_width;
    if job.text.is_empty() {
        None
    } else {
        Some(job)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(blocks: &[Block]) -> String {
        let mut out = String::new();
        for block in blocks {
            match block {
                Block::Paragraph(runs) => out.push_str(&inline_plain(runs)),
                Block::Heading { runs, .. } => out.push_str(&inline_plain(runs)),
                Block::Code { code, .. } => out.push_str(code),
                Block::List { items, .. } => {
                    for item in items {
                        out.push_str(&plain(item));
                        out.push('\n');
                    }
                }
                Block::Quote(inner) => out.push_str(&plain(inner)),
                Block::Table { headers, rows } => {
                    out.push_str(&headers.join("|"));
                    for row in rows {
                        out.push('\n');
                        out.push_str(&row.join("|"));
                    }
                }
                Block::Rule => out.push_str("---"),
                Block::Math(math) => out.push_str(math),
            }
        }
        out
    }

    #[test]
    fn parses_headings_paragraphs_and_rules() {
        let blocks = parse_markdown("# Title\n\nHello **world**.\n\n---");
        assert_eq!(blocks.len(), 3);
        assert!(matches!(blocks[0], Block::Heading { level: 1, .. }));
        assert_eq!(plain(&blocks), "TitleHello world.---");
    }

    #[test]
    fn fenced_code_keeps_inner_markdown_verbatim() {
        let blocks = parse_markdown("```ts\nconst a = **1**;\n\nconst b = 2;\n```\nafter");
        assert_eq!(blocks.len(), 2);
        match &blocks[0] {
            Block::Code { language, code } => {
                assert_eq!(language, "ts");
                assert!(code.contains("**1**"));
                assert!(code.contains("\n\n"));
            }
            _ => panic!("expected code"),
        }
        assert_eq!(plain(&blocks[1..]), "after");
    }

    #[test]
    fn streaming_fence_is_kept_as_code() {
        let blocks = parse_markdown("```rs\nfn main() {");
        match &blocks[0] {
            Block::Code { code, .. } => assert_eq!(code, "fn main() {"),
            _ => panic!("expected code"),
        }
    }

    #[test]
    fn lists_and_quotes() {
        let blocks = parse_markdown("- one\n- two **bold**\n\n> quoted\n> lines");
        assert!(matches!(blocks[0], Block::List { ordered: false, .. }));
        assert_eq!(plain(&blocks[0..1]), "one\ntwo bold\n");
        match &blocks[1] {
            Block::Quote(inner) => assert_eq!(plain(inner), "quoted lines"),
            _ => panic!("expected quote"),
        }
    }

    #[test]
    fn ordered_lists_are_distinct() {
        let blocks = parse_markdown("1. first\n2. second");
        match &blocks[0] {
            Block::List { ordered, items } => {
                assert!(ordered);
                assert_eq!(items.len(), 2);
            }
            _ => panic!("expected list"),
        }
    }

    #[test]
    fn gfm_table() {
        let blocks = parse_markdown("| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |");
        match &blocks[0] {
            Block::Table { headers, rows } => {
                assert_eq!(headers, &["a".to_string(), "b".to_string()]);
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[1], vec!["3".to_string(), "4".to_string()]);
            }
            _ => panic!("expected table"),
        }
    }

    #[test]
    fn inline_emphasis_code_links_math() {
        let runs = parse_inline("a **b** *c* ~~d~~ `e` [f](https://x.y) $g$");
        assert_eq!(inline_plain(&runs), "a b c d e f $g$");
        assert!(runs.iter().any(|run| matches!(run, Inline::Bold(_))));
        assert!(runs.iter().any(|run| matches!(run, Inline::Italic(_))));
        assert!(runs.iter().any(|run| matches!(run, Inline::Strike(_))));
        assert!(runs.iter().any(|run| matches!(run, Inline::Code(_))));
        assert!(runs.iter().any(|run| matches!(run, Inline::Link { .. })));
        assert!(runs.iter().any(|run| matches!(run, Inline::Math(_))));
    }

    #[test]
    fn unterminated_inline_markers_stay_literal() {
        assert_eq!(inline_plain(&parse_inline("a **b")), "a **b");
        assert_eq!(inline_plain(&parse_inline("`code")), "`code");
        assert_eq!(inline_plain(&parse_inline("$5 and $6")), "$5 and $6");
    }

    #[test]
    fn display_math_block() {
        let blocks = parse_markdown("$$\na = b\n$$");
        assert!(matches!(&blocks[0], Block::Math(math) if math == "a = b"));
    }

    #[test]
    fn layout_produces_text_and_wraps() {
        let theme = UiTheme::default();
        let style = MarkdownStyle::from_theme(&theme);
        let blocks = parse_markdown("# Hi\n\nSome `code` and a [link](https://x.y).");
        let jobs: Vec<LayoutJob> = blocks
            .iter()
            .filter_map(|block| layout_block(block, &style, 320.0))
            .collect();
        assert_eq!(jobs.len(), 2);
        assert!(jobs[0].text.contains("Hi"));
        assert!(jobs[1].text.contains("code"));
        assert_eq!(jobs[1].wrap.max_width, 320.0);
    }
}
