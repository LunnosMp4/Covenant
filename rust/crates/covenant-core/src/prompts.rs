//! Prompt building, ported from `src/main/openai/messages.ts`,
//! `src/main/ui/guidance.ts`, `src/shared/terminal/tools.ts`,
//! `src/shared/notes/prompts.ts`, `src/main/notes/recap.ts` and
//! `src/renderer/src/terminal/terminalContext.ts`.
//!
//! Every template below is **verbatim**: these strings are what the model sees,
//! so a stray space changes behaviour. They are the normative copy from
//! `docs/rust-port/02-business-core-audit.md` §5.3.

use serde_json::{json, Value};

use crate::chat::{ChatMessageImage, ChatRole};
use crate::notes::{
    chunk_transcript, MAX_NOTE_AI_CONTENT_CHARS, MAX_NOTE_AI_TARGET_CHARS,
    MAX_NOTE_AI_TRANSCRIPT_CHARS, RECAP_PARTIAL_CHUNK_CHARS,
};
use crate::terminal::TerminalSessionState;
use crate::ui::{describe_ui_spec, UiPart};

pub use crate::text::truncate_middle;

/// Base system instructions (`COVENANT_INSTRUCTIONS`).
pub const COVENANT_INSTRUCTIONS: &str = "You are Covenant, a helpful, concise AI assistant integrated into a user's operating system. Keep your answers brief and to the point.";

/// Terminal tool instructions, joined with `\n` in the source.
pub const TERMINAL_TOOL_INSTRUCTIONS: &str =
    "You have direct access to the user's live terminal session.
- Use terminal_get_state and terminal_read to inspect the shell before guessing.
- Use terminal_run to execute a single-line command. The user must approve it first.
- Prefer safe, reversible commands. Explain destructive commands before proposing them.
- Never claim a command succeeded unless the tool result confirms it.";

/// Note assistant instructions (`NOTE_AI_INSTRUCTIONS`).
pub const NOTE_AI_INSTRUCTIONS: &str =
    "You are Covenant's note assistant. You help the user write, edit, summarize and reason about their notes. Return clean Markdown. Be concise unless the user asks for depth. Never invent facts that are not in the note or the user request.";

/// Meeting recap instructions (`buildMeetingRecapInstructions`).
pub const MEETING_RECAP_INSTRUCTIONS: &str = "You are Covenant's meeting analyst. You turn raw meeting transcripts into accurate, useful recaps. Only use information that appears in the transcript. Mark uncertain items as uncertain. Never invent attendees, owners, dates or decisions. Return Markdown only, starting with a single H1 title.";

/// System prompt of the partial-summary pass in `recap.ts`.
pub const PARTIAL_SUMMARY_INSTRUCTIONS: &str = "You summarize meeting transcripts faithfully. Use Markdown bullets and preserve names, numbers, decisions and action items.";

/// OCR prompt (`src/main/paste/ocr.ts`).
pub const OCR_PROMPT: &str = "Extract all readable text from this image. Return only the extracted text, preserving line breaks, with no commentary. If there is no text, return an empty string.";

/// Recap calls run at this temperature (`responseParams` in `recap.ts`).
pub const RECAP_TEMPERATURE: f64 = 0.3;
/// Synthesis chunks are re-cut at this size (`TRANSCRIPT_CHUNK_CHARS`).
pub const TRANSCRIPT_CHUNK_CHARS: usize = 120_000;

