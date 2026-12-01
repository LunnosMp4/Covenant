//! Pure stream plumbing: delta coalescing and batched throttling.
//!
//! `DeltaCoalescer` reproduces `createDeltaSender`
//! (`src/main/streaming/deltaSender.ts`): content deltas concatenate into one
//! event, reasoning deltas accumulate per item id, and any non-delta event
//! flushes the buffer first so the consumer observes exactly the unbatched
//! order. Timers are not owned here — the host calls [`DeltaCoalescer::flush`]
//! from its tick (50 ms for IPC parity, 16 ms for the native UI) and
//! [`DeltaCoalescer::discard`] after a cancel.
//!
//! [`Throttle`] is the generic version used for terminal data (12 ms) and
//! workflow logs (50 ms): the host pushes items with its clock and emits the
//! batch when the window elapsed.

use crate::chat::{ChatStreamEvent, ChatStreamEventType};

/// Flush window used by the Electron chat stream (`deltaSender`).
pub const CHAT_DELTA_FLUSH_MS: u64 = 50;
/// Flush window targeted by the native UI (`DeltaCoalescer`, 16 ms).
pub const NATIVE_DELTA_FLUSH_MS: u64 = 16;
/// Workflow log coalescing window.
pub const WORKFLOW_LOG_FLUSH_MS: u64 = 50;
/// Terminal data coalescing window (per session).
pub const TERMINAL_DATA_FLUSH_MS: u64 = 12;

/// Destination of forwarded (already coalesced) stream events.
pub trait DeltaSink {
    fn forward(&mut self, event: &ChatStreamEvent);
}

impl<F> DeltaSink for F
where
    F: FnMut(&ChatStreamEvent),
{
    fn forward(&mut self, event: &ChatStreamEvent) {
        self(event);
    }
}

/// Coalesces `content` / `reasoning-delta` events into one batch per flush.
///
/// Buffers are ordered: a flush always forwards pending content first, then
/// reasoning deltas in first-seen order (matching `createDeltaSender`).
#[derive(Debug)]
pub struct DeltaCoalescer<S: DeltaSink> {
    stream_id: String,
    sink: S,
    pending_content: String,
    pending_reasoning: Vec<(String, String)>,
}

impl<S: DeltaSink> DeltaCoalescer<S> {
    pub fn new(stream_id: impl Into<String>, sink: S) -> Self {
        Self {
            stream_id: stream_id.into(),
            sink,
            pending_content: String::new(),
            pending_reasoning: Vec::new(),
        }
    }

    pub fn stream_id(&self) -> &str {
        &self.stream_id
    }

    /// Buffers text deltas and forwards every other event immediately.
    ///
    /// Coalesced events are re-stamped with the collector's stream id; other
    /// events are forwarded unchanged.
    pub fn send(&mut self, event: ChatStreamEvent) {
        match event.event_type {
            ChatStreamEventType::Content => {
                if let Some(delta) = event.delta.as_deref() {
                    self.pending_content.push_str(delta);
                    return;
                }
            }
            ChatStreamEventType::ReasoningDelta => {
                if let (Some(item_id), Some(delta)) =
                    (event.item_id.as_deref(), event.delta.as_deref())
                {
                    match self
                        .pending_reasoning
                        .iter_mut()
                        .find(|(pending_id, _)| pending_id == item_id)
                    {
                        Some((_, pending)) => pending.push_str(delta),
                        None => self
                            .pending_reasoning
                            .push((item_id.to_owned(), delta.to_owned())),
                    }
                    return;
                }
            }
            _ => {}
        }

        self.flush();
        self.sink.forward(&event);
    }

