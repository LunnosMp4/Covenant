//! ANSI / OSC parsing and shell sentinel tracking for the terminal panel.
//!
//! The normative implementation lives in [`covenant_core::terminal`] (ported
//! from `src/main/terminal/ansi.ts`, `shellIntegration.ts` and
//! `sessionState.ts`). This module re-exports it for platform callers and adds
//! the one stateful piece the PTY reader needs on top: a bounded raw tail that
//! survives read boundaries, so a marker split across two `read()` calls is
//! still detected.
//!
//! Stripping is only for the AI-facing state model; the renderer keeps the raw
//! byte stream for its own terminal emulator.

use covenant_core::terminal::SentinelMatch;

pub use covenant_core::terminal::{
    classify_shell, command_terminator, extract_all_osc7_cwd, extract_osc7_cwd, extract_sentinel,
    strip_ansi, wrap_command, wrap_command_with_token, FeedOutcome, SentinelMatch as Sentinel,
    ShellKind, ShellStateTracker, WrappedCommand, DEFAULT_READ_LINES, DEFAULT_READ_SINCE_LINES,
    MARKER_BUFFER_LIMIT, MAX_OUTPUT_CHARS, MAX_READ_LINES,
};

/// Raw marker tail kept across PTY reads.
///
/// The shell state tracker already owns one of these internally; exposing it
/// separately lets the PTY layer detect completion before/without feeding a
/// tracker (for example while the session is being torn down).
#[derive(Debug, Clone, Default)]
pub struct MarkerTail {
    buffer: String,
}

impl MarkerTail {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a chunk and returns the retained tail.
    ///
    /// Only the last [`MARKER_BUFFER_LIMIT`] characters are kept, mirroring
    /// `(markerBuffer + chunk).slice(-MARKER_BUFFER_LIMIT)` in the TypeScript
    /// tracker.
    pub fn push(&mut self, chunk: &str) -> &str {
        if chunk.is_empty() {
            return &self.buffer;
        }
        let mut combined = String::with_capacity(self.buffer.len() + chunk.len());
        combined.push_str(&self.buffer);
        combined.push_str(chunk);
        let length = combined.chars().count();
        if length > MARKER_BUFFER_LIMIT {
            self.buffer = combined
                .chars()
                .skip(length - MARKER_BUFFER_LIMIT)
                .collect();
        } else {
            self.buffer = combined;
        }
        &self.buffer
    }

    pub fn as_str(&self) -> &str {
        &self.buffer
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
    }

    /// Finds and removes the first completion sentinel from the tail.
    pub fn take_sentinel(&mut self) -> Option<SentinelMatch> {
        let sentinel = extract_sentinel(&self.buffer)?;
        self.buffer = self.buffer.replacen(sentinel.raw.as_str(), "", 1);
        Some(sentinel)
    }

    /// Latest OSC 7 cwd reported in the retained tail.
    pub fn latest_cwd(&self) -> Option<String> {
        extract_all_osc7_cwd(&self.buffer).pop()
    }
}

/// Wraps an agent command and appends the shell's submit terminator.
///
/// The terminator is always `\r` (a carriage return, never `\n`): a PTY in
/// canonical mode treats `\n` as a literal newline inside the line editor.
pub fn wrap_and_submit(shell_path: &str, command: &str) -> (WrappedCommand, String) {
    let wrapped = wrap_command(shell_path, command);
    let line = format!("{}{}", &wrapped.wrapped, command_terminator(shell_path));
    (wrapped, line)
}

