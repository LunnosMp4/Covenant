//! Persistence for Covenant.
//!
//! This crate is the I/O boundary of the port: every file the app writes lives
//! under one user-data root and is written atomically. Domain shapes and their
//! normalizers come from `covenant-core`; nothing here re-implements business
//! rules, it only loads, normalizes through core and persists.
//!
//! # Layout
//!
//! ```text
//! <userData>/
//! ├── config.json            AppConfig (normalized on read)
//! ├── preprompts.json        electron-store document (tasks, chats, workflows…)
//! ├── usage-ledger.json      AiUsageEntry[]
//! ├── ai/
//! │   ├── auth.enc          encrypted secret map (fallback for the OS keychain)
//! │   └── auth.key          32-byte local key, 0600
//! ├── code/                 Covenant Code data (owned by the platform/app crates)
//! ├── notes/
//! │   ├── index.json        NoteMeta[]
//! │   ├── <id>.md           Markdown body
//! │   ├── <id>.json         full Note (meeting metadata round-trip)
//! │   └── <id>/segment-0000.webm
//! └── paste/
//!     ├── index.json        {version, entries: PasteItemMeta[]}
//!     ├── blobs/blob-<hash>, thumb-<hash>
//!     └── items/<id>.json   text/html payloads too large for the index
//! ```
//!
//! The root is `COVENANT_USER_DATA` when set (tests and portable installs),
//! otherwise the Electron-compatible per-OS data directory, see
//! [`StorePaths`].
//!
//! # Threading
//!
//! Every API is synchronous and internally serialized with a
//! [`parking_lot::Mutex`]. Callers on an async runtime should wrap calls in
//! `tokio::task::spawn_blocking`; no store method performs async I/O.

pub mod atomic;
pub mod config_store;
pub mod ledger;
pub mod notes_store;
pub mod paste_store;
pub mod paths;
pub mod secrets;
pub mod store;

use std::io;
use std::path::PathBuf;

pub use atomic::{
    read_json, read_json_tolerant, write_bytes_atomic, write_json_atomic, write_json_compact,
    CoalescedWriter, ReadOutcome, ReadStatus, DEFAULT_WRITE_DEBOUNCE,
};
pub use config_store::ConfigStore;
pub use ledger::{
    aggregate, usage_entry, Ledger, UsageAggregate, UsageDayBucket, UsageModelBucket,
    UsageProviderBucket, LEDGER_MAX_AGE_DAYS, MAX_LEDGER_ENTRIES,
};
pub use notes_store::NotesStore;
pub use paste_store::{
    PasteAddInput, PasteAddOutcome, PasteIndex, PasteStore, PurgeResult, PASTE_INDEX_VERSION,
};
pub use paths::StorePaths;
pub use secrets::{FileSecretStore, SecretStore};
pub use store::{DomainStore, StoreDocument, MAX_CONVERSATIONS};

/// Errors raised by the persistence layer.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// A filesystem operation failed.
    #[error("I/O error at {path}: {source}")]
    Io {
        /// File or directory that was being accessed.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// A JSON document could not be parsed or serialized.
    #[error("JSON error at {path}: {source}")]
    Json {
        /// File that failed to serialize or parse.
        path: PathBuf,
        /// Underlying serde error.
        #[source]
        source: serde_json::Error,
    },
    /// A note id does not match the `[a-zA-Z0-9-]{1,80}` pattern.
    #[error("invalid note id: {0}")]
    InvalidNoteId(String),
    /// A note id was valid but no note exists on disk.
    #[error("note not found: {0}")]
    NoteNotFound(String),
    /// A paste payload is missing or unusable.
    #[error("invalid paste item: {0}")]
    InvalidPasteItem(String),
    /// The caller supplied something the store cannot represent.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// A secret could not be read or written.
    #[error("secret storage error: {0}")]
    Secret(String),
    /// Encryption or decryption failed.
    #[error("cryptography error: {0}")]
    Crypto(String),
    /// No platform data directory could be resolved.
    #[error("cannot resolve the user data directory")]
    NoUserDataDir,
}

impl StoreError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    pub(crate) fn json(path: impl Into<PathBuf>, source: serde_json::Error) -> Self {
        Self::Json {
            path: path.into(),
            source,
        }
    }
}

/// Current Unix time in milliseconds.
///
/// Clock reads are injected everywhere else; this is the one place that touches
/// the wall clock, for callers that do not have a timestamp handy.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or_default()
}

/// Milliseconds in a day, used by retention and usage bucketing.
pub(crate) const MS_PER_DAY: i64 = 86_400_000;
