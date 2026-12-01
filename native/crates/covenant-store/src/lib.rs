//! Atomic local persistence for Covenant.
//!
//! This crate ports the Electron main-process storage layer to Rust:
//!
//! * [`config_store`] — normalized `config.json`
//! * [`app_store`] — the `store.json` domain document (preprompts, workflows,
//!   conversations, tasks/gamification, legacy notes, Code projects)
//! * [`note_store`] — `notes/<id>/note.json`, `content.md`, audio segments and
//!   the `notes-index.json` metadata index
//! * [`paste_store`] — clipboard history index, payload files and image blobs
//! * [`usage_ledger`] — buffered `ai-usage.json` ledger and chart aggregations
//!
//! Every write is crash-safe (temp file + fsync + rename + directory fsync on
//! Unix), corrupt documents are quarantined and recovered from `<file>.bak`
//! when possible, and no library function panics. Secrets stay in the files
//! they belong to and are never logged.

#![forbid(unsafe_code)]

pub mod app_store;
pub mod config_store;
pub mod json;
pub mod note_store;
pub mod paste_store;
pub mod paths;
pub mod usage_ledger;

pub use app_store::{
    AppStore, AppStoreDoc, CodeConnection, CodeConnectionKind, CodeSshAuthMethod,
    MAX_CODE_CONNECTIONS, MAX_CODE_PROJECTS,
};
pub use config_store::ConfigStore;
pub use json::{
    backup_path, ensure_dir, now_ms, read_bytes, read_json, read_json_or, read_text, read_value,
    remove_dir_all, remove_file, write_bytes, write_json, write_json_compact, write_text,
    StoreError,
};
pub use note_store::{normalize_note_meta, validate_note_id, NoteIndex, NoteStore};
pub use paste_store::{
    normalize_stored_meta, PasteAddInput, PasteIndex, PasteStore, PASTE_INDEX_VERSION,
};
pub use paths::DataPaths;
pub use usage_ledger::{
    normalize_usage_entry, normalize_usage_range_days, AiUsageEntry, AiUsageKind, RecordUsageInput,
    UsageDayPoint, UsageGroup, UsageLedger, UsageMetrics, UsageModelBreakdown,
    UsageServiceBreakdown, UsageStoreDoc, DEFAULT_USAGE_RANGE_DAYS, MAX_USAGE_AGE_MS,
    MAX_USAGE_ENTRIES, USAGE_RANGE_OPTIONS,
};