    /// Forwards buffered text now. Idempotent; empty buffers emit nothing.
    pub fn flush(&mut self) {
        if !self.pending_content.is_empty() {
            let delta = std::mem::take(&mut self.pending_content);
            self.sink
                .forward(&ChatStreamEvent::content(self.stream_id.clone(), delta));
        }

        if !self.pending_reasoning.is_empty() {
            let pending = std::mem::take(&mut self.pending_reasoning);
            for (item_id, delta) in pending {
                self.sink.forward(&ChatStreamEvent::reasoning_delta(
                    self.stream_id.clone(),
                    item_id,
                    delta,
                ));
            }
        }
    }

    /// Drops buffered deltas without forwarding them — call this after a
    /// cancelled stream so a late tick cannot resurrect partial text.
    pub fn discard(&mut self) {
        self.pending_content.clear();
        self.pending_reasoning.clear();
    }

    /// Whether a flush would emit anything.
    pub fn has_pending(&self) -> bool {
        !self.pending_content.is_empty() || !self.pending_reasoning.is_empty()
    }

    /// Number of buffered bytes (content + reasoning).
    pub fn pending_bytes(&self) -> usize {
        self.pending_content.len()
            + self
                .pending_reasoning
                .iter()
                .map(|(_, delta)| delta.len())
                .sum::<usize>()
    }

    pub fn sink(&self) -> &S {
        &self.sink
    }

    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }

    /// Flushes, then hands the sink back (stream teardown).
    pub fn finish(mut self) -> S {
        self.flush();
        self.sink
    }
}

/// Generic time-window batcher for logs and terminal chunks.
///
/// The caller owns the clock and the timer: [`Throttle::push`] returns `true`
/// when the first item of a window arrived (schedule a tick),
/// [`Throttle::is_due`] / [`Throttle::flush_due`] are evaluated when it fires.
/// Items pushed during the window stay in insertion order.
#[derive(Debug, Clone)]
pub struct Throttle<T> {
    window_ms: u64,
    batch: Vec<T>,
    due_at_ms: Option<u64>,
}

impl<T> Throttle<T> {
    pub const fn new(window_ms: u64) -> Self {
        Self {
            window_ms,
            batch: Vec::new(),
            due_at_ms: None,
        }
    }

    /// Buffers `item`; returns `true` when this call opened a new window (the
    /// caller should now arm its timer).
    pub fn push(&mut self, now_ms: u64, item: T) -> bool {
        let opened = self.batch.is_empty();
        if opened {
            self.due_at_ms = Some(now_ms.saturating_add(self.window_ms));
        }
        self.batch.push(item);
        opened
    }

    /// Whether the current window elapsed with at least one pending item.
    pub fn is_due(&self, now_ms: u64) -> bool {
        !self.batch.is_empty() && self.due_at_ms.is_some_and(|due| now_ms >= due)
    }

    pub fn due_at(&self) -> Option<u64> {
        self.due_at_ms
    }

    pub fn len(&self) -> usize {
        self.batch.len()
    }

    pub fn is_empty(&self) -> bool {
        self.batch.is_empty()
    }

    /// Emits the pending batch if the window elapsed, otherwise nothing.
    pub fn flush_due(&mut self, now_ms: u64) -> Vec<T> {
        if self.is_due(now_ms) {
            self.take()
        } else {
            Vec::new()
        }
    }

    /// Emits the pending batch regardless of the window (stream end, quit).
    pub fn take(&mut self) -> Vec<T> {
        self.due_at_ms = None;
        std::mem::take(&mut self.batch)
    }

    /// Drops the pending batch without emitting it.
    pub fn clear(&mut self) {
        self.due_at_ms = None;
        self.batch.clear();
    }
}

impl Throttle<String> {
    /// Concatenates the pending chunks (terminal output) or joins them with a
    /// separator (workflow logs), matching the per-domain flush loops.
    pub fn take_joined_with(&mut self, separator: &str) -> Option<String> {
        let batch = self.take();
        if batch.is_empty() {
            None
        } else {
            Some(batch.join(separator))
        }
    }

