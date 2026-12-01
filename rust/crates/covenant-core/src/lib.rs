//! Covenant domain core.
//!
//! Every module in this crate is **pure**: no filesystem, no network, no
//! clock reads beyond explicitly injected timestamps, no globals. That keeps
//! the business rules unit-testable without a display or a running app, and
//! lets the platform, network and UI crates stay thin adapters.
//!
//! The TypeScript sources these modules replace are listed in
//! `docs/rust-port/02-business-core-audit.md`; field names, defaults and error
//! strings are normative.

pub mod attachments;
pub mod chat;
pub mod code;
pub mod config;
pub mod conversation;
pub mod launcher;
pub mod mcp;
pub mod models;
pub mod notes;
pub mod paste;
pub mod preprompt;
pub mod prompts;
pub mod protocol;
pub mod proxy;
pub mod search;
pub mod secrets;
pub mod settings;
pub mod stream;
pub mod tasks;
pub mod terminal;
pub mod text;
pub mod theme;
pub mod ui;
pub mod usage;
pub mod workflow;

pub use config::{normalize_config, AppConfig};
pub use settings::{
    ButtonVisibility, CodeSettings, NotesSettings, PasteManagerSettings, ShortcutConfig,
};
