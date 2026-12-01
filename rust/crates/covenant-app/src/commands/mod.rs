//! Command dispatch: the native equivalent of `registerIpc()`
//! (`src/main/ipc/index.ts:16-31`).
//!
//! One module per domain, one method per [`AppCommand`] family. Everything
//! blocking (config, JSON stores, ledger) runs through
//! [`tokio::task::spawn_blocking`], so the UI thread never waits on a lock and
//! the runtime keeps other commands flowing.
//!
//! Features whose owner crate is not ported yet never `todo!()`: they answer
//! [`AppEvent::Error`] with code `NOT_IMPLEMENTED` and a message naming the
//! missing piece, so the UI can show it and the parity report can grep for it.

pub mod chat;
pub mod config;
pub mod mcp;
pub mod notes;
pub mod paste;
pub mod tasks;
pub mod terminal;
pub mod ui;
pub mod usage;
pub mod window;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use covenant_core::protocol::{AppCommand, UiError};
use covenant_store::{
    ConfigStore, DomainStore, FileSecretStore, Ledger, NotesStore, PasteStore, SecretStore,
    StoreError, StorePaths,
};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::bus::{CancellationRegistry, UiEffect, UiSink};
use crate::chat_backend::ChatBackend;

/// Store handles and the chat backend, shared by every dispatched command.
pub struct Services {
    pub config: Arc<ConfigStore>,
    pub domain: Arc<DomainStore>,
    pub notes: Arc<NotesStore>,
    pub paste: Arc<PasteStore>,
    pub ledger: Arc<Ledger>,
    pub secrets: Arc<dyn SecretStore>,
    pub backend: Arc<dyn ChatBackend>,
    pub cancellation: Arc<CancellationRegistry>,
}

impl Services {
    /// Opens every store under `paths`.
    pub fn new(
        paths: &StorePaths,
        backend: Arc<dyn ChatBackend>,
        cancellation: Arc<CancellationRegistry>,
    ) -> Self {
        Self {
            config: Arc::new(ConfigStore::new(paths)),
            domain: Arc::new(DomainStore::new(paths)),
            notes: Arc::new(NotesStore::new(paths)),
            paste: Arc::new(PasteStore::new(paths)),
            ledger: Arc::new(Ledger::new(paths)),
            secrets: Arc::new(FileSecretStore::new(paths)),
            backend,
            cancellation,
        }
    }

    /// Convenience for tests and the offline build: every store under `paths`.
    pub fn offline(paths: &StorePaths, cancellation: Arc<CancellationRegistry>) -> Self {
        Self::new(paths, crate::chat_backend::default_backend(), cancellation)
    }
}

/// Routes [`AppCommand`]s to the domain handlers.
#[derive(Clone)]
pub struct Dispatcher {
    pub(crate) services: Arc<Services>,
    pub(crate) ui: UiSink,
    visible: Arc<AtomicBool>,
    pinned: Arc<AtomicBool>,
}

impl Dispatcher {
    /// Builds a dispatcher. The window starts visible: `ui.run()` shows it.
    pub fn new(services: Arc<Services>, ui: UiSink) -> Self {
        Self {
            services,
            ui,
            visible: Arc::new(AtomicBool::new(true)),
            pinned: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Handles one command. Never panics: failures become UI events.
    pub async fn dispatch(&self, command: AppCommand) {
        match command {
            AppCommand::Window(command) => self.window(command).await,
            AppCommand::Config(command) => self.config(command).await,
            AppCommand::Chat(command) => self.chat(command).await,
            AppCommand::Tasks(command) => self.tasks(command).await,
            AppCommand::Notes(command) => self.notes(command).await,
            AppCommand::Paste(command) => self.paste(command).await,
            AppCommand::Terminal(command) => self.terminal(command).await,
            AppCommand::Mcp(command) => self.mcp(command).await,
            AppCommand::Usage(command) => self.usage(command).await,
            AppCommand::Ui(command) => self.ui_command(command).await,
            AppCommand::Quit => self.quit(),
        }
    }

    /// Runs the command loop until every sender is dropped.
    pub async fn run(self, mut commands: UnboundedReceiver<AppCommand>) {
        while let Some(command) = commands.recv().await {
            let dispatcher = self.clone();
            // One task per command: a slow network call cannot starve the
            // window commands, and cancellation stays responsive.
            tokio::spawn(async move { dispatcher.dispatch(command).await });
        }
        tracing::debug!("command bus closed");
    }

    /// Window visibility tracked by the dispatcher (the Slint window lives on
    /// the UI thread; this is the mirror used by `Toggle` and `blur` logic).
    pub(crate) fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Relaxed);
    }

    /// Current visibility mirror.
    pub(crate) fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Relaxed)
    }

    /// Current pin mirror.
    pub(crate) fn is_pinned(&self) -> bool {
        self.pinned.load(Ordering::Relaxed)
    }

    fn quit(&self) {
        tracing::info!("quit requested");
        self.ui.effect(UiEffect::Quit);
    }

    /// Runs a synchronous store closure on the blocking pool.
    pub(crate) async fn blocking<T, F>(&self, what: &'static str, action: F) -> Result<T, UiError>
    where
        F: FnOnce() -> Result<T, StoreError> + Send + 'static,
        T: Send + 'static,
    {
        match tokio::task::spawn_blocking(action).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(error)) => Err(UiError::new("STORE", format!("{what}: {error}"))),
            Err(error) => Err(UiError::new(
                "STORE",
                format!("{what}: blocking task failed: {error}"),
            )),
        }
    }

    /// Reports a missing feature once, through the standard error event.
    pub(crate) fn not_implemented(&self, code: &str, message: impl Into<String>) {
        tracing::info!(code, "not implemented");
        self.ui
            .event(covenant_core::protocol::AppEvent::Error(UiError::new(
                "NOT_IMPLEMENTED",
                message,
            )));
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::bus::{CommandBus, UiInbox};
    use crate::commands::Dispatcher;
    use covenant_core::protocol::AppEvent;
    use std::path::PathBuf;
    use tokio::sync::mpsc::UnboundedReceiver;

    /// Dispatcher + inbox over a throwaway user-data root.
    pub(crate) struct Harness {
        pub dispatcher: Dispatcher,
        pub bus: CommandBus,
        pub commands: UnboundedReceiver<AppCommand>,
        pub inbox: UiInbox,
        pub root: PathBuf,
    }

    impl Harness {
        pub(crate) fn new(root: PathBuf, backend: Arc<dyn ChatBackend>) -> Self {
            let paths = StorePaths::from_root(&root);
            paths.ensure().expect("user data tree");
            let cancellation = Arc::new(CancellationRegistry::default());
            let services = Arc::new(Services::new(&paths, backend, cancellation));
            let (bus, commands) = CommandBus::channel();
            let (sink, receiver) = UiSink::channel();
            Self {
                dispatcher: Dispatcher::new(services, sink),
                bus,
                commands,
                inbox: UiInbox::new(receiver),
                root,
            }
        }

        pub(crate) fn events(&mut self) -> Vec<AppEvent> {
            self.inbox.drain().events
        }

        pub(crate) fn send(&self, command: AppCommand) {
            assert!(self.bus.send(command));
        }

        pub(crate) async fn run(&self, command: AppCommand) {
            self.dispatcher.dispatch(command).await;
        }
    }

    /// Temp directory: `tempfile` is a dev-dependency only.
    pub(crate) fn temp_root(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("covenant-app-test-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp root");
        dir
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}
