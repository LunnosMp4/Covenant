//! Notes & meeting domain.
//!
//! Ported from `src/shared/notes/note.ts`, `src/shared/notes/meeting.ts` and
//! `src/shared/notes/webm.ts`. Persistence lives in the store crate; this
//! module owns the persisted shapes, the untrusted-JSON normalizers, the
//! Markdown preview and the MediaRecorder WebM duration patch.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_NOTE_TITLE_LENGTH: usize = 200;
pub const MAX_NOTE_CONTENT_LENGTH: usize = 2_000_000;
pub const MAX_NOTE_TAGS: usize = 20;
pub const MAX_NOTE_TAG_LENGTH: usize = 40;
pub const MAX_MEETING_SEGMENT_BYTES: u64 = 24 * 1024 * 1024;
pub const NOTE_PREVIEW_LENGTH: usize = 150;
pub const MEETING_SEGMENT_MS: i64 = 300_000;
/// Note-AI context budgets (`src/shared/notes/prompts.ts`).
pub const MAX_NOTE_AI_CONTENT_CHARS: usize = 40_000;
pub const MAX_NOTE_AI_TRANSCRIPT_CHARS: usize = 60_000;
pub const MAX_NOTE_AI_TARGET_CHARS: usize = 40_000;
/// Recap chunking budgets (`src/main/notes/recap.ts`).
pub const RECAP_PARTIAL_CHUNK_CHARS: usize = 100_000;
pub const RECAP_SYNTHESIS_CHUNK_CHARS: usize = 120_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteKind {
    Note,
    Meeting,
}

impl NoteKind {
    pub const ALL: [NoteKind; 2] = [NoteKind::Note, NoteKind::Meeting];

