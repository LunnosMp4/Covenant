//! Incremental Server-Sent Events decoder.
//!
//! Works on arbitrary byte chunks: a multi-byte UTF-8 character split across
//! two reads stays in the buffer until its line is complete, CRLF and LF both
//! terminate lines, comments are ignored, multi-line `data:` fields are joined
//! with `\n`, and `[DONE]` is surfaced as a regular event with
//! [`SseEvent::is_done`] set so callers can stop without parsing it as JSON.

/// One dispatched SSE event.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SseEvent {
    /// `event:` field (OpenAI sends `response.output_text.delta`, ...).
    pub event: Option<String>,
    /// `data:` payload, multi-line joined with `\n`.
    pub data: String,
    /// `id:` field.
    pub id: Option<String>,
    /// `retry:` field.
    pub retry: Option<u64>,
}

impl SseEvent {
    /// True for the OpenAI stream terminator `data: [DONE]`.
    pub fn is_done(&self) -> bool {
        self.data.trim() == "[DONE]"
    }
}

/// Push-style decoder. Feed it bytes as they arrive; it returns zero or more
/// fully formed events.
#[derive(Debug, Default)]
pub struct SseDecoder {
    buffer: Vec<u8>,
    data_lines: Vec<String>,
    event: Option<String>,
    id: Option<String>,
    retry: Option<u64>,
    finished: bool,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one arbitrary chunk and returns every event completed by it.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        if self.finished {
            return Vec::new();
        }
        self.buffer.extend_from_slice(chunk);

        let mut events = Vec::new();
        loop {
            let Some(newline) = self.buffer.iter().position(|byte| *byte == b'\n') else {
                break;
            };
            let mut line: Vec<u8> = self.buffer.drain(..=newline).collect();
            // Drop the '\n' and a preceding '\r' (CRLF streams).
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.process_line(&line, &mut events);
        }
        events
    }

    /// Flushes a trailing event at EOF. The SSE spec discards an unterminated
    /// event, but gateways occasionally close right after the last `data:`
    /// line; dispatching it is strictly more useful and keeps parity with the
    /// MCP parser.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();
        if !self.buffer.is_empty() {
            let line: Vec<u8> = std::mem::take(&mut self.buffer);
            self.process_line(&line, &mut events);
        }
        self.dispatch(&mut events);
        self.finished = true;
        events
    }

    /// True once `[DONE]` or an explicit [`SseDecoder::finish`] was seen.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    fn process_line(&mut self, line: &[u8], events: &mut Vec<SseEvent>) {
        if line.is_empty() {
            self.dispatch(events);
            return;
        }
        // Comment (`: keep-alive`).
        if line.first() == Some(&b':') {
            return;
        }

        let text = String::from_utf8_lossy(line);
        let (field, value) = match text.find(':') {
            Some(index) => {
                let field = &text[..index];
                let rest = &text[index + 1..];
                // Exactly one optional leading space belongs to the encoding.
                (field, rest.strip_prefix(' ').unwrap_or(rest))
            }
            None => (text.as_ref(), ""),
        };

        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => self.data_lines.push(value.to_string()),
            "id" => self.id = Some(value.to_string()),
            "retry" => self.retry = value.trim().parse::<u64>().ok(),
            // Unknown fields are ignored, as the SSE spec requires.
            _ => {}
        }
    }

    fn dispatch(&mut self, events: &mut Vec<SseEvent>) {
        if self.data_lines.is_empty() {
            // A blank line without data still clears any staged event name.
            self.event = None;
            return;
        }
        let data = self.data_lines.join("\n");
        self.data_lines.clear();
        let event = SseEvent {
            event: self.event.take(),
            data,
            id: self.id.take(),
            retry: self.retry.take(),
        };
        if event.is_done() {
            self.finished = true;
        }
        events.push(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_single_event() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b"data: {\"type\":\"response.completed\"}\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "{\"type\":\"response.completed\"}");
        assert_eq!(events[0].event, None);
    }

    #[test]
    fn decodes_event_name_and_id_fields() {
        let mut decoder = SseDecoder::new();
        let events = decoder
            .push(b"event: response.output_text.delta\nid: 42\ndata: {\"delta\":\"hi\"}\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].event.as_deref(),
            Some("response.output_text.delta")
        );
        assert_eq!(events[0].id.as_deref(), Some("42"));
        assert_eq!(events[0].data, "{\"delta\":\"hi\"}");
    }

    #[test]
    fn handles_crlf_line_endings() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b"data: one\r\n\r\ndata: two\r\n\r\n");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].data, "one");
        assert_eq!(events[1].data, "two");
    }

    #[test]
    fn joins_multiline_data_with_newlines() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b"data: line one\ndata: line two\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "line one\nline two");
    }

    #[test]
    fn ignores_comments_and_keeps_scanning() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b": keep-alive\n\ndata: ok\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "ok");
    }

    #[test]
    fn splits_json_at_the_first_colon_only() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b"data: {\"url\":\"https://x.test/a:b\"}\n\n");
        assert_eq!(events[0].data, "{\"url\":\"https://x.test/a:b\"}");
    }

    #[test]
    fn handles_events_split_across_arbitrary_chunk_boundaries() {
        let payload = "data: {\"delta\":\"héllo wörld\"}\n\n";
        let bytes = payload.as_bytes();
        let mut decoder = SseDecoder::new();
        let mut events = Vec::new();
        for chunk in bytes.chunks(3) {
            events.extend(decoder.push(chunk));
        }
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "{\"delta\":\"héllo wörld\"}");
    }

    #[test]
    fn does_not_split_multibyte_characters_at_the_line_level() {
        // The newline arrives in a later chunk than the UTF-8 sequence.
        let mut decoder = SseDecoder::new();
        assert!(decoder.push("data: é".as_bytes()).is_empty());
        let events = decoder.push(b"\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "é");
    }

    #[test]
    fn emits_multiple_events_from_one_chunk() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b"data: a\n\ndata: b\n\ndata: c\n\n");
        assert_eq!(
            events
                .iter()
                .map(|event| event.data.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
    }

    #[test]
    fn detects_the_done_sentinel_and_stops() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b"data: [DONE]\n\n");
        assert_eq!(events.len(), 1);
        assert!(events[0].is_done());
        assert!(decoder.is_finished());
        assert!(decoder.push(b"data: after\n\n").is_empty());
    }

    #[test]
    fn finish_flushes_a_trailing_event() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.push(b"data: tail").is_empty());
        let events = decoder.finish();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "tail");
        assert!(decoder.finish().is_empty());
    }

    #[test]
    fn blank_lines_without_data_are_noops() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.push(b"\n\r\n\n").is_empty());
    }
}
