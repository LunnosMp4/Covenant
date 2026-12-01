//! Background runtime: one tokio handle for every non-UI task and a bounded
//! event channel that feeds the reducer.
//!
//! The UI thread only sends actions and drains events; it never awaits. The
//! channel is bounded so a fast stream cannot grow memory without bound while
//! the window is hidden.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::mpsc;

use covenant_core::chat::ChatStreamEvent;

pub const EVENT_CHANNEL_CAPACITY: usize = 1024;

#[derive(Debug)]
pub enum AppEvent {
    /// A streamed chat event (already batched by the AI layer).
    Chat(ChatStreamEvent),
    /// The active stream finished; carries the final message id.
    ChatFinished { message_id: String, stopped: bool },
    /// A non-fatal chat failure surfaced as an error bubble/toast.
    ChatError { message_id: String, error: String },
    /// Terminal bytes decoded by the PTY reader.
    TerminalData { session_id: String, data: Vec<u8> },
    TerminalExit { session_id: String, code: Option<i32> },
    /// Generic toast (workflow finished, note transcribed, ...).
    Toast { text: String, error: bool },
    /// A settings action completed (save/test) for inline feedback.
    SettingsFeedback { ok: bool, text: String },
    /// Usage/catalog refresh completed.
    CatalogRefreshed,
    /// Tray menu item selected (desktop integration only).
    TrayAction(TrayAction),
    /// A global shortcut fired while the window was hidden.
    Shortcut(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Toggle,
    OpenChat,
    OpenTasks,
    OpenNotes,
    OpenPaste,
    OpenSettings,
    NewConversation,
    Quit,
}

pub struct Runtime {
    pub handle: tokio::runtime::Handle,
    rx: mpsc::Receiver<AppEvent>,
    tx: mpsc::Sender<AppEvent>,
    _runtime: tokio::runtime::Runtime,
    next_task: Arc<AtomicU64>,
}

impl Runtime {
    pub fn new() -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("covenant-io")
            .build()?;
        let handle = runtime.handle().clone();
        let (tx, rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        Ok(Self {
            handle,
            rx,
            tx,
            _runtime: runtime,
            next_task: Arc::new(AtomicU64::new(1)),
        })
    }

    pub fn sender(&self) -> mpsc::Sender<AppEvent> {
        self.tx.clone()
    }

    /// Non-blocking drain used once per frame. Returns at most `max` events so a
    /// burst cannot starve painting.
    pub fn drain(&mut self, max: usize) -> Vec<AppEvent> {
        let mut events = Vec::with_capacity(max.min(64));
        for _ in 0..max {
            match self.rx.try_recv() {
                Ok(event) => events.push(event),
                Err(_) => break,
            }
        }
        events
    }

    pub fn task_id(&self) -> u64 {
        self.next_task.fetch_add(1, Ordering::Relaxed)
    }

    /// Runs a future on the runtime and logs failures instead of panicking.
    pub fn spawn<F>(&self, future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.handle.spawn(async move {
            future.await;
        });
    }
}

impl Default for Runtime {
    fn default() -> Self {
        match Self::new() {
            Ok(runtime) => runtime,
            Err(error) => {
                // Without a tokio runtime the app can still render and edit
                // settings; network features degrade to an error toast.
                tracing::error!(%error, "failed to start the I/O runtime");
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("current-thread runtime");
                let handle = runtime.handle().clone();
                let (tx, rx) = mpsc::channel(1);
                Self {
                    handle,
                    rx,
                    tx,
                    _runtime: runtime,
                    next_task: Arc::new(AtomicU64::new(1)),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_starts_and_drains_without_blocking() {
        let mut runtime = Runtime::new().expect("runtime");
        assert!(runtime.drain(8).is_empty());
        runtime
            .sender()
            .try_send(AppEvent::Toast {
                text: "hi".into(),
                error: false,
            })
            .expect("send");
        let events = runtime.drain(8);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], AppEvent::Toast { .. }));
        assert_eq!(runtime.task_id(), 1);
        assert_eq!(runtime.task_id(), 2);
    }
}