    pub fn as_str(self) -> &'static str {
        match self {
            NoteKind::Note => "note",
            NoteKind::Meeting => "meeting",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeetingStatus {
    Recording,
    Transcribing,
    Summarizing,
    Completed,
    Error,
}

impl MeetingStatus {
    pub const ALL: [MeetingStatus; 5] = [
        MeetingStatus::Recording,
        MeetingStatus::Transcribing,
        MeetingStatus::Summarizing,
        MeetingStatus::Completed,
        MeetingStatus::Error,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            MeetingStatus::Recording => "recording",
            MeetingStatus::Transcribing => "transcribing",
            MeetingStatus::Summarizing => "summarizing",
            MeetingStatus::Completed => "completed",
            MeetingStatus::Error => "error",
        }
    }

    /// `normalizeMeetingStatus`: anything unknown degrades to `error`.
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("recording") => MeetingStatus::Recording,
            Some("transcribing") => MeetingStatus::Transcribing,
            Some("summarizing") => MeetingStatus::Summarizing,
            Some("completed") => MeetingStatus::Completed,
            _ => MeetingStatus::Error,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeetingSources {
    pub microphone: bool,
    pub system: bool,
}

impl Default for MeetingSources {
    fn default() -> Self {
        Self {
            microphone: true,
            system: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingSegment {
    pub index: u32,
    /// Basename inside the note's `audio/` folder.
    pub file: String,
    pub duration_ms: i64,
    pub transcript: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingMeta {
    pub status: MeetingStatus,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    pub sources: MeetingSources,
    pub segments: Vec<MeetingSegment>,
    pub transcript: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recap: Option<String>,
    pub transcription_model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: String,
    pub title: String,
    /// Editable Markdown body. For meetings this is the recap once generated.
    pub content: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub pinned: bool,
    pub tags: Vec<String>,
    pub kind: NoteKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting: Option<MeetingMeta>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteMeta {
    pub id: String,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub pinned: bool,
    pub tags: Vec<String>,
    pub kind: NoteKind,
    pub preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_status: Option<MeetingStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_duration_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_segment_count: Option<u32>,
}

/// `NoteCreateInput`. `meeting` stays raw JSON because the renderer sends a
/// `Partial<MeetingMeta>` that is normalized against the current value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteCreateInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<NoteKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting: Option<Value>,
}

/// `NoteSaveInput`: every editable field is optional (partial update).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteSaveInput {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NoteMeetingEventType {
    SegmentSaved,
    SegmentTranscribed,
    SegmentError,
    Status,
    RecapDone,
    Finished,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteMeetingEvent {
    #[serde(rename = "type")]
    pub kind: NoteMeetingEventType,
    pub note_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<MeetingStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<Note>,
}

/// `NOTE_ID_PATTERN = /^[a-zA-Z0-9-]{1,80}$/` — ids become folder names.
pub fn is_valid_note_id(value: &str) -> bool {
    (1..=80).contains(&value.len())
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

pub fn normalize_note_kind(value: Option<&str>) -> NoteKind {
    match value {
        Some("meeting") => NoteKind::Meeting,
        _ => NoteKind::Note,
    }
}

fn finite(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64().filter(|number| number.is_finite()),
        _ => None,
    }
}

fn string_value(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

fn trim_or_none(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn slice_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

/// `normalizeTags`: trim, slice to 40, drop empties, dedupe case-insensitively
/// and cap at 20.
pub fn normalize_tags(raw: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(entries)) = raw else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    let mut tags = Vec::new();
    for entry in entries {
        let Some(text) = entry.as_str() else {
            continue;
        };
        let tag = slice_chars(text.trim(), MAX_NOTE_TAG_LENGTH);
        if tag.is_empty() {
            continue;
        }
        let key = tag.to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        tags.push(tag);
        if tags.len() >= MAX_NOTE_TAGS {
            break;
        }
    }
    tags
}

fn normalize_segment(raw: &Value, index: usize) -> Option<MeetingSegment> {
    let obj = raw.as_object()?;
    let file = string_value(obj.get("file"))?.trim();
    if file.is_empty() {
        return None;
    }
    let segment_index = finite(obj.get("index"))
        .map(|value| value.max(0.0).round() as u32)
        .unwrap_or(index as u32);
    let duration_ms = finite(obj.get("durationMs"))
        .map(|value| value.max(0.0) as i64)
        .unwrap_or(0);
    Some(MeetingSegment {
        index: segment_index,
        file: file.to_string(),
        duration_ms,
        transcript: string_value(obj.get("transcript"))
            .unwrap_or_default()
            .to_string(),
        error: trim_or_none(string_value(obj.get("error"))),
    })
}

/// `normalizeMeetingMeta`. `now` is injected so tests stay deterministic; the
/// app layer passes the current epoch milliseconds.
pub fn normalize_meeting_meta(raw: Option<&Value>, now: i64) -> Option<MeetingMeta> {
    let obj = raw?.as_object()?;
    let started_at = finite(obj.get("startedAt"))
        .map(|value| value as i64)
        .unwrap_or(now);
    let mut segments: Vec<MeetingSegment> = obj
        .get("segments")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| normalize_segment(entry, index))
                .collect()
        })
        .unwrap_or_default();
    segments.sort_by_key(|segment| segment.index);

    let sources = match obj.get("sources").and_then(Value::as_object) {
        Some(sources) => MeetingSources {
            microphone: !matches!(sources.get("microphone"), Some(Value::Bool(false))),
            system: matches!(sources.get("system"), Some(Value::Bool(true))),
        },
        None => MeetingSources::default(),
    };

    let explicit = string_value(obj.get("transcript"))
        .map(str::trim)
        .unwrap_or_default();
    let transcript = if explicit.is_empty() {
        merge_segment_transcripts(&segments)
    } else {
        explicit.to_string()
    };

    Some(MeetingMeta {
        status: MeetingStatus::parse(string_value(obj.get("status"))),
        started_at,
        ended_at: finite(obj.get("endedAt")).map(|value| value as i64),
        duration_ms: finite(obj.get("durationMs")).map(|value| value.max(0.0) as i64),
        sources,
        segments,
        transcript,
        recap: trim_or_none(string_value(obj.get("recap"))),
        transcription_model: string_value(obj.get("transcriptionModel"))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("gpt-4o-transcribe-diarize")
            .to_string(),
        summary_model: trim_or_none(string_value(obj.get("summaryModel"))),
        error: trim_or_none(string_value(obj.get("error"))),
    })
}

/// `normalizeNote`. Invalid or missing ids reject the note (path traversal
/// hardening); use [`normalize_note_with_fallback`] to mirror the TS helper.
pub fn normalize_note(raw: &Value, now: i64) -> Option<Note> {
    normalize_note_with_fallback(raw, "", now)
}

/// `normalizeNote(raw, fallbackId, now)`: `fallback_id` is used when the note
/// carries no usable id. The returned id must still match the id pattern.
pub fn normalize_note_with_fallback(raw: &Value, fallback_id: &str, now: i64) -> Option<Note> {
    let obj = raw.as_object();
    let raw_id = obj
        .and_then(|object| object.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let id = if raw_id.is_empty() {
        fallback_id.trim()
    } else {
        raw_id
    };
    if !is_valid_note_id(id) {
        return None;
    }

    let meeting = normalize_meeting_meta(obj.and_then(|object| object.get("meeting")), now);
    let kind = if obj.and_then(|object| object.get("kind")).is_some() {
        normalize_note_kind(string_value(obj.and_then(|object| object.get("kind"))))
    } else if meeting.is_some() {
        NoteKind::Meeting
    } else {
        NoteKind::Note
    };

    let created_at = finite(obj.and_then(|object| object.get("createdAt")))
        .map(|value| value as i64)
        .unwrap_or(now);
    let updated_at = finite(obj.and_then(|object| object.get("updatedAt")))
        .map(|value| value as i64)
        .unwrap_or(created_at)
        .max(created_at);

    let fallback_title = if kind == NoteKind::Meeting {
        "Untitled meeting"
    } else {
        "Untitled note"
    };
    let title = string_value(obj.and_then(|object| object.get("title")))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| slice_chars(value, MAX_NOTE_TITLE_LENGTH))
        .unwrap_or_else(|| fallback_title.to_string());
    let content = slice_chars(
        string_value(obj.and_then(|object| object.get("content"))).unwrap_or_default(),
        MAX_NOTE_CONTENT_LENGTH,
    );

    Some(Note {
        id: id.to_string(),
        title,
        content,
        created_at,
        updated_at,
        pinned: matches!(
            obj.and_then(|object| object.get("pinned")),
            Some(Value::Bool(true))
        ),
        tags: normalize_tags(obj.and_then(|object| object.get("tags"))),
        kind,
        meeting: if kind == NoteKind::Meeting {
            meeting
        } else {
            None
        },
    })
}

struct PreviewPatterns {
    fences: Regex,
    inline_code: Regex,
    images: Regex,
    links: Regex,
    headings: Regex,
    blockquote: Regex,
    emphasis: Regex,
    whitespace: Regex,
}

static PREVIEW_PATTERNS: OnceLock<Option<PreviewPatterns>> = OnceLock::new();

impl PreviewPatterns {
    fn compile() -> Option<Self> {
        Some(Self {
            fences: Regex::new(r"(?s)```.*?```").ok()?,
            inline_code: Regex::new(r"`([^`]+)`").ok()?,
            images: Regex::new(r"!\[[^\]]*]\([^)]*\)").ok()?,
            links: Regex::new(r"\[([^\]]+)]\([^)]*\)").ok()?,
            headings: Regex::new(r"(?m)^#{1,6}\s+").ok()?,
            blockquote: Regex::new(r"(?m)^>\s?").ok()?,
            emphasis: Regex::new(r"[*_~]").ok()?,
            whitespace: Regex::new(r"\s+").ok()?,
        })
    }
}

fn preview_patterns() -> Option<&'static PreviewPatterns> {
    PREVIEW_PATTERNS
        .get_or_init(PreviewPatterns::compile)
        .as_ref()
}

/// `notePreview`: strips the most common Markdown noise for a compact list
/// preview, then truncates with an ellipsis.
pub fn note_preview(text: &str, max_length: usize) -> String {
    let collapsed = match preview_patterns() {
        Some(patterns) => {
            let cleaned = patterns.fences.replace_all(text, " ");
            let cleaned = patterns.inline_code.replace_all(&cleaned, "$1");
            let cleaned = patterns.images.replace_all(&cleaned, " ");
            let cleaned = patterns.links.replace_all(&cleaned, "$1");
            let cleaned = patterns.headings.replace_all(&cleaned, "");
            let cleaned = patterns.blockquote.replace_all(&cleaned, "");
            let cleaned = patterns.emphasis.replace_all(&cleaned, "");
            patterns
                .whitespace
                .replace_all(&cleaned, " ")
                .trim()
                .to_string()
        }
        None => text.split_whitespace().collect::<Vec<_>>().join(" "),
    };

    if collapsed.chars().count() <= max_length {
        return collapsed;
    }
    let mut out: String = collapsed
        .chars()
        .take(max_length.saturating_sub(1))
        .collect();
    while out.ends_with(char::is_whitespace) {
        out.pop();
    }
    out.push('…');
    out
}

/// `toNoteMeta`: the preview comes from the body, or the transcript for a
/// meeting whose body is empty.
pub fn to_note_meta(note: &Note) -> NoteMeta {
    let meeting_transcript = note
        .meeting
        .as_ref()
        .map(|meeting| meeting.transcript.as_str())
        .unwrap_or("");
    let preview_source = if note.content.is_empty() {
        meeting_transcript
    } else {
        note.content.as_str()
    };

    NoteMeta {
        id: note.id.clone(),
        title: note.title.clone(),
        created_at: note.created_at,
        updated_at: note.updated_at,
        pinned: note.pinned,
        tags: note.tags.clone(),
        kind: note.kind,
        preview: note_preview(preview_source, NOTE_PREVIEW_LENGTH),
        meeting_status: note.meeting.as_ref().map(|meeting| meeting.status),
        meeting_duration_ms: note
            .meeting
            .as_ref()
            .and_then(|meeting| meeting.duration_ms),
        meeting_segment_count: note
            .meeting
            .as_ref()
            .map(|meeting| meeting.segments.len() as u32),
    }
}

/// `sortNoteMetas`: pinned first, then most recently updated.
pub fn sort_note_metas(notes: &mut [NoteMeta]) {
    notes.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
}

/// `mergeSegmentTranscripts`: index order, trimmed, empty segments dropped.
pub fn merge_segment_transcripts(segments: &[MeetingSegment]) -> String {
    let mut ordered: Vec<&MeetingSegment> = segments.iter().collect();
    ordered.sort_by_key(|segment| segment.index);
    ordered
        .iter()
        .map(|segment| segment.transcript.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `meetingDuration`: `durationMs` → `endedAt - startedAt` → `now - startedAt`.
pub fn meeting_duration(meeting: &MeetingMeta, now: i64) -> i64 {
    if let Some(duration) = meeting.duration_ms {
        return duration.max(0);
    }
    if let Some(ended_at) = meeting.ended_at {
        return (ended_at - meeting.started_at).max(0);
    }
    (now - meeting.started_at).max(0)
}

/// `extractRecapTitle`: first Markdown H1, without emphasis markers.
pub fn extract_recap_title(recap: &str) -> Option<String> {
    for line in recap.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let cleaned: String = rest
                .chars()
                .filter(|ch| !matches!(ch, '*' | '_' | '`'))
                .collect();
            let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
            if !collapsed.is_empty() {
                return Some(collapsed);
            }
        }
    }
    None
}

/// `chunkTranscript`: splits at the last paragraph/line boundary when it falls
/// past 60 % of the window, otherwise hard-cuts. Chunks are trimmed and empty
/// chunks dropped.
pub fn chunk_transcript(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return Vec::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= max_chars {
        return vec![trimmed.to_string()];
    }

    let mut chunks = Vec::new();
    let mut cursor = 0usize;
    while cursor < chars.len() {
        let mut end = (cursor + max_chars).min(chars.len());
        if end < chars.len() {
            // `lastIndexOf` over [cursor, end]: the window is inclusive of `end`.
            let window: String = chars[cursor..=end].iter().collect();
            let paragraph = window.rfind("\n\n");
            let line = window.rfind('\n');
            let preferred = match (paragraph, line) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            if let Some(index) = preferred {
                if index > 0 && index as f64 > max_chars as f64 * 0.6 {
                    end = cursor + index;
                }
            }
        }
        if end <= cursor {
            end = (cursor + max_chars).min(chars.len());
        }
        let chunk: String = chars[cursor..end].iter().collect();
        let chunk = chunk.trim();
        if !chunk.is_empty() {
            chunks.push(chunk.to_string());
        }
        cursor = end;
    }
    chunks
}

/// `formatDuration`: `m:ss` below one hour, `h:mm:ss` above.
pub fn format_duration(ms: i64) -> String {
    let total = (ms.max(0) / 1000) as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

// ---------------------------------------------------------------------------
// WebM duration patch (`src/shared/notes/webm.ts`)
// ---------------------------------------------------------------------------

const EBML_HEADER_ID: u64 = 0x1a45_dfa3;
const SEGMENT_ID: u64 = 0x1853_8067;
const INFO_ID: u64 = 0x1549_a966;
const TIMECODE_SCALE_ID: u64 = 0x002a_d7b1;
const DURATION_ID: u64 = 0x4489;
const DEFAULT_TIMECODE_SCALE: f64 = 1_000_000.0;
/// Duration id (2 bytes) + size (1 byte) + float64 value (8 bytes).
const DURATION_ELEMENT_LENGTH: usize = 11;

struct VariableInt {
    value: u64,
    length: usize,
    unknown: bool,
}

fn read_element_id(data: &[u8], offset: usize) -> Option<(u64, usize)> {
    let first = *data.get(offset)?;
    if first == 0 {
        return None;
    }

    let mut length = 1usize;
    let mut mask: u8 = 0x80;
    while length <= 4 && (first & mask) == 0 {
        mask >>= 1;
        length += 1;
    }
    if length > 4 || offset + length > data.len() {
        return None;
    }

    let mut id: u64 = 0;
    for index in 0..length {
        id = id * 256 + data[offset + index] as u64;
    }
    Some((id, length))
}

fn read_size(data: &[u8], offset: usize) -> Option<VariableInt> {
    let first = *data.get(offset)?;
    if first == 0 {
        return None;
    }

    let mut length = 1usize;
    let mut mask: u8 = 0x80;
    while length <= 8 && (first & mask) == 0 {
        mask >>= 1;
        length += 1;
    }
    if length > 8 || offset + length > data.len() {
        return None;
    }

    let mut value = (first & (mask - 1)) as u64;
    let mut unknown = value == (mask - 1) as u64;
    for index in 1..length {
        let byte = data[offset + index];
        if byte != 0xff {
            unknown = false;
        }
        value = value.wrapping_mul(256).wrapping_add(byte as u64);
    }
    Some(VariableInt {
        value,
        length,
        unknown,
    })
}

fn encode_size(value: u64) -> Vec<u8> {
    let mut length = 1usize;
    while length < 8 && value >= (1u64 << (7 * length)) - 1 {
        length += 1;
    }

    let mut bytes = vec![0u8; length];
    let mut remaining = value;
    for index in (0..length).rev() {
        bytes[index] = (remaining % 256) as u8;
        remaining /= 256;
    }
    bytes[0] |= 1 << (8 - length);
    bytes
}

/// `fixWebmDuration`: writes a Duration element into the EBML Info header of a
/// MediaRecorder file so the saved segment is seekable.
///
/// Returns `None` when the input already carries the same duration (which also
/// makes the patch idempotent) or is not a MediaRecorder layout — callers then
/// keep serving the original bytes.
pub fn fix_webm_duration(input: &[u8], duration_ms: f64) -> Option<Vec<u8>> {
    if !(duration_ms > 0.0) || input.len() < 32 {
        return None;
    }

    let (header_id, header_length) = read_element_id(input, 0)?;
    if header_id != EBML_HEADER_ID {
        return None;
    }
    let header_size = read_size(input, header_length)?;
    if header_size.unknown {
        return None;
    }

    let segment_offset = header_length + header_size.length + header_size.value as usize;
    let (segment_id, segment_length) = read_element_id(input, segment_offset)?;
    if segment_id != SEGMENT_ID {
        return None;
    }
    let segment_size = read_size(input, segment_offset + segment_length)?;
    // A known Segment size would need to be updated too; MediaRecorder uses an
    // unknown size, so bail out on anything else.
    if !segment_size.unknown {
        return None;
    }

    let info_offset = segment_offset + segment_length + segment_size.length;
    let (info_id, info_length) = read_element_id(input, info_offset)?;
    if info_id != INFO_ID {
        return None;
    }
    let info_size = read_size(input, info_offset + info_length)?;
    if info_size.unknown {
        return None;
    }

    let payload_start = info_offset + info_length + info_size.length;
    let payload_end = payload_start.checked_add(info_size.value as usize)?;
    if payload_end > input.len() {
        return None;
    }

    let mut timecode_scale = DEFAULT_TIMECODE_SCALE;
    let mut duration_offset: Option<(usize, usize)> = None;

    let mut offset = payload_start;
    while offset < payload_end {
        let Some((child_id, child_length)) = read_element_id(input, offset) else {
            break;
        };
        let Some(child_size) = read_size(input, offset + child_length) else {
            break;
        };
        if child_size.unknown {
            break;
        }

        let child_payload_start = offset + child_length + child_size.length;
        let child_payload_end = child_payload_start.checked_add(child_size.value as usize)?;
        if child_payload_end > payload_end {
            break;
        }

        if child_id == TIMECODE_SCALE_ID && child_size.value > 0 && child_size.value <= 8 {
            let mut scale: u64 = 0;
            for index in child_payload_start..child_payload_end {
                scale = scale.wrapping_mul(256).wrapping_add(input[index] as u64);
            }
            if scale > 0 {
                timecode_scale = scale as f64;
            }
        } else if child_id == DURATION_ID && (child_size.value == 4 || child_size.value == 8) {
            duration_offset = Some((child_payload_start, child_size.value as usize));
        }
        offset = child_payload_end;
    }

    let duration_value = duration_ms * DEFAULT_TIMECODE_SCALE / timecode_scale;

    if let Some((offset, width)) = duration_offset {
        let current = if width == 4 {
            let mut bytes = [0u8; 4];
            bytes.copy_from_slice(&input[offset..offset + 4]);
            f32::from_be_bytes(bytes) as f64
        } else {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&input[offset..offset + 8]);
            f64::from_be_bytes(bytes)
        };
        if current.is_finite() && (current - duration_value).abs() < 0.5 {
            return None;
        }

        let mut output = input.to_vec();
        if width == 4 {
            output[offset..offset + 4].copy_from_slice(&(duration_value as f32).to_be_bytes());
        } else {
            output[offset..offset + 8].copy_from_slice(&duration_value.to_be_bytes());
        }
        return Some(output);
    }

    let mut duration_element = [0u8; DURATION_ELEMENT_LENGTH];
    duration_element[0] = 0x44;
    duration_element[1] = 0x89;
    duration_element[2] = 0x88;
    duration_element[3..].copy_from_slice(&duration_value.to_be_bytes());

    let new_info_size = info_size.value + DURATION_ELEMENT_LENGTH as u64;
    let size_bytes = encode_size(new_info_size);
    let size_delta = size_bytes.len() as isize - info_size.length as isize;
    let info_id_end = info_offset + info_length;

    let capacity = input.len() as isize + DURATION_ELEMENT_LENGTH as isize + size_delta;
    let mut output = Vec::with_capacity(capacity.max(0) as usize);
    output.extend_from_slice(&input[..info_id_end]);
    output.extend_from_slice(&size_bytes);
    output.extend_from_slice(&input[payload_start..payload_end]);
    output.extend_from_slice(&duration_element);
    output.extend_from_slice(&input[payload_end..]);
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn segment(index: u32, text: &str) -> MeetingSegment {
        MeetingSegment {
            index,
            file: format!("segment-{index}.webm"),
            duration_ms: 1000,
            transcript: text.into(),
            error: None,
        }
    }

    #[test]
    fn note_ids_are_restricted() {
        assert!(is_valid_note_id("abc-123"));
        assert!(is_valid_note_id("4f1c2a1e-0000-4000-8000-123456789abc"));
        assert!(!is_valid_note_id(""));
        assert!(!is_valid_note_id(".."));
        assert!(!is_valid_note_id("../config"));
        assert!(!is_valid_note_id("a/b"));
        assert!(!is_valid_note_id(&"a".repeat(81)));
    }

    #[test]
    fn tags_are_trimmed_deduped_and_capped() {
        let tags = json!([" Dev ", "dev", "", "Ops", 3, "x".repeat(60)]);
        let normalized = normalize_tags(Some(&tags));
        assert_eq!(normalized[0], "Dev");
        assert_eq!(normalized[1], "Ops");
        assert_eq!(normalized[2].chars().count(), MAX_NOTE_TAG_LENGTH);

        let many = Value::Array((0..30).map(|i| json!(format!("t{i}"))).collect());
        assert_eq!(normalize_tags(Some(&many)).len(), MAX_NOTE_TAGS);
    }

    #[test]
    fn meeting_normalization_sorts_segments_and_joins_transcript() {
        let raw = json!({
            "status": "completed",
            "startedAt": 1000,
            "sources": { "microphone": false, "system": true },
            "segments": [
                { "index": 2, "file": "b.webm", "durationMs": 2000, "transcript": " second " },
                { "index": 1, "file": "a.webm", "durationMs": 1000, "transcript": "first" },
                { "file": "", "transcript": "dropped" }
            ],
            "transcriptionModel": "whisper-1",
            "recap": "  "
        });
        let meeting = normalize_meeting_meta(Some(&raw), 5).unwrap();
        assert_eq!(meeting.status, MeetingStatus::Completed);
        assert_eq!(meeting.segments[0].index, 1);
        assert_eq!(meeting.transcript, "first\n\nsecond");
        assert!(!meeting.sources.microphone);
        assert!(meeting.sources.system);
        assert_eq!(meeting.transcription_model, "whisper-1");
        assert_eq!(meeting.recap, None);
    }

    #[test]
    fn meeting_defaults_sources_and_model() {
        let meeting = normalize_meeting_meta(Some(&json!({})), 42).unwrap();
        assert_eq!(meeting.started_at, 42);
        assert_eq!(meeting.status, MeetingStatus::Error);
        assert!(meeting.sources.microphone);
        assert!(!meeting.sources.system);
        assert_eq!(meeting.transcription_model, "gpt-4o-transcribe-diarize");
    }

    #[test]
    fn note_normalization_infers_kind_and_title() {
        let note = normalize_note(
            &json!({
                "id": "note-1",
                "meeting": { "startedAt": 10, "segments": [] },
                "createdAt": 20,
                "updatedAt": 10
            }),
            99,
        )
        .unwrap();
        assert_eq!(note.kind, NoteKind::Meeting);
        assert_eq!(note.title, "Untitled meeting");
        assert_eq!(note.updated_at, 20);
        assert!(note.meeting.is_some());

        let plain = normalize_note(&json!({ "id": "n2", "title": "  " }), 5).unwrap();
        assert_eq!(plain.kind, NoteKind::Note);
        assert_eq!(plain.title, "Untitled note");
        assert!(plain.meeting.is_none());
        assert!(normalize_note(&json!({ "id": "../evil" }), 0).is_none());
    }

    #[test]
    fn note_normalization_matches_the_typescript_test() {
        let note = normalize_note_with_fallback(
            &json!({
                "title": "  Shopping  ",
                "content": "# List\n- milk",
                "tags": ["home", "home", " food "],
                "pinned": true
            }),
            "fallback",
            1000,
        )
        .unwrap();
        assert_eq!(note.id, "fallback");
        assert_eq!(note.title, "Shopping");
        assert_eq!(note.tags, vec!["home".to_string(), "food".to_string()]);
        assert!(note.pinned);
        assert_eq!(note.created_at, 1000);
        assert_eq!(note.updated_at, 1000);
        assert_eq!(note.kind, NoteKind::Note);

        let tags: Vec<String> = (0..MAX_NOTE_TAGS + 5).map(|i| format!("tag-{i}")).collect();
        let capped = normalize_note_with_fallback(
            &json!({ "tags": tags, "content": "# Heading\n\n**Bold** text" }),
            "note",
            1,
        )
        .unwrap();
        assert_eq!(capped.tags.len(), MAX_NOTE_TAGS);
        assert_eq!(
            note_preview(&capped.content, NOTE_PREVIEW_LENGTH),
            "Heading Bold text"
        );
    }

    #[test]
    fn preview_strips_markdown() {
        let markdown = "# Title\n\nSome **bold** and `code` and [link](https://x.y).\n\n```\ncode block\n```\n![img](a.png)";
        let preview = note_preview(markdown, 100);
        assert_eq!(preview, "Title Some bold and code and link.");
        assert!(!preview.contains("code block"));

        let long = "word ".repeat(80);
        let truncated = note_preview(&long, 20);
        assert!(truncated.chars().count() <= 20);
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn meeting_meta_preview_uses_the_transcript_when_the_body_is_empty() {
        let note = normalize_note(
            &json!({
                "id": "m1",
                "kind": "meeting",
                "meeting": {
                    "status": "completed",
                    "startedAt": 1,
                    "durationMs": 1000,
                    "segments": [
                        { "index": 0, "file": "segment-0000.webm", "durationMs": 1000, "transcript": "hello world" }
                    ],
                    "transcriptionModel": "gpt-4o-transcribe-diarize"
                }
            }),
            5,
        )
        .unwrap();
        let meta = to_note_meta(&note);
        assert_eq!(meta.preview, "hello world");
        assert_eq!(meta.meeting_status, Some(MeetingStatus::Completed));
        assert_eq!(meta.meeting_duration_ms, Some(1000));
        assert_eq!(meta.meeting_segment_count, Some(1));
    }

    #[test]
    fn recap_title_extraction() {
        assert_eq!(
            extract_recap_title("## Sub\n# **Weekly** _sync_\nbody"),
            Some("Weekly sync".into())
        );
        assert_eq!(
            extract_recap_title("# Sprint planning\n\nBody"),
            Some("Sprint planning".into())
        );
        assert_eq!(extract_recap_title("no heading"), None);
    }

    #[test]
    fn transcript_chunking_prefers_paragraphs() {
        let text = format!("{}\n\n{}", "a".repeat(70), "b".repeat(70));
        let chunks = chunk_transcript(&text, 100);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0], "a".repeat(70));
        assert!(chunk_transcript("short", 100) == vec!["short".to_string()]);
        assert!(chunk_transcript("   ", 100).is_empty());

        let text = (0..50)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let chunks = chunk_transcript(&text, 80);
        assert!(chunks.len() > 1);
        assert!(chunks
            .join("\n")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains("line 49"));
    }

    #[test]
    fn durations_format_like_the_ui() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(65_000), "1:05");
        assert_eq!(format_duration(3_661_000), "1:01:01");
        assert_eq!(format_duration(3_665_000), "1:01:05");
    }