/// `UI_GUIDANCE` — injected whenever generative UI is enabled.
pub const UI_GUIDANCE: &str = r#"Visual answers:
- You can publish a visual answer with render_ui (declarative) or render_generated (a bespoke sandboxed layout). Call the tool yourself; never ask whether the user wants a chart, and never ask which type. Choose from the question.
- Use a visual when the shape of the data is the answer: change over time (line or area), magnitude comparison (bar), parts of one whole (pie or donut), a few headline numbers (Metric), a matrix of attributes (Compare), or a bespoke composition. Keep two numbers, plain prose, and tiny static tables in Markdown.
- Call the visual tool BEFORE writing the closing explanation. Do not repeat the visual's values in your text; add at most a sentence or two of interpretation, or none at all.
- Preserve the facts exactly: same values, same order, same units. Use null for missing data (never 0). Percent form values are 0-100. Do not invent categories or smooth over gaps.
- Native specs are a bounded tree of known nodes: Stack { children, gap }, Text { text, tone }, Metric { items }, Chart, Table { columns, rows }, Compare { options, criteria }, Actions { prompts }, Timeline { items }, Generated. Max 24 nodes, depth 6, 48 categories, 4 series. Every node is { type, props }; Stack children are node ids.
- Chart props: title, kind (line|area|bar|pie|donut), categories[], series[{ label, values, as?, axis? }], unit, description, stacked, highlight, valueFormat (number|percent|compact), zoom, height. A series may set as line|bar|area to mix forms in one plot, and axis right to use a second scale. A pie/donut has exactly one non-negative series.
- Metric item props: label, value, unit, format, hint, delta { value, sentiment, suffix }, sparkline[] (recent history, 2-32 points, null for gaps). Add a sparkline whenever the number has a trend behind it.
- Table props include rowAction { label, prompt } to offer one follow-up per row; {row} and {row.N} interpolate cells and {index} is the row number.
- Timeline props: title, caption, variant (timeline|steps), items[{ label, meta, detail, state: done|current|todo }]. Use it for plans, runbooks and sequences instead of a numbered list.
- Actions prompts are follow-up questions the user can send with one click. Use them only when a genuinely useful next step exists.
- Prefer render_generated only when the visual needs a coordinated composition, a chart type the native nodes do not cover, custom SVG, or local interaction. Compose a compact visual answer, not a miniature website: at most two charts, one KPI row, one control row. It must include a readable fallback and every value it shows.
- Generated surfaces compose the kit, they do not invent a design: build the DOM with Covenant.ui (surface, stack, section, card, grid, split, row, heading, text, caption, label, metricRow, kpi, badge, callout, list, table, actions, button, input, select, toggle, field, chartSlot, divider). Use .cv-* classes when writing HTML directly. Never hand-roll a look that duplicates a kit component.
- Generated CSS is layout-only: display, flex/grid, gap, width/height, margin, padding, order, align/justify, overflow. Colours, type, borders, radii, shadows, transforms, transitions and animations are rejected — they come from the theme. Do not set position: absolute/fixed/sticky; lay out in normal flow.
- Generated charts use Covenant.chart(el, data) with the same semantic contract as the Chart node (title, kind, categories, series, unit, valueFormat, highlight, zoom, height); never pass ECharts options. Give it a cv-chart slot and let the host theme it.
- Generated surfaces run isolated with no network, storage, filesystem or tool access. CSS must use var(--token) for anything the kit exposes. Never let a visual execute tools or send messages by itself: Covenant.submit only proposes values and needs the user's click.
- A visual must still make sense if it fails: its data is always available as readable text."#;

/// Terminal preamble header (`buildTerminalContext`).
pub const TERMINAL_CONTEXT_PREAMBLE: &str =
    "You are Covenant, an AI assistant embedded directly inside the user's terminal.
Help with shell commands, debugging, and system tasks. Be concise and concrete.
Rely on the terminal context below; never fabricate command output.
Prefer safe, reversible commands and clearly flag anything destructive.";

/// Terminal output kept in the preamble, counted from the tail.
pub const MAX_TERMINAL_CONTEXT_CHARS: usize = 6_000;

/// Note actions raised by the toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoteAiAction {
    Chat,
    Rewrite,
    Summarize,
    Shorten,
    Expand,
    Fix,
    Bullets,
    Translate,
    ActionItems,
    Continue,
    Outline,
}

impl NoteAiAction {
    pub const ALL: [NoteAiAction; 11] = [
        NoteAiAction::Chat,
        NoteAiAction::Rewrite,
        NoteAiAction::Summarize,
        NoteAiAction::Shorten,
        NoteAiAction::Expand,
        NoteAiAction::Fix,
        NoteAiAction::Bullets,
        NoteAiAction::Translate,
        NoteAiAction::ActionItems,
        NoteAiAction::Continue,
        NoteAiAction::Outline,
    ];

