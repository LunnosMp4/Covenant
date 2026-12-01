//! Host integration primitives for Covenant.
//!
//! This crate is the thin, platform-aware layer that the native shell sits on
//! top of. Everything that can be decided without a display, a network or an
//! operating system lives in [`covenant_core`]; the modules below either wrap
//! those pure rules (ANSI/sentinel tracking, approvals, terminal dimensions) or
//! own the parts that genuinely need the host:
//!
//! | Module | Responsibility |
//! |---|---|
//! | [`geometry`] | command-bar / settings layout on arbitrary work areas |
//! | [`pointer`] | click-through region normalization, hit testing and the 40 ms poll |
//! | [`shortcuts`] | Electron accelerator parsing, canonical display, conflicts |
//! | [`ansi`] | re-exported ANSI/OSC/sentinel rules plus a chunk tail buffer |
//! | [`approval`] | destructive-command rules and `terminal_run` validation |
//! | [`pty`] | `portable-pty` sessions (behind a testable trait) and grid snapshots |
//! | [`proxy`] | proxy precedence, URL parsing, Chromium rules, localhost bypass |
//! | [`apps`] | Linux `.desktop`, macOS `.app`, Windows Start Menu discovery |
//! | [`fonts`] | system font families and the terminal-font fallback chain |
//! | [`secrets`] | AES-256-GCM envelopes with a `0600` key file |
//! | [`paths`] | Electron-compatible userData/cache/log paths and protocol URLs |
//!
//! Library code never panics on untrusted input: renderer payloads, files and
//! protocol URLs are all normalized or rejected with a typed error.

#![forbid(unsafe_code)]

pub mod ansi;
pub mod approval;
pub mod apps;
pub mod fonts;
pub mod geometry;
pub mod paths;
pub mod pointer;
pub mod proxy;
pub mod pty;
pub mod secrets;
pub mod shortcuts;

/// Re-export of the host geometry primitives shared by the layout and click
/// through paths. Renderer rectangles are expressed in the same coordinate
/// space, so a single type keeps conversions explicit.
pub use geometry::{Point, Rect, Size};