/// Deterministic variant of [`wrap_and_submit`] used by tests and replay.
pub fn wrap_and_submit_with_token(
    shell_path: &str,
    command: &str,
    token: &str,
) -> (WrappedCommand, String) {
    let wrapped = wrap_command_with_token(shell_path, command, token);
    let line = format!("{}{}", &wrapped.wrapped, command_terminator(shell_path));
    (wrapped, line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_ansi_removes_sgr_osc_and_csi_sequences() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m"), "red");
        assert_eq!(strip_ansi("\x1b[1;32mgreen\x1b[m"), "green");
        assert_eq!(strip_ansi("plain text"), "plain text");
        assert_eq!(
            strip_ansi("\x1b]8;;https://example.com\x07link\x1b]8;;\x07"),
            "link"
        );
        assert_eq!(strip_ansi("\x1b[2K\x1b[1Gfoo"), "foo");
        assert_eq!(strip_ansi("\x1b[?25lhidden\x1b[?25h"), "hidden");
    }

    #[test]
    fn osc7_cwd_supports_bel_and_st_and_percent_decoding() {
        assert_eq!(
            extract_osc7_cwd("\x1b]7;file://host/Users/me/My%20Docs\x07"),
            Some("/Users/me/My Docs".to_string())
        );
        assert_eq!(
            extract_osc7_cwd("\x1b]7;file://localhost/tmp/project\x1b\\"),
            Some("/tmp/project".to_string())
        );
        assert_eq!(extract_osc7_cwd("no marker"), None);
        assert_eq!(
            extract_all_osc7_cwd("\x1b]7;file://h/a\x07\x1b]7;file://h/b\x07"),
            vec!["/a".to_string(), "/b".to_string()]
        );
    }

    #[test]
    fn sentinel_parsing_carries_token_exit_and_cwd() {
        let found = extract_sentinel("\x1b]1337;Covenant;abc-123;1;/tmp/caf%C3%A9\x07")
            .expect("sentinel");
        assert_eq!(found.token, "abc-123");
        assert_eq!(found.exit_code, 1);
        assert_eq!(found.cwd, "/tmp/café");
        assert_eq!(found.raw, "\x1b]1337;Covenant;abc-123;1;/tmp/caf%C3%A9\x07");
        assert!(extract_sentinel("nothing").is_none());
    }

    #[test]
    fn tail_buffer_detects_a_marker_split_across_chunks() {
        let mut tail = MarkerTail::new();
        tail.push("\x1b]1337;Cov");
        assert!(tail.take_sentinel().is_none());
        tail.push("enant;tok;0;/work\x07");
        let sentinel = tail.take_sentinel().expect("split sentinel");
        assert_eq!(sentinel.token, "tok");
        assert_eq!(sentinel.cwd, "/work");
        assert!(tail.as_str().is_empty());
    }

    #[test]
    fn tail_buffer_keeps_only_the_last_4096_characters() {
        let mut tail = MarkerTail::new();
        tail.push(&"x".repeat(5_000));
        assert_eq!(tail.as_str().chars().count(), MARKER_BUFFER_LIMIT);
        tail.push("end");
        assert!(tail.as_str().ends_with("end"));
    }

    #[test]
    fn tail_buffer_reports_the_latest_osc7_cwd() {
        let mut tail = MarkerTail::new();
        tail.push("\x1b]7;file://h/one\x07");
        assert_eq!(tail.latest_cwd(), Some("/one".to_string()));
        tail.push("\x1b]7;file://h/two\x07");
        assert_eq!(tail.latest_cwd(), Some("/two".to_string()));
    }

    #[test]
    fn tracker_applies_a_sentinel_split_across_reads() {
        let mut tracker = ShellStateTracker::new("s1", "/bin/zsh", "/start", 1);
        tracker.mark_command_start("echo hi", 2);
        assert!(tracker.state().running);

        tracker.feed("output\r\n\x1b]1337;Cov", 3);
        assert!(tracker.state().running);
        let outcome = tracker.feed("enant;tok-1;3;/tmp/after%20space\x07\r\n", 4);
        let sentinel = outcome.sentinel.expect("sentinel");
        assert_eq!(sentinel.token, "tok-1");

        let state = tracker.state();
        assert!(!state.running);
        assert_eq!(state.last_exit_code, Some(3));
        assert_eq!(state.cwd, "/tmp/after space");
        assert_eq!(state.last_command.as_deref(), Some("echo hi"));
    }

    #[test]
    fn tracker_updates_cwd_from_osc7_without_a_command() {
        let mut tracker = ShellStateTracker::new("s1", "bash", "/old", 0);
        let outcome = tracker.feed("\x1b]7;file://host/new%20dir\x07$ ", 10);
        assert!(outcome.state_changed);
        assert_eq!(tracker.state().cwd, "/new dir");
        assert_eq!(tracker.state().shell, "bash");
    }

    #[test]
    fn output_ring_is_bounded_and_keeps_the_tail() {
        let mut tracker = ShellStateTracker::new("s1", "bash", "/", 0);
        let chunk = "a".repeat(250_000);
        tracker.feed(&chunk, 1);
        assert_eq!(tracker.output_length(), MAX_OUTPUT_CHARS);
        assert_eq!(tracker.read(MAX_READ_LINES).len(), MAX_OUTPUT_CHARS);
        assert_eq!(tracker.read_since(0, 400).len(), MAX_OUTPUT_CHARS);
    }

    #[test]
    fn read_and_read_since_follow_the_source_semantics() {
        let mut tracker = ShellStateTracker::new("s1", "bash", "/", 0);
        tracker.feed("line1\nline2\nline3", 1);
        assert_eq!(tracker.read(2), "line2\nline3");
        assert_eq!(tracker.output_length(), 17);
        assert_eq!(tracker.read_since(6, 200), "line2\nline3");
        assert_eq!(tracker.read_since(12, 200), "line3");
        assert_eq!(tracker.read_since(999, 200), "");
    }

    #[test]
    fn posix_wrapping_emits_the_sentinel_without_raw_control_bytes() {
        let (wrapped, line) =
            wrap_and_submit_with_token("/bin/bash", "ls -la", "token-1");
        assert!(wrapped.supported);
        assert_eq!(wrapped.token, "token-1");
        assert_eq!(
            wrapped.wrapped,
            "ls -la ; printf '\\033]1337;Covenant;%s;%s;%s\\007' 'token-1' \"$?\" \"$PWD\""
        );
        assert!(!wrapped.wrapped.contains('\x1b'));
        assert!(line.ends_with('\r'));
        assert_eq!(command_terminator("/bin/bash"), "\r");
    }

    #[test]
    fn powershell_wrapping_embeds_the_token_and_exit_code() {
        let (wrapped, line) = wrap_and_submit_with_token("pwsh.exe", "Get-Date", "tok");
        assert!(wrapped.supported);
        assert!(wrapped.wrapped.starts_with("Get-Date; "));
        assert!(wrapped.wrapped.contains("$__covEc"));
        assert!(wrapped.wrapped.contains("]1337;Covenant;tok;"));
        assert!(wrapped.wrapped.contains("$($PWD.Path)"));
        assert!(line.ends_with('\r'));
    }

    #[test]
    fn cmd_is_classified_as_unsupported() {
        let (wrapped, line) = wrap_and_submit_with_token("C:\\Windows\\System32\\cmd.exe", "dir", "tok");
        assert!(!wrapped.supported);
        assert!(wrapped.token.is_empty());
        assert_eq!(wrapped.wrapped, "dir");
        assert_eq!(line, "dir\r");
        assert_eq!(classify_shell("/bin/zsh"), ShellKind::Posix);
        assert_eq!(classify_shell("pwsh"), ShellKind::PowerShell);
        assert_eq!(classify_shell("PowerShell.exe"), ShellKind::PowerShell);
        assert_eq!(classify_shell("cmd.exe"), ShellKind::Cmd);
    }

    #[test]
    fn generated_wrap_command_uses_a_unique_token() {
        let first = wrap_command("/bin/sh", "true");
        let second = wrap_command("/bin/sh", "true");
        assert!(first.supported);
        assert_ne!(first.token, second.token);
        assert!(first.wrapped.contains(&first.token));
    }
}