    /// The persisted action id.
    pub const fn as_str(self) -> &'static str {
        match self {
            NoteAiAction::Chat => "chat",
            NoteAiAction::Rewrite => "rewrite",
            NoteAiAction::Summarize => "summarize",
            NoteAiAction::Shorten => "shorten",
            NoteAiAction::Expand => "expand",
            NoteAiAction::Fix => "fix",
            NoteAiAction::Bullets => "bullets",
            NoteAiAction::Translate => "translate",
            NoteAiAction::ActionItems => "action-items",
            NoteAiAction::Continue => "continue",
            NoteAiAction::Outline => "outline",
        }
    }

    /// Unknown ids fall back to `chat`, like the renderer's union narrows.
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("rewrite") => NoteAiAction::Rewrite,
            Some("summarize") => NoteAiAction::Summarize,
            Some("shorten") => NoteAiAction::Shorten,
            Some("expand") => NoteAiAction::Expand,
            Some("fix") => NoteAiAction::Fix,
            Some("bullets") => NoteAiAction::Bullets,
            Some("translate") => NoteAiAction::Translate,
            Some("action-items") => NoteAiAction::ActionItems,
            Some("continue") => NoteAiAction::Continue,
            Some("outline") => NoteAiAction::Outline,
            _ => NoteAiAction::Chat,
        }
    }

    /// `ACTION_INSTRUCTIONS[action]`; `None` for `chat`, which has its own shape.
    pub const fn instruction(self) -> Option<&'static str> {
        match self {
            NoteAiAction::Chat => None,
            NoteAiAction::Rewrite => Some("Rewrite the selected text so it is clearer and better structured. Preserve the meaning, facts and tone. Return only the rewritten text."),
            NoteAiAction::Summarize => Some("Summarize the following content into a concise Markdown summary with the most important points. Return only the summary."),
            NoteAiAction::Shorten => Some("Make the following text shorter and tighter while preserving every important fact. Return only the shortened text."),
            NoteAiAction::Expand => Some("Expand the following text with useful detail and examples that are consistent with the existing content. Return only the expanded text."),
            NoteAiAction::Fix => Some("Fix spelling, grammar and punctuation in the following text. Preserve the meaning and formatting. Return only the corrected text."),
            NoteAiAction::Bullets => Some("Convert the following content into a clean Markdown bullet list. Return only the list."),
            NoteAiAction::Translate => Some("Translate the following content into English. If it is already English, translate it into French. Return only the translation."),
            NoteAiAction::ActionItems => Some("Extract action items from the following content. Return a Markdown checklist with owners or deadlines when they are explicitly mentioned. Do not invent owners or dates."),
            NoteAiAction::Continue => Some("Continue writing the note naturally from where it ends. Match the existing style and do not repeat what is already written. Return only the continuation."),
            NoteAiAction::Outline => Some("Create a clear Markdown outline for the following content. Return only the outline."),
        }
    }
}

/// `buildResponseParams`: base instructions plus the global instructions.
pub fn build_instructions(global_instructions: Option<&str>) -> String {
    match global_instructions
        .map(str::trim)
        .filter(|instructions| !instructions.is_empty())
    {
        Some(global) => format!("{COVENANT_INSTRUCTIONS}\n\n{global}"),
        None => COVENANT_INSTRUCTIONS.to_string(),
    }
}

/// Appends the terminal instructions to whatever instructions are already set
/// (`ipc/chat.ts` uses `` `${base}\n\n${TERMINAL_TOOL_INSTRUCTIONS}`.trim() ``).
pub fn with_terminal_instructions(instructions: &str) -> String {
    format!("{instructions}\n\n{TERMINAL_TOOL_INSTRUCTIONS}")
        .trim()
        .to_string()
}

/// Appends `UI_GUIDANCE` when generative UI is enabled and it is not already there.
pub fn with_ui_guidance(instructions: &str) -> String {
    if instructions.contains(UI_GUIDANCE) {
        return instructions.to_string();
    }
    format!("{instructions}\n\n{UI_GUIDANCE}")
        .trim()
        .to_string()
}

/// One turn handed to `build_request_messages`.
#[derive(Debug, Clone)]
pub struct RequestMessage<'a> {
    pub role: ChatRole,
    pub content: &'a str,
    pub images: &'a [ChatMessageImage],
    pub parts: &'a [UiPart],
}

impl<'a> RequestMessage<'a> {
    pub fn text(role: ChatRole, content: &'a str) -> Self {
        Self {
            role,
            content,
            images: &[],
            parts: &[],
        }
    }

    /// Text with attachments.
    pub fn with_images(role: ChatRole, content: &'a str, images: &'a [ChatMessageImage]) -> Self {
        Self {
            role,
            content,
            images,
            parts: &[],
        }
    }
}