    /// Convenience for terminal output, where chunks are plain fragments.
    pub fn take_joined(&mut self) -> Option<String> {
        self.take_joined_with("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct RecordingSink {
        events: Vec<ChatStreamEvent>,
    }

    impl DeltaSink for RecordingSink {
        fn forward(&mut self, event: &ChatStreamEvent) {
            self.events.push(event.clone());
        }
    }

    fn done_event(id: &str) -> ChatStreamEvent {
        let mut event = ChatStreamEvent::new(id, ChatStreamEventType::Done);
        event.stopped = Some(false);
        event
    }

    #[test]
    fn coalesces_content_deltas_into_one_message() {
        let mut coalescer = DeltaCoalescer::new("stream-1", RecordingSink::default());
        for delta in ["Hel", "lo", " ", "world"] {
            coalescer.send(ChatStreamEvent::content("stream-1", delta));
        }

        assert!(coalescer.sink().events.is_empty());
        assert!(coalescer.has_pending());
        coalescer.flush();
        assert_eq!(
            coalescer.sink().events,
            vec![ChatStreamEvent::content("stream-1", "Hello world")]
        );
        assert!(!coalescer.has_pending());
    }

    #[test]
    fn keeps_reasoning_deltas_separate_per_item_id() {
        let mut coalescer = DeltaCoalescer::new("s", RecordingSink::default());
        coalescer.send(ChatStreamEvent::reasoning_delta("s", "a", "one "));
        coalescer.send(ChatStreamEvent::reasoning_delta("s", "b", "two "));
        coalescer.send(ChatStreamEvent::reasoning_delta("s", "a", "more"));
        coalescer.flush();

        assert_eq!(
            coalescer.sink().events,
            vec![
                ChatStreamEvent::reasoning_delta("s", "a", "one more"),
                ChatStreamEvent::reasoning_delta("s", "b", "two "),
            ]
        );
    }

    #[test]
    fn flushes_pending_deltas_before_a_non_delta_event() {
        let mut coalescer = DeltaCoalescer::new("s", RecordingSink::default());
        coalescer.send(ChatStreamEvent::content("s", "partial"));
        coalescer.send(done_event("s"));

        assert_eq!(
            coalescer.sink().events,
            vec![ChatStreamEvent::content("s", "partial"), done_event("s")]
        );
    }

    #[test]
    fn content_is_flushed_before_reasoning() {
        let mut coalescer = DeltaCoalescer::new("s", RecordingSink::default());
        coalescer.send(ChatStreamEvent::reasoning_delta("s", "item", "think"));
        coalescer.send(ChatStreamEvent::content("s", "answer"));
        coalescer.flush();

        assert_eq!(
            coalescer.sink().events,
            vec![
                ChatStreamEvent::content("s", "answer"),
                ChatStreamEvent::reasoning_delta("s", "item", "think"),
            ]
        );
    }

    #[test]
    fn flush_delivers_buffered_text_immediately_and_only_once() {
        let mut coalescer = DeltaCoalescer::new("s", RecordingSink::default());
        coalescer.send(ChatStreamEvent::content("s", "tail"));
        coalescer.flush();
        coalescer.flush();

        assert_eq!(
            coalescer.sink().events,
            vec![ChatStreamEvent::content("s", "tail")]
        );
    }

    #[test]
    fn discard_drops_buffered_text_without_forwarding_it() {
        let mut coalescer = DeltaCoalescer::new("s", RecordingSink::default());
        coalescer.send(ChatStreamEvent::content("s", "cancelled"));
        coalescer.send(ChatStreamEvent::reasoning_delta("s", "a", "gone"));
        coalescer.discard();
        coalescer.flush();

        assert!(coalescer.sink().events.is_empty());
        assert!(!coalescer.has_pending());
    }

    #[test]
    fn finish_flushes_and_returns_the_sink() {
        let mut coalescer = DeltaCoalescer::new("s", RecordingSink::default());
        coalescer.send(ChatStreamEvent::content("s", "bye"));
        let sink = coalescer.finish();

        assert_eq!(sink.events, vec![ChatStreamEvent::content("s", "bye")]);
    }

    #[test]
    fn coalesced_events_use_the_collector_stream_id() {
        let mut coalescer = DeltaCoalescer::new("canonical", RecordingSink::default());
        coalescer.send(ChatStreamEvent::content("stale", "x"));
        coalescer.flush();

        assert_eq!(
            coalescer.sink().events,
            vec![ChatStreamEvent::content("canonical", "x")]
        );
    }

    #[test]
    fn non_coalescable_events_pass_through_unchanged() {
        let mut event = ChatStreamEvent::new("other", ChatStreamEventType::ReasoningDelta);
        event.delta = Some("no item id".into());
        let mut coalescer = DeltaCoalescer::new("s", RecordingSink::default());
        coalescer.send(event.clone());

        assert_eq!(coalescer.sink().events, vec![event]);
    }

    #[test]
    fn empty_content_deltas_are_not_forwarded() {
        let mut coalescer = DeltaCoalescer::new("s", RecordingSink::default());
        coalescer.send(ChatStreamEvent::content("s", ""));
        coalescer.flush();

        assert!(coalescer.sink().events.is_empty());
    }

    #[test]
    fn pending_bytes_counts_buffered_text() {
        let mut coalescer = DeltaCoalescer::new("s", RecordingSink::default());
        coalescer.send(ChatStreamEvent::content("s", "abc"));
        coalescer.send(ChatStreamEvent::reasoning_delta("s", "a", "de"));

        assert_eq!(coalescer.pending_bytes(), 5);
        coalescer.discard();
        assert_eq!(coalescer.pending_bytes(), 0);
    }

    #[test]
    fn throttle_batches_within_the_window() {
        let mut throttle = Throttle::new(WORKFLOW_LOG_FLUSH_MS);
        assert!(throttle.push(1_000, "a".to_owned()));
        assert!(!throttle.push(1_010, "b".to_owned()));
        assert_eq!(throttle.len(), 2);
        assert_eq!(throttle.due_at(), Some(1_050));

        assert!(!throttle.is_due(1_049));
        assert!(throttle.flush_due(1_049).is_empty());
        assert_eq!(
            throttle.flush_due(1_050),
            vec!["a".to_owned(), "b".to_owned()]
        );
        assert!(throttle.is_empty());
        assert_eq!(throttle.due_at(), None);
    }

    #[test]
    fn throttle_reopens_a_window_after_a_flush() {
        let mut throttle = Throttle::new(TERMINAL_DATA_FLUSH_MS);
        throttle.push(0, "one".to_owned());
        assert_eq!(throttle.flush_due(12).len(), 1);
        assert!(throttle.push(13, "two".to_owned()));
        assert_eq!(throttle.due_at(), Some(25));
    }

    #[test]
    fn throttle_take_is_unconditional_and_clear_drops_items() {
        let mut throttle = Throttle::new(50);
        throttle.push(0, "x".to_owned());
        assert_eq!(throttle.take(), vec!["x".to_owned()]);

        throttle.push(0, "y".to_owned());
        throttle.clear();
        assert!(throttle.is_empty());
        assert!(throttle.take().is_empty());
    }

    #[test]
    fn zero_window_is_due_immediately() {
        let mut throttle = Throttle::new(0);
        throttle.push(7, "x".to_owned());
        assert!(throttle.is_due(7));
    }

    #[test]
    fn string_throttle_joins_terminal_chunks() {
        let mut throttle = Throttle::new(TERMINAL_DATA_FLUSH_MS);
        throttle.push(0, "hel".to_owned());
        throttle.push(1, "lo".to_owned());
        assert_eq!(throttle.take_joined().as_deref(), Some("hello"));

        throttle.push(2, "a".to_owned());
        throttle.push(3, "b".to_owned());
        assert_eq!(throttle.take_joined_with("\n").as_deref(), Some("a\nb"));
        assert_eq!(throttle.take_joined(), None);
    }
}
