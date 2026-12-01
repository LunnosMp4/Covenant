//! In-process command bus between the Slint UI and the application core.
//!
//! This is the native replacement for Electron's `ipcRenderer.invoke` /
//! `webContents.send` pair (see `docs/rust-port/01-main-ipc-audit.md` §1):
//!
//! * the UI thread pushes [`AppCommand`]s into an unbounded tokio channel and
//!   never blocks (sending on an unbounded channel is synchronous);
//! * worker tasks push [`AppEvent`]s back; the UI drains them from a 16 ms
//!   Slint timer, so a burst of tokens is coalesced before it touches the view
//!   model and the event loop never waits on a lock;
//! * every chat stream owns a [`CancellationToken`] so `covenant:chat-cancel`
//!   stays an O(1) operation.
//!
//! [`UiMessage`] also carries two app-local messages the protocol does not
//! model yet (conversation lists). They are kept out of `AppEvent` on purpose:
//! `covenant_core::protocol` is the shared contract and belongs to the core
//! crate. TODO(core): once `ChatEvent::Conversations` exists upstream, delete
//! [`LocalEvent`] and send plain [`AppEvent`]s.

use std::collections::HashMap;

use covenant_core::chat::ChatConversation;
use covenant_core::protocol::{AppCommand, AppEvent, ChatEvent, Rect, Toast, ToastKind, UiError};
use parking_lot::Mutex;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio_util::sync::CancellationToken;

/// How often the UI drains the event channel (`COMMAND_BAR_TICK_MS`).
pub const UI_TICK_MS: u64 = 16;

/// Handle used by the UI (and any core service) to submit commands.
#[derive(Debug, Clone)]
pub struct CommandBus {
    tx: UnboundedSender<AppCommand>,
}

impl CommandBus {
    /// Creates the command channel; the receiver is owned by the dispatcher.
    pub fn channel() -> (Self, UnboundedReceiver<AppCommand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx }, rx)
    }

    /// Sends a command. Returns `false` when the core has shut down.
    pub fn send(&self, command: AppCommand) -> bool {
        self.tx.send(command).is_ok()
    }

    /// Number of queued commands, for diagnostics and tests.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

/// Handle held by the core to push events to the UI thread.
#[derive(Debug, Clone)]
pub struct UiSink {
    tx: UnboundedSender<UiMessage>,
}

impl UiSink {
    /// Creates the UI channel; the receiver is owned by [`UiInbox`].
    pub fn channel() -> (Self, UnboundedReceiver<UiMessage>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx }, rx)
    }

    /// Pushes one protocol event.
    pub fn event(&self, event: AppEvent) {
        let _ = self.tx.send(UiMessage::Event(event));
    }

    /// Pushes one app-local message (protocol gap, see the module docs).
    pub fn local(&self, event: LocalEvent) {
        let _ = self.tx.send(UiMessage::Local(event));
    }

    /// Pushes a user-facing error banner.
    pub fn error(&self, error: UiError) {
        self.event(AppEvent::Error(error));
    }

    /// Pushes a chat event.
    pub fn chat(&self, event: covenant_core::protocol::ChatEvent) {
        self.event(AppEvent::Chat(event));
    }

    /// Pushes a config event.
    pub fn config(&self, event: covenant_core::protocol::ConfigEvent) {
        self.event(AppEvent::Config(event));
    }

    /// Pushes a tasks event.
    pub fn tasks(&self, event: covenant_core::protocol::TasksEvent) {
        self.event(AppEvent::Tasks(event));
    }

    /// Pushes a notes event.
    pub fn notes(&self, event: covenant_core::protocol::NotesEvent) {
        self.event(AppEvent::Notes(event));
    }

    /// Pushes a paste event.
    pub fn paste(&self, event: covenant_core::protocol::PasteEvent) {
        self.event(AppEvent::Paste(event));
    }

    /// Pushes a terminal event.
    pub fn terminal(&self, event: covenant_core::protocol::TerminalEvent) {
        self.event(AppEvent::Terminal(event));
    }

    /// Pushes an MCP event.
    pub fn mcp(&self, event: covenant_core::protocol::McpEvent) {
        self.event(AppEvent::Mcp(event));
    }

    /// Pushes a usage event.
    pub fn usage(&self, event: covenant_core::protocol::UsageEvent) {
        self.event(AppEvent::Usage(event));
    }

    /// Pushes a generative-UI event.
    pub fn ui_event(&self, event: covenant_core::protocol::UiEvent) {
        self.event(AppEvent::Ui(event));
    }

    /// Pushes an error built from a code and message.
    pub fn fail(&self, code: &str, message: impl Into<String>) {
        self.error(UiError::new(code, message));
    }

    /// Pushes a transient toast.
    pub fn toast(&self, message: impl Into<String>, kind: ToastKind) {
        self.event(AppEvent::Toast(Toast {
            message: message.into(),
            kind,
            xp: None,
        }));
    }

    /// Pushes a window effect (the UI thread owns the actual window).
    pub fn effect(&self, effect: UiEffect) {
        let _ = self.tx.send(UiMessage::Effect(effect));
    }
}