/// Builds the `requestMessages` array `App.tsx` hands to `chat:ask-covenant`.
///
/// Order: the conversation's own system prompt, then the terminal preamble,
/// then every message. A message with visuals gets a compact `[visual]` block
/// describing the surface so follow-up questions stay grounded; a message with
/// images becomes a content array (`input_text` + one `input_image` per image).
pub fn build_request_messages(
    system_prompt: Option<&str>,
    terminal_context: Option<&str>,
    messages: &[RequestMessage<'_>],
) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(messages.len() + 2);
    if let Some(system_prompt) = system_prompt.filter(|text| !text.trim().is_empty()) {
        out.push(json!({ "role": "system", "content": system_prompt }));
    }
    if let Some(context) = terminal_context.filter(|text| !text.trim().is_empty()) {
        out.push(json!({ "role": "system", "content": context }));
    }
    for message in messages {
        let visual_text = if message.role == ChatRole::Assistant {
            message
                .parts
                .iter()
                .map(|part| describe_ui_spec(&part.surface.spec, None))
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            String::new()
        };
        let text = if visual_text.is_empty() {
            message.content.to_string()
        } else {
            [message.content, &format!("[visual]\n{visual_text}")]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n")
        };
        let content = if message.images.is_empty() {
            Value::String(text)
        } else {
            let mut parts: Vec<Value> = Vec::with_capacity(message.images.len() + 1);
            if !text.is_empty() {
                parts.push(json!({ "type": "input_text", "text": text }));
            }
            for image in message.images {
                parts.push(crate::attachments::to_input_image_part(image));
            }
            Value::Array(parts)
        };
        out.push(json!({ "role": message.role.as_str(), "content": content }));
    }
    out
}

/// `buildTerminalContext` — the developer/system preamble for a linked PTY.
pub fn build_terminal_context(state: Option<&TerminalSessionState>, output: &str) -> String {
    let mut lines: Vec<String> = vec![TERMINAL_CONTEXT_PREAMBLE.to_string()];
    if let Some(state) = state {
        let context = [
            format!("- Shell: {}", state.shell),
            format!(
                "- Working directory: {}",
                if state.cwd.is_empty() {
                    "(unknown)"
                } else {
                    &state.cwd
                }
            ),
            format!(
                "- Last command: {}",
                state.last_command.as_deref().unwrap_or("(none)")
            ),
            format!(
                "- Last exit code: {}",
                state
                    .last_exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "(unknown)".to_string())
            ),
            format!(
                "- Currently running: {}",
                if state.running { "yes" } else { "no" }
            ),
        ];
        lines.push(String::new());
        lines.push("Terminal context:".to_string());
        lines.extend(context);
    } else {
        // Keep "Terminal context:" absent when there is no session, but the
        // preamble above still mentioned the terminal.
    }
    let trimmed = output.trim();
    if !trimmed.is_empty() {
        let chars: Vec<char> = trimmed.chars().collect();
        let bounded: String = if chars.len() > MAX_TERMINAL_CONTEXT_CHARS {
            chars[chars.len() - MAX_TERMINAL_CONTEXT_CHARS..]
                .iter()
                .collect()
        } else {
            trimmed.to_string()
        };
        lines.push(String::new());
        lines.push("Recent terminal output:".to_string());
        lines.push("```".to_string());
        lines.push(bounded);
        lines.push("```".to_string());
    }
    lines.join("\n")
}

/// One prior turn of a note conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteChatTurn {
    pub role: NoteChatRole,
    pub content: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteChatRole {
    User,
    Assistant,
}

impl NoteChatRole {
    /// `message.role === 'assistant' ? 'Assistant' : 'User'`.
    pub const fn label(self) -> &'static str {
        match self {
            NoteChatRole::User => "User",
            NoteChatRole::Assistant => "Assistant",
        }
    }
}

/// Everything `buildNoteAiInput` reads off a note plus the request.
#[derive(Debug, Clone)]
pub struct NoteAiRequest<'a> {
    pub action: NoteAiAction,
    /// `noteTitle`/`note.title`; blank falls back to `Untitled note`.
    pub note_title: &'a str,
    /// `noteContent`/`note.content` (unsaved edits included).
    pub note_content: &'a str,
    /// `note.meeting?.transcript`.
    pub meeting_transcript: Option<&'a str>,
    pub selection: Option<&'a str>,
    pub text: Option<&'a str>,
    pub messages: &'a [NoteChatTurn],
}

impl<'a> NoteAiRequest<'a> {
    pub fn action(action: NoteAiAction, note_title: &'a str, note_content: &'a str) -> Self {
        Self {
            action,
            note_title,
            note_content,
            meeting_transcript: None,
            selection: None,
            text: None,
            messages: &[],
        }
    }
}