    #[test]
    fn meeting_duration_prefers_the_recorded_value() {
        let mut meeting = normalize_meeting_meta(Some(&json!({ "startedAt": 1000 })), 0).unwrap();
        assert_eq!(meeting_duration(&meeting, 6000), 5000);
        meeting.ended_at = Some(3000);
        assert_eq!(meeting_duration(&meeting, 6000), 2000);
        meeting.duration_ms = Some(1500);
        assert_eq!(meeting_duration(&meeting, 6000), 1500);
    }

    #[test]
    fn merge_orders_by_index_and_drops_empty() {
        let merged =
            merge_segment_transcripts(&[segment(2, "two"), segment(0, "zero"), segment(1, "  ")]);
        assert_eq!(merged, "zero\n\ntwo");
    }

    #[test]
    fn metas_sort_pinned_then_recent() {
        let note = |id: &str, pinned: bool, updated: i64| NoteMeta {
            id: id.into(),
            title: id.into(),
            created_at: 0,
            updated_at: updated,
            pinned,
            tags: vec![],
            kind: NoteKind::Note,
            preview: String::new(),
            meeting_status: None,
            meeting_duration_ms: None,
            meeting_segment_count: None,
        };
        let mut metas = vec![
            note("a", false, 100),
            note("b", true, 1),
            note("c", false, 200),
        ];
        sort_note_metas(&mut metas);
        assert_eq!(
            metas
                .iter()
                .map(|meta| meta.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "c", "a"]
        );
    }