/// One message travelling core → UI.
#[derive(Debug, Clone)]
pub enum UiMessage {
    /// Contract event from `covenant_core::protocol`.
    Event(AppEvent),
    /// App-local reply the protocol does not model yet.
    Local(LocalEvent),
    /// Side effect the UI thread must perform on the window.
    Effect(UiEffect),
}

/// Replies that have no `AppEvent` counterpart yet (TODO: see module docs).
#[derive(Debug, Clone, PartialEq)]
pub enum LocalEvent {
    /// Full conversation list, newest first.
    Conversations(Vec<ChatConversation>),
    /// One conversation loaded on demand (`chat:load-conversation`).
    Conversation(Box<ChatConversation>),
}

/// Window side effects. `AppEvent::Window` reports *what happened*; these tell
/// the UI thread *what to do*, because only it owns the Slint window handle.
#[derive(Debug, Clone, PartialEq)]
pub enum UiEffect {
    Show,
    Hide,
    SetPinned(bool),
    /// Grow or shrink the window so the floating surface always fits.
    SetContentHeight(u32),
    SetInteractiveRegions(Vec<Rect>),
    OpenSettings,
    CloseSettings,
    Minimize,
    StartDrag,
    Quit,
    /// Re-apply the palette after a config change.
    ApplyTheme {
        gradient: String,
        texture_intensity: f64,
    },
}

/// Everything drained in one 16 ms tick.
#[derive(Debug, Default)]
pub struct UiBatch {
    /// Protocol events, in arrival order, deltas coalesced.
    pub events: Vec<AppEvent>,
    /// App-local messages, in arrival order.
    pub local: Vec<LocalEvent>,
    /// Window effects, in arrival order.
    pub effects: Vec<UiEffect>,
    /// True when the core dropped its sender: the UI can stop the timer.
    pub closed: bool,
}

impl UiBatch {
    /// True when a tick has nothing to apply (the common idle case).
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.local.is_empty() && self.effects.is_empty()
    }
}

/// UI-side receiver with delta coalescing.
#[derive(Debug)]
pub struct UiInbox {
    rx: UnboundedReceiver<UiMessage>,
    coalescer: DeltaCoalescer,
}

impl UiInbox {
    /// Wraps the receiving half of [`UiSink::channel`].
    pub fn new(rx: UnboundedReceiver<UiMessage>) -> Self {
        Self {
            rx,
            coalescer: DeltaCoalescer::default(),
        }
    }

    /// Drains every queued message without ever blocking.
    pub fn drain(&mut self) -> UiBatch {
        let mut batch = UiBatch::default();
        loop {
            match self.rx.try_recv() {
                Ok(UiMessage::Event(event)) => self.coalescer.push(event),
                Ok(UiMessage::Local(event)) => batch.local.push(event),
                Ok(UiMessage::Effect(effect)) => batch.effects.push(effect),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    batch.closed = true;
                    break;
                }
            }
        }
        batch.events = self.coalescer.drain();
        batch
    }
}

/// Kind of streamed token that can be merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DeltaKind {
    Content,
    Reasoning,
}

/// Merges consecutive token deltas of the same stream.
///
/// The Electron renderer coalesces at 16 ms, so the bus does the same: three
/// `content` deltas queued between two ticks reach the view model as one
/// event. A non-delta event for a stream closes its delta window, so a late
/// delta can never be folded into a finished message.
#[derive(Debug, Default)]
pub struct DeltaCoalescer {
    pending: Vec<AppEvent>,
    open: HashMap<(String, DeltaKind), usize>,
}