/// `noteContext`: title, bounded content, optional bounded transcript.
pub fn note_context(request: &NoteAiRequest<'_>) -> String {
    let title = match request.note_title.trim() {
        "" => "Untitled note",
        title => title,
    };
    let content = truncate_middle(request.note_content.trim(), MAX_NOTE_AI_CONTENT_CHARS);
    let transcript = request.meeting_transcript.unwrap_or("").trim();
    let transcript_section = if transcript.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nMeeting transcript:\n{}",
            truncate_middle(transcript, MAX_NOTE_AI_TRANSCRIPT_CHARS)
        )
    };
    format!(
        "Note title: {title}\n\nNote content:\n{}{transcript_section}",
        if content.is_empty() {
            "(empty)"
        } else {
            &content
        }
    )
}

/// `buildNoteAiInput` — the user-turn input of a note AI call.
pub fn build_notes_prompt(request: &NoteAiRequest<'_>) -> String {
    let context = note_context(request);
    if request.action == NoteAiAction::Chat {
        let history = request
            .messages
            .iter()
            .rev()
            .take(20)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|turn| format!("{}: {}", turn.role.label(), turn.content))
            .collect::<Vec<_>>()
            .join("\n\n");
        let question = request
            .text
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("Help me with this note.");
        let selection_section = match request
            .selection
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            Some(selection) => format!(
                "\n\nSelected text:\n{}",
                truncate_middle(selection, MAX_NOTE_AI_TARGET_CHARS)
            ),
            None => String::new(),
        };
        let history = if history.is_empty() {
            "(new conversation)".to_string()
        } else {
            history
        };
        return format!(
            "{context}\n\nConversation so far:\n{history}\n\nUser: {question}{selection_section}"
        );
    }

    let instruction = request.action.instruction().unwrap_or_default();
    let raw_target = request
        .selection
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .or_else(|| request.text.map(str::trim).filter(|text| !text.is_empty()));
    match raw_target {
        Some(target) => format!(
            "{context}\n\n{instruction}\n\nText:\n{}",
            truncate_middle(target, MAX_NOTE_AI_TARGET_CHARS)
        ),
        None => format!("{context}\n\n{instruction}"),
    }
}

/// `buildMeetingRecapPrompt` — the full one-shot recap request.
pub fn build_recap_prompt(transcript: &str, date_label: &str) -> String {
    format!(
        "Meeting date: {date_label}

Transcript:
{transcript}

Produce this structure:
# <short descriptive meeting title>

## TL;DR
<2-4 sentences>

## Key points
- <important point>

## Decisions
- <decision or \"None recorded\">

## Action items
- [ ] <task — owner/deadline only if explicitly mentioned>

## Open questions
- <question or \"None recorded\">

## Notable quotes
> <short meaningful quote, only if useful>

## Next steps
- <next step>

Keep the recap concise but complete. If the transcript is fragmentary, say so rather than filling gaps."
    )
}

/// `buildPartialSummaryPrompt` — one chunk of a long transcript.
pub fn build_partial_summary_prompt(transcript_chunk: &str, index: usize, total: usize) -> String {
    format!(
        "This is part {} of {total} of a meeting transcript. Summarize this part as detailed Markdown bullet points, preserving decisions, action items, names, numbers and open questions. Return only the summary.\n\nTranscript part:\n{transcript_chunk}",
        index + 1
    )
}

/// `buildSynthesisPrompt` — joins the partial summaries into the final recap.
pub fn build_synthesis_prompt(partial_summaries: &[String], date_label: &str) -> String {
    format!(
        "Combine the following partial meeting summaries into one final recap. Remove duplication, keep all decisions/action items, and do not invent missing information. Start with a single H1 title.\n\nMeeting date: {date_label}\n\nPartial summaries:\n{}",
        partial_summaries.join("\n\n---\n\n")
    )
}

/// The partial-summary pass for a long transcript: one prompt per chunk.
///
/// A transcript that fits in a single chunk is returned as-is by `recap.ts`
/// (`summarizeChunks` short-circuits), so this returns an empty vector and the
/// caller sends the transcript to [`build_recap_prompt`] instead.
pub fn chunk_transcript_prompts(transcript: &str, chunk_chars: usize) -> Vec<String> {
    let chunks = chunk_transcript(transcript, chunk_chars);
    if chunks.len() <= 1 {
        return Vec::new();
    }
    let total = chunks.len();
    chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| build_partial_summary_prompt(chunk, index, total))
        .collect()
}