    #[test]
    fn meeting_events_serialize_with_kebab_types() {
        let event = NoteMeetingEvent {
            kind: NoteMeetingEventType::SegmentTranscribed,
            note_id: "n1".into(),
            index: Some(2),
            transcript: Some("hi".into()),
            error: None,
            status: None,
            note: None,
        };
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["type"], "segment-transcribed");
        assert_eq!(value["noteId"], "n1");
        assert_eq!(value["index"], 2);
    }

    // --- WebM (src/shared/notes/webm.test.ts) --------------------------------

    fn element(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(id.len() + 1 + payload.len());
        out.extend_from_slice(id);
        // One-byte size is enough for the synthetic elements below.
        out.push(0x80 | payload.len() as u8);
        out.extend_from_slice(payload);
        out
    }

    fn unknown_size_segment() -> Vec<u8> {
        vec![0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]
    }

    /// Mimics the layout Chrome's MediaRecorder produces.
    fn build_recording() -> Vec<u8> {
        let ebml_header = element(&[0x1a, 0x45, 0xdf, 0xa3], &[0x42, 0x86, 0x81, 0x01]);
        let timecode_scale = element(&[0x2a, 0xd7, 0xb1], &[0x0f, 0x42, 0x40]);
        let info = element(&[0x15, 0x49, 0xa9, 0x66], &timecode_scale);

        let mut cluster = vec![0x1f, 0x43, 0xb6, 0x75];
        cluster.extend_from_slice(&unknown_size_segment());
        cluster.extend_from_slice(&[0x81, 0x00, 0x00]);

        let mut out = ebml_header;
        out.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
        out.extend_from_slice(&unknown_size_segment());
        out.extend_from_slice(&info);
        out.extend_from_slice(&cluster);
        out
    }

    fn find_sequence(data: &[u8], sequence: &[u8]) -> Option<usize> {
        data.windows(sequence.len())
            .position(|window| window == sequence)
    }

    #[test]
    fn webm_inserts_a_duration_into_the_info_header() {
        let original = build_recording();
        let patched = fix_webm_duration(&original, 12_500.0).unwrap();
        assert_eq!(patched.len(), original.len() + 11);

        let offset = find_sequence(&patched, &[0x44, 0x89, 0x88]).unwrap();
        assert!(offset > 0);
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&patched[offset + 3..offset + 11]);
        assert!((f64::from_be_bytes(bytes) - 12_500.0).abs() < 1e-5);

        // Idempotent: the patched file already carries the same duration.
        assert!(fix_webm_duration(&patched, 12_500.0).is_none());
    }

    #[test]
    fn webm_updates_an_existing_duration_in_place() {
        let original = build_recording();
        let once = fix_webm_duration(&original, 1_000.0).unwrap();
        let twice = fix_webm_duration(&once, 2_000.0).unwrap();

        assert_eq!(twice.len(), once.len());
        let offset = find_sequence(&twice, &[0x44, 0x89, 0x88]).unwrap();
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&twice[offset + 3..offset + 11]);
        assert!((f64::from_be_bytes(bytes) - 2_000.0).abs() < 1e-5);
    }

    #[test]
    fn webm_leaves_non_media_recorder_input_alone() {
        assert!(fix_webm_duration(&[1, 2, 3, 4], 1_000.0).is_none());
        assert!(fix_webm_duration(&build_recording(), 0.0).is_none());
        assert!(fix_webm_duration(&build_recording(), -5.0).is_none());
    }
}