impl DeltaCoalescer {
    /// Queues an event, merging it into the previous delta when possible.
    pub fn push(&mut self, event: AppEvent) {
        if let Some((key, delta)) = delta_of(&event) {
            if let Some(index) = self.open.get(&key).copied() {
                if let Some(AppEvent::Chat(existing)) = self.pending.get_mut(index) {
                    match (existing, delta) {
                        (
                            ChatEvent::Delta { delta: current, .. },
                            ChatEvent::Delta { delta: new, .. },
                        )
                        | (
                            ChatEvent::ReasoningDelta { delta: current, .. },
                            ChatEvent::ReasoningDelta { delta: new, .. },
                        ) => {
                            current.push_str(&new);
                            return;
                        }
                        _ => {}
                    }
                }
            }
            self.open.insert(key, self.pending.len());
            self.pending.push(event);
            return;
        }

        if let AppEvent::Chat(chat) = &event {
            if let Some(stream_id) = stream_id_of(chat) {
                self.close_stream(stream_id);
            }
        }
        self.pending.push(event);
    }

    /// Takes every queued event and resets the delta windows.
    pub fn drain(&mut self) -> Vec<AppEvent> {
        self.open.clear();
        std::mem::take(&mut self.pending)
    }

    /// Number of queued events, for tests and diagnostics.
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// True when nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    fn close_stream(&mut self, stream_id: &str) {
        self.open.retain(|(id, _), _| id.as_str() != stream_id);
    }
}

fn delta_of(event: &AppEvent) -> Option<((String, DeltaKind), ChatEvent)> {
    let AppEvent::Chat(chat) = event else {
        return None;
    };
    let (stream_id, kind) = match chat {
        ChatEvent::Delta { stream_id, .. } => (stream_id, DeltaKind::Content),
        ChatEvent::ReasoningDelta { stream_id, .. } => (stream_id, DeltaKind::Reasoning),
        _ => return None,
    };
    Some(((stream_id.clone(), kind), chat.clone()))
}

fn stream_id_of(chat: &ChatEvent) -> Option<&str> {
    match chat {
        ChatEvent::Delta { stream_id, .. }
        | ChatEvent::ReasoningDelta { stream_id, .. }
        | ChatEvent::ReasoningStart { stream_id, .. }
        | ChatEvent::ReasoningTitle { stream_id, .. }
        | ChatEvent::ReasoningEnd { stream_id, .. }
        | ChatEvent::ToolStart { stream_id, .. }
        | ChatEvent::ToolQuery { stream_id, .. }
        | ChatEvent::ToolResult { stream_id, .. }
        | ChatEvent::Sources { stream_id, .. }
        | ChatEvent::UiSurface { stream_id, .. }
        | ChatEvent::Done { stream_id, .. }
        | ChatEvent::Completed { stream_id, .. }
        | ChatEvent::Error { stream_id, .. } => Some(stream_id),
    }
}

/// Live stream tokens, keyed by stream id.
///
/// `covenant:chat-cancel` sends a [`CancellationToken`] cancel; the backend
/// observes it between chunks and reports `Done { stopped: true }`.
#[derive(Debug, Default)]
pub struct CancellationRegistry {
    tokens: Mutex<HashMap<String, CancellationToken>>,
}

impl CancellationRegistry {
    /// Registers a fresh token for `stream_id`, cancelling any previous one.
    pub fn begin(&self, stream_id: &str) -> CancellationToken {
        let token = CancellationToken::new();
        let mut tokens = self.tokens.lock();
        if let Some(previous) = tokens.insert(stream_id.to_string(), token.clone()) {
            previous.cancel();
        }
        token
    }

    /// Cancels a stream; returns whether one was running.
    pub fn cancel(&self, stream_id: &str) -> bool {
        match self.tokens.lock().get(stream_id) {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        }
    }

    /// Forgets a finished stream.
    pub fn finish(&self, stream_id: &str) {
        self.tokens.lock().remove(stream_id);
    }

    /// True when a stream is still registered.
    pub fn is_active(&self, stream_id: &str) -> bool {
        self.tokens.lock().contains_key(stream_id)
    }