/// Prompts for the synthesis pass, re-cut at [`TRANSCRIPT_CHUNK_CHARS`].
pub fn synthesis_prompts(joined_summaries: &str, date_label: &str) -> Vec<String> {
    let chunks = chunk_transcript(joined_summaries, TRANSCRIPT_CHUNK_CHARS);
    if chunks.len() <= 1 {
        return vec![build_synthesis_prompt(
            &[joined_summaries.to_string()],
            date_label,
        )];
    }
    let partials: Vec<String> = chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| build_partial_summary_prompt(chunk, index, chunks.len()))
        .collect();
    vec![build_synthesis_prompt(&partials, date_label)]
}

/// `DEFAULT_NOTE_AI_QUESTION`, split out so callers can style the empty state.
pub const DEFAULT_NOTE_AI_QUESTION: &str = "Help me with this note.";
/// Partial-summary chunk size (`PARTIAL_SUMMARY_CHUNK_CHARS`).
pub const PARTIAL_SUMMARY_CHUNK_CHARS: usize = RECAP_PARTIAL_CHUNK_CHARS;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{UiNode, UiNodeType, UiSpec, UiSurface, UiSurfaceStatus};
    use std::collections::BTreeMap;

    #[test]
    fn instructions_match_the_audit_copy() {
        assert_eq!(
            COVENANT_INSTRUCTIONS,
            "You are Covenant, a helpful, concise AI assistant integrated into a user's operating system. Keep your answers brief and to the point."
        );
        assert_eq!(
            TERMINAL_TOOL_INSTRUCTIONS.lines().next(),
            Some("You have direct access to the user's live terminal session.")
        );
        assert_eq!(TERMINAL_TOOL_INSTRUCTIONS.lines().count(), 5);
        assert!(TERMINAL_TOOL_INSTRUCTIONS
            .lines()
            .nth(2)
            .unwrap()
            .starts_with("- Use terminal_run to execute a single-line command."));
        assert!(NOTE_AI_INSTRUCTIONS.starts_with("You are Covenant's note assistant."));
        assert!(MEETING_RECAP_INSTRUCTIONS.ends_with("starting with a single H1 title."));
        assert_eq!(OCR_PROMPT.split(' ').count(), 27);
        assert_eq!(UI_GUIDANCE.lines().count(), 17);
        assert!(UI_GUIDANCE.starts_with("Visual answers:"));
        assert!(UI_GUIDANCE.ends_with("its data is always available as readable text."));
        assert!(UI_GUIDANCE.contains("Covenant.chart(el, data)"));
        assert!(UI_GUIDANCE.contains("null for missing data (never 0)"));
    }

    #[test]
    fn instruction_composition() {
        assert_eq!(build_instructions(None), COVENANT_INSTRUCTIONS);
        assert_eq!(build_instructions(Some("   ")), COVENANT_INSTRUCTIONS);
        assert_eq!(
            build_instructions(Some("Be terse.")),
            format!("{COVENANT_INSTRUCTIONS}\n\nBe terse.")
        );
        let terminal = with_terminal_instructions(COVENANT_INSTRUCTIONS);
        assert!(terminal.ends_with(TERMINAL_TOOL_INSTRUCTIONS));
        assert_eq!(
            with_terminal_instructions(""),
            TERMINAL_TOOL_INSTRUCTIONS.to_string()
        );
        let guided = with_ui_guidance("base");
        assert!(guided.starts_with("base\n\nVisual answers:"));
        assert_eq!(with_ui_guidance(&guided), guided);
    }

    #[test]
    fn note_actions_carry_exact_instructions() {
        assert_eq!(
            NoteAiAction::parse(Some("action-items")),
            NoteAiAction::ActionItems
        );
        assert_eq!(NoteAiAction::parse(Some("nope")), NoteAiAction::Chat);
        assert_eq!(NoteAiAction::parse(None), NoteAiAction::Chat);
        assert_eq!(NoteAiAction::ActionItems.as_str(), "action-items");
        assert_eq!(
            NoteAiAction::Translate.instruction(),
            Some("Translate the following content into English. If it is already English, translate it into French. Return only the translation.")
        );
        assert_eq!(
            NoteAiAction::Continue.instruction(),
            Some("Continue writing the note naturally from where it ends. Match the existing style and do not repeat what is already written. Return only the continuation.")
        );
        assert_eq!(NoteAiAction::Chat.instruction(), None);
        for action in NoteAiAction::ALL {
            assert_eq!(NoteAiAction::parse(Some(action.as_str())), action);
            if action != NoteAiAction::Chat {
                assert!(action.instruction().is_some_and(|text| !text.is_empty()));
            }
        }
        assert_eq!(NoteAiAction::ALL.len(), 11);
    }

    #[test]
    fn note_prompts_follow_the_documented_shape() {
        let mut request =
            NoteAiRequest::action(NoteAiAction::Summarize, "Standup", "  line one\nline two  ");
        request.meeting_transcript = Some("  we shipped the port  ");
        assert_eq!(
            note_context(&request),
            "Note title: Standup\n\nNote content:\nline one\nline two\n\nMeeting transcript:\nwe shipped the port"
        );
        assert_eq!(
            build_notes_prompt(&request),
            "Note title: Standup\n\nNote content:\nline one\nline two\n\nMeeting transcript:\nwe shipped the port\n\nSummarize the following content into a concise Markdown summary with the most important points. Return only the summary."
        );

        let with_selection = NoteAiRequest {
            selection: Some("  the second line  "),
            ..NoteAiRequest::action(NoteAiAction::Rewrite, "Standup", "line one\nline two")
        };
        let prompt = build_notes_prompt(&with_selection);
        assert!(prompt.ends_with(
            "Rewrite the selected text so it is clearer and better structured. Preserve the meaning, facts and tone. Return only the rewritten text.\n\nText:\nthe second line"
        ));

        // Empty note: `(empty)` placeholder and the default title.
        let empty = NoteAiRequest::action(NoteAiAction::Outline, "  ", "   ");
        assert_eq!(
            note_context(&empty),
            "Note title: Untitled note\n\nNote content:\n(empty)"
        );

        // Chat shape with history capped at 20 turns and a default question.
        let turns: Vec<NoteChatTurn> = (0..25)
            .map(|index| NoteChatTurn {
                role: if index % 2 == 0 {
                    NoteChatRole::User
                } else {
                    NoteChatRole::Assistant
                },
                content: format!("turn {index}"),
            })
            .collect();
        let chat = NoteAiRequest {
            messages: &turns,
            ..NoteAiRequest::action(NoteAiAction::Chat, "Standup", "body")
        };
        let prompt = build_notes_prompt(&chat);
        assert!(prompt.contains("Conversation so far:\nAssistant: turn 5\n\nUser: turn 6"));
        assert!(!prompt.contains("turn 4"));
        assert!(prompt.ends_with("User: Help me with this note."));

        let fresh = NoteAiRequest::action(NoteAiAction::Chat, "Standup", "body");
        assert!(build_notes_prompt(&fresh).ends_with(
            "Conversation so far:\n(new conversation)\n\nUser: Help me with this note."
        ));
    }

    #[test]
    fn recap_prompt_is_verbatim() {
        let prompt = build_recap_prompt("hello transcript", "11/09/2026, 10:30");
        assert!(prompt.starts_with("Meeting date: 11/09/2026, 10:30\n\nTranscript:\nhello transcript\n\nProduce this structure:\n# <short descriptive meeting title>"));
        assert!(prompt.contains("## Decisions\n- <decision or \"None recorded\">"));
        assert!(prompt.contains(
            "## Action items\n- [ ] <task — owner/deadline only if explicitly mentioned>"
        ));
        assert!(prompt.ends_with("Keep the recap concise but complete. If the transcript is fragmentary, say so rather than filling gaps."));

        assert_eq!(
            build_partial_summary_prompt("chunk", 0, 3),
            "This is part 1 of 3 of a meeting transcript. Summarize this part as detailed Markdown bullet points, preserving decisions, action items, names, numbers and open questions. Return only the summary.\n\nTranscript part:\nchunk"
        );
        assert_eq!(
            build_partial_summary_prompt("chunk", 2, 3),
            "This is part 3 of 3 of a meeting transcript. Summarize this part as detailed Markdown bullet points, preserving decisions, action items, names, numbers and open questions. Return only the summary.\n\nTranscript part:\nchunk"
        );

        let synthesis =
            build_synthesis_prompt(&["first".to_string(), "second".to_string()], "11/09/2026");
        assert!(synthesis.starts_with("Combine the following partial meeting summaries into one final recap. Remove duplication, keep all decisions/action items, and do not invent missing information. Start with a single H1 title.\n\nMeeting date: 11/09/2026\n\nPartial summaries:\nfirst\n\n---\n\nsecond"));
    }

    #[test]
    fn chunking_short_circuits_and_splits() {
        assert!(chunk_transcript_prompts("short", PARTIAL_SUMMARY_CHUNK_CHARS).is_empty());
        let long = "x".repeat(250);
        let prompts = chunk_transcript_prompts(&long, 100);
        assert!(prompts.len() >= 2);
        assert!(prompts[0].starts_with("This is part 1 of "));
        assert!(prompts[1].starts_with("This is part 2 of "));
        assert_eq!(synthesis_prompts("only one", "today").len(), 1);
    }

    fn ui_part() -> UiPart {
        let mut elements = BTreeMap::new();
        elements.insert(
            "text".to_string(),
            UiNode {
                node_type: UiNodeType::Text,
                props: json!({"text": "Revenue grew 18% in March"}),
            },
        );
        UiPart::new(
            "part-1",
            UiSurface {
                id: "surface-1".to_string(),
                revision: 1,
                status: UiSurfaceStatus::Ready,
                spec: UiSpec {
                    version: "ui-v1".to_string(),
                    title: None,
                    root: "text".to_string(),
                    elements,
                },
                created_at: 1,
            },
        )
    }

    #[test]
    fn request_messages_keep_system_context_first() {
        let images = vec![ChatMessageImage {
            base64: "data:image/png;base64,QUJD".to_string(),
            file_name: "chart.png".to_string(),
            mime_type: "image/png".to_string(),
        }];
        let parts = vec![ui_part()];
        let messages = vec![
            RequestMessage::text(ChatRole::User, "what happened in March?"),
            RequestMessage::with_images(ChatRole::User, "", &images),
            RequestMessage {
                role: ChatRole::Assistant,
                content: "March was strong.",
                images: &[],
                parts: &parts,
            },
        ];
        let built = build_request_messages(Some("Be terse."), Some("Terminal context"), &messages);
        assert_eq!(built.len(), 5);
        assert_eq!(built[0]["role"], "system");
        assert_eq!(built[0]["content"], "Be terse.");
        assert_eq!(built[1]["content"], "Terminal context");
        assert_eq!(built[2]["role"], "user");
        assert_eq!(built[2]["content"], "what happened in March?");
        // Image-only message keeps a content array with a single image part.
        assert_eq!(
            built[3]["content"],
            json!([{ "type": "input_image", "image_url": "data:image/png;base64,QUJD" }])
        );
        assert_eq!(built[4]["role"], "assistant");
        let text = built[4]["content"].as_str().unwrap();
        assert!(text.starts_with("March was strong.\n\n[visual]\nRevenue grew 18% in March"));

        // Nothing optional: no system turns at all.
        let bare = build_request_messages(
            None,
            Some("   "),
            &[RequestMessage::text(ChatRole::User, "hi")],
        );
        assert_eq!(bare.len(), 1);
        assert_eq!(bare[0]["content"], "hi");
    }

    #[test]
    fn terminal_context_is_bounded_and_labelled() {
        let state = TerminalSessionState {
            session_id: "s1".to_string(),
            shell: "zsh".to_string(),
            cwd: "/Users/loic/project".to_string(),
            last_command: Some("npm test".to_string()),
            last_exit_code: Some(1),
            running: false,
            updated_at: 0,
        };
        let context = build_terminal_context(Some(&state), "FAIL src/app.test.ts");
        assert!(context.starts_with(
            "You are Covenant, an AI assistant embedded directly inside the user's terminal."
        ));
        assert!(context.contains("\nTerminal context:\n- Shell: zsh"));
        assert!(context.contains("- Working directory: /Users/loic/project"));
        assert!(context.contains("- Last command: npm test"));
        assert!(context.contains("- Last exit code: 1"));
        assert!(context.contains("- Currently running: no"));
        assert!(context.contains("Recent terminal output:\n```\nFAIL src/app.test.ts\n```"));

        let quiet = build_terminal_context(Some(&state), "   ");
        assert!(!quiet.contains("Recent terminal output"));

        let no_state = build_terminal_context(None, "");
        assert!(no_state.contains("embedded directly inside"));
        assert!(!no_state.contains("Shell:"));
        assert!(!no_state.contains("Terminal context:"));

        let unknown = TerminalSessionState {
            session_id: "s2".to_string(),
            shell: "cmd".to_string(),
            cwd: String::new(),
            last_command: None,
            last_exit_code: None,
            running: true,
            updated_at: 0,
        };
        let filled = build_terminal_context(Some(&unknown), "");
        assert!(filled.contains("- Working directory: (unknown)"));
        assert!(filled.contains("- Last command: (none)"));
        assert!(filled.contains("- Last exit code: (unknown)"));
        assert!(filled.contains("- Currently running: yes"));

        let long = format!("{}TAIL", "x".repeat(7_000));
        let truncated = build_terminal_context(Some(&state), &long);
        assert!(truncated.contains("TAIL"));
        assert!(truncated.chars().count() < 6_500);
    }
}