    /// Number of registered streams.
    pub fn active(&self) -> usize {
        self.tokens.lock().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use covenant_core::protocol::WindowCommand;

    fn delta(stream: &str, text: &str) -> AppEvent {
        AppEvent::Chat(ChatEvent::Delta {
            stream_id: stream.to_string(),
            delta: text.to_string(),
        })
    }

    fn done(stream: &str) -> AppEvent {
        AppEvent::Chat(ChatEvent::Done {
            stream_id: stream.to_string(),
            usage: None,
            model: None,
            stopped: false,
        })
    }

    /// A test needs a tokio context for the unbounded channel to exist; only
    /// creation is required here, no reactor.
    fn channel() -> (CommandBus, UnboundedReceiver<AppCommand>) {
        CommandBus::channel()
    }

    #[test]
    fn commands_keep_their_order() {
        let (bus, mut rx) = channel();
        assert!(bus.send(AppCommand::Window(WindowCommand::Show)));
        assert!(bus.send(AppCommand::Window(WindowCommand::SetPin(true))));
        assert!(bus.send(AppCommand::Quit));

        let mut seen = Vec::new();
        while let Ok(command) = rx.try_recv() {
            seen.push(command);
        }
        assert_eq!(
            seen,
            vec![
                AppCommand::Window(WindowCommand::Show),
                AppCommand::Window(WindowCommand::SetPin(true)),
                AppCommand::Quit,
            ]
        );
    }

    #[test]
    fn events_keep_their_order() {
        let (sink, rx) = UiSink::channel();
        let mut inbox = UiInbox::new(rx);
        sink.event(delta("s", "a"));
        sink.toast("hi", ToastKind::Info);
        sink.event(done("s"));

        let batch = inbox.drain();
        assert_eq!(batch.events.len(), 3);
        assert!(matches!(
            batch.events[0],
            AppEvent::Chat(ChatEvent::Delta { .. })
        ));
        assert!(matches!(batch.events[1], AppEvent::Toast(_)));
        assert!(matches!(
            batch.events[2],
            AppEvent::Chat(ChatEvent::Done { .. })
        ));
        assert!(batch.local.is_empty());
        assert!(batch.effects.is_empty());
        assert!(!batch.closed);
    }

    #[test]
    fn deltas_are_coalesced_per_stream() {
        let (sink, rx) = UiSink::channel();
        let mut inbox = UiInbox::new(rx);
        sink.event(delta("a", "Hel"));
        sink.event(delta("a", "lo"));
        sink.event(delta("b", "Other"));
        sink.event(delta("a", "!"));

        let batch = inbox.drain();
        assert_eq!(batch.events.len(), 2);
        match &batch.events[0] {
            AppEvent::Chat(ChatEvent::Delta { delta, .. }) => assert_eq!(delta, "Hello!"),
            other => panic!("unexpected event: {other:?}"),
        }
        match &batch.events[1] {
            AppEvent::Chat(ChatEvent::Delta { delta, .. }) => assert_eq!(delta, "Other"),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn a_closed_stream_never_absorbs_late_deltas() {
        let mut coalescer = DeltaCoalescer::default();
        coalescer.push(delta("s", "done"));
        coalescer.push(done("s"));
        coalescer.push(delta("s", "late"));

        let events = coalescer.drain();
        assert_eq!(events.len(), 3);
        match &events[2] {
            AppEvent::Chat(ChatEvent::Delta { delta, .. }) => assert_eq!(delta, "late"),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn reasoning_and_content_deltas_do_not_mix() {
        let mut coalescer = DeltaCoalescer::default();
        coalescer.push(AppEvent::Chat(ChatEvent::ReasoningDelta {
            stream_id: "s".into(),
            delta: "think".into(),
        }));
        coalescer.push(delta("s", "say"));
        assert_eq!(coalescer.len(), 2);
    }

    #[test]
    fn effects_and_locals_are_drained() {
        let (sink, rx) = UiSink::channel();
        let mut inbox = UiInbox::new(rx);
        sink.effect(UiEffect::SetContentHeight(240));
        sink.local(LocalEvent::Conversations(Vec::new()));

        let batch = inbox.drain();
        assert_eq!(batch.effects, vec![UiEffect::SetContentHeight(240)]);
        assert_eq!(batch.local.len(), 1);
        assert!(inbox.drain().is_empty());
    }

    #[test]
    fn cancellation_is_per_stream() {
        let registry = CancellationRegistry::default();
        let first = registry.begin("a");
        let second = registry.begin("b");
        assert!(registry.cancel("a"));
        assert!(first.is_cancelled());
        assert!(!second.is_cancelled());
        assert!(!registry.cancel("missing"));

        // Re-opening a stream replaces (and cancels) the previous token.
        let replaced = registry.begin("a");
        assert!(!replaced.is_cancelled());
        registry.finish("a");
        assert!(!registry.is_active("a"));
        assert_eq!(registry.active(), 1);
    }
}
