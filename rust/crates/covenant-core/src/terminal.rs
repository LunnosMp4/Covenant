//! Terminal domain: ANSI parsing, shell integration, session state, approvals,
//! dimension bounds and the terminal tool definitions.
//!
//! Ported from `src/main/terminal/ansi.ts`, `shellIntegration.ts`,
//! `sessionState.ts`, `approval.ts`, `tools.ts` and `src/shared/terminal/`
//! (`terminal.ts`, `dimensions.ts`, `tools.ts`). Field names, thresholds and
//! user-visible strings are normative (`docs/rust-port/02-business-core-audit.md`
//! §2.9 and §3.10).
//!
//! The tracker is deliberately clock-free: every mutating call takes the
//! current epoch-millisecond timestamp, so the session model can be replayed in
//! tests. Terminal I/O itself lives in `covenant-platform`.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

/// Bounded AI-facing output (`MAX_OUTPUT_CHARS = 200_000`).
pub const MAX_OUTPUT_CHARS: usize = 200_000;
/// Upper bound for [`ShellStateTracker::read`] (`MAX_READ_LINES = 400`).
pub const MAX_READ_LINES: usize = 400;
/// Default line count for [`ShellStateTracker::read`] (`lineCount = 80`).
pub const DEFAULT_READ_LINES: usize = 80;
/// Default cap for [`ShellStateTracker::read_since`] (`maxLines = 200`).
pub const DEFAULT_READ_SINCE_LINES: usize = 200;
/// Raw tail kept so markers split across PTY reads are still found.
pub const MARKER_BUFFER_LIMIT: usize = 4_096;

/// `MAX_TERMINAL_TOOL_OUTPUT`: cap for the text returned to the model.
pub const MAX_TERMINAL_TOOL_OUTPUT: usize = 6_000;
/// `terminal_run` rejects commands longer than this.
pub const MAX_TERMINAL_COMMAND_LENGTH: usize = 4_000;
/// `APPROVAL_TIMEOUT_MS`: approval requests are rejected after two minutes.
pub const APPROVAL_TIMEOUT_MS: i64 = 120_000;
/// Agent commands time out after 60 s (`'Command timed out after 60s.'`).
pub const TERMINAL_COMMAND_TIMEOUT_MS: i64 = 60_000;

// ── Shared types (`src/shared/terminal/terminal.ts`) ──────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalStartResult {
    pub session_id: String,
    pub pid: u32,
    pub shell: String,
    pub created: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalExitPayload {
    pub session_id: String,
    pub exit_code: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
}

/// Structured snapshot of a live shell session, derived from the PTY stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSessionState {
    pub session_id: String,
    pub shell: String,
    pub cwd: String,
    pub last_command: Option<String>,
    pub last_exit_code: Option<i32>,
    pub running: bool,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalStateEvent {
    pub session_id: String,
    pub state: TerminalSessionState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalCommandResult {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub cwd: String,
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `type TerminalApprovalReply = 'once' | 'always' | 'reject'`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalApprovalReply {
    Once,
    Always,
    Reject,
}

impl TerminalApprovalReply {
    /// Strict parse of the renderer's reply (`terminal:approval-reply`), which
    /// is typed as the union but crosses IPC as a plain string.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "once" => Some(TerminalApprovalReply::Once),
            "always" => Some(TerminalApprovalReply::Always),
            "reject" => Some(TerminalApprovalReply::Reject),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            TerminalApprovalReply::Once => "once",
            TerminalApprovalReply::Always => "always",
            TerminalApprovalReply::Reject => "reject",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalApprovalRequest {
    pub request_id: String,
    pub session_id: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub destructive: bool,
    pub cwd: String,
}

// ── ANSI parsing (`src/main/terminal/ansi.ts`) ────────────────────────────────

/// CSI / OSC / other escape sequences, ported from `ansi-regex`.
const ANSI_SOURCE: &str = concat!(
    r"[\x1B\x9B][\[\]()#;?]*",
    r"(?:(?:[a-zA-Z0-9]*(?:;[-a-zA-Z0-9/#&.:=?%@~_]*)*)?\x07",
    r"|(?:(?:[0-9]{1,4}(?:;[0-9]{0,4})*)?[0-9A-PR-TZcf-nq-uy=><~]))"
);

static ANSI_PATTERN: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(ANSI_SOURCE).ok());

/// OSC 7 reports the shell's working directory:
/// `ESC ] 7 ; file://<host><path> BEL|ST`.
const OSC7_SOURCE: &str = r"\x1B\]7;file://[^\x07\x1B]*?(/[^\x07\x1B]*)(?:\x07|\x1B\\)";
/// Sentinel emitted by wrapped commands:
/// `ESC ] 1337 ; Covenant ; <token> ; <exit> ; <cwd> BEL|ST`.
const SENTINEL_SOURCE: &str =
    r"\x1B\]1337;Covenant;([^;\x07\x1B]+);(-?\d+);([^\x07\x1B]*)(?:\x07|\x1B\\)";

static OSC7_PATTERN: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(OSC7_SOURCE).ok());
static SENTINEL_PATTERN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(SENTINEL_SOURCE).ok());

/// `stripAnsi(input)`: removes SGR colors as well as OSC (BEL or ST terminated).
///
/// Stripping is only for the AI-facing state model and the ring buffer; the
/// renderer keeps the raw stream for its own terminal emulator.
pub fn strip_ansi(input: &str) -> String {
    match ANSI_PATTERN.as_ref() {
        Some(pattern) => pattern.replace_all(input, "").into_owned(),
        None => input.to_string(),
    }
}

/// `decodeURIComponent` that leaves malformed escapes untouched.
fn decode_cwd(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                decoded.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(decoded).unwrap_or_else(|_| raw.to_string())
}

/// `extractOsc7Cwd(input)`: the last-reported working directory, if any.
pub fn extract_osc7_cwd(input: &str) -> Option<String> {
    let pattern = OSC7_PATTERN.as_ref()?;
    pattern
        .captures(input)
        .and_then(|captures| captures.get(1))
        .map(|matched| decode_cwd(matched.as_str()))
}

/// `extractAllOsc7Cwd(input)`: every OSC 7 path, oldest first.
pub fn extract_all_osc7_cwd(input: &str) -> Vec<String> {
    let Some(pattern) = OSC7_PATTERN.as_ref() else {
        return Vec::new();
    };
    pattern
        .captures_iter(input)
        .filter_map(|captures| captures.get(1))
        .map(|matched| decode_cwd(matched.as_str()))
        .collect()
}

/// One parsed command sentinel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentinelMatch {
    pub token: String,
    pub exit_code: i32,
    pub cwd: String,
    /// The raw escape sequence, so the tracker can remove it from its buffer.
    pub raw: String,
}

/// `extractSentinel(input)`: token, exit code and resulting cwd.
pub fn extract_sentinel(input: &str) -> Option<SentinelMatch> {
    let pattern = SENTINEL_PATTERN.as_ref()?;
    let captures = pattern.captures(input)?;
    let token = captures.get(1)?.as_str().to_string();
    let exit_code = captures.get(2)?.as_str().parse::<i32>().ok()?;
    let cwd = decode_cwd(captures.get(3)?.as_str());
    let raw = captures.get(0)?.as_str().to_string();
    Some(SentinelMatch {
        token,
        exit_code,
        cwd,
        raw,
    })
}

// ── Shell integration (`src/main/terminal/shellIntegration.ts`) ───────────────

/// `type ShellKind = 'powershell' | 'cmd' | 'posix'`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ShellKind {
    PowerShell,
    Cmd,
    Posix,
}

impl ShellKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ShellKind::PowerShell => "powershell",
            ShellKind::Cmd => "cmd",
            ShellKind::Posix => "posix",
        }
    }
}

/// A command line plus the sentinel contract it was wrapped with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedCommand {
    /// Full command line to write to the PTY (without the trailing Enter).
    pub wrapped: String,
    /// Sentinel token, empty when the shell cannot emit one.
    pub token: String,
    /// False for shells where completion cannot be detected (cmd.exe).
    pub supported: bool,
}

/// Last path segment of a shell path (`/[^/\\]+$/`).
fn shell_name(shell_path: &str) -> &str {
    shell_path.rsplit(['/', '\\']).next().unwrap_or(shell_path)
}

/// `classifyShell(shellPath)`.
pub fn classify_shell(shell_path: &str) -> ShellKind {
    let name = shell_name(shell_path).to_lowercase();
    if name.starts_with("pwsh") || name.starts_with("powershell") {
        return ShellKind::PowerShell;
    }
    if name.starts_with("cmd") {
        return ShellKind::Cmd;
    }
    ShellKind::Posix
}

/// `wrapCommand(shellPath, command)` with an explicit sentinel token.
///
/// Prefer this constructor in tests and in any caller that needs a deterministic
/// token; [`wrap_command`] generates a UUID v4 like the TypeScript version.
pub fn wrap_command_with_token(shell_path: &str, command: &str, token: &str) -> WrappedCommand {
    match classify_shell(shell_path) {
        ShellKind::Posix => {
            // IMPORTANT: keep the input line printable. Raw ESC/BEL bytes typed
            // into a shell are interpreted by the line editor (ZLE/readline)
            // and break the quoted string, so printf emits them at execution
            // time.
            WrappedCommand {
                wrapped: format!(
                    "{command} ; printf '\\033]1337;Covenant;%s;%s;%s\\007' '{token}' \"$?\" \"$PWD\""
                ),
                token: token.to_string(),
                supported: true,
            }
        }
        ShellKind::PowerShell => {
            let mut wrapped = String::new();
            wrapped.push_str(command);
            wrapped.push_str("; $__covEc = if ($LASTEXITCODE -ne $null) { $LASTEXITCODE } elseif ($?) { 0 } else { 1 }; ");
            wrapped.push_str("[Console]::Write(([char]27 + \"]1337;Covenant;");
            wrapped.push_str(token);
            wrapped.push_str(";$__covEc;$($PWD.Path)\" + [char]7))");
            WrappedCommand {
                wrapped,
                token: token.to_string(),
                supported: true,
            }
        }
        // cmd.exe: no reliable, side-effect-free way to report completion.
        ShellKind::Cmd => WrappedCommand {
            wrapped: command.to_string(),
            token: String::new(),
            supported: false,
        },
    }
}

/// `wrapCommand(shellPath, command)`: wraps the command and mints its token.
pub fn wrap_command(shell_path: &str, command: &str) -> WrappedCommand {
    wrap_command_with_token(shell_path, command, &Uuid::new_v4().to_string())
}

/// Shell-specific line ending used to submit a command to the PTY.
pub fn command_terminator(_shell_path: &str) -> &'static str {
    "\r"
}

// ── Session state (`src/main/terminal/sessionState.ts`) ───────────────────────

/// `shellLabel(shellPath)`: basename without a trailing `.exe`.
fn shell_label(shell_path: &str) -> String {
    let name = shell_name(shell_path);
    match name.len().checked_sub(4) {
        Some(cut) if name[cut..].eq_ignore_ascii_case(".exe") => name[..cut].to_string(),
        _ => name.to_string(),
    }
}

/// Keep the last `limit` characters (`(buffer + chunk).slice(-limit)`).
fn take_last_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    text.chars().skip(count - limit).collect()
}

/// Keep at most the last `max_lines` lines.
fn take_last_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// What one PTY chunk changed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeedOutcome {
    /// Sentinel found in this chunk (at most one, like `extractSentinel`).
    pub sentinel: Option<SentinelMatch>,
    /// True when the published session state must be re-broadcast.
    pub state_changed: bool,
}

/// Tracks one live shell session from its PTY stream.
#[derive(Debug)]
pub struct ShellStateTracker {
    session_id: String,
    shell: String,
    cwd: String,
    last_command: Option<String>,
    last_exit_code: Option<i32>,
    running: bool,
    /// AI-facing output ring, stored as chunks instead of one growing string.
    ///
    /// Bare string concatenation plus a `slice(-MAX)` on every chunk copies up
    /// to MAX_OUTPUT_CHARS per chunk (quadratic during bursty output). Chunks
    /// are appended in O(1) and only materialised when the assistant reads.
    chunks: Vec<String>,
    head: usize,
    retained_length: usize,
    marker_buffer: String,
    updated_at: i64,
}

impl ShellStateTracker {
    pub fn new(
        session_id: impl Into<String>,
        shell_path: impl Into<String>,
        initial_cwd: impl Into<String>,
        now_ms: i64,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            shell: shell_path.into(),
            cwd: initial_cwd.into(),
            last_command: None,
            last_exit_code: None,
            running: false,
            chunks: Vec::new(),
            head: 0,
            retained_length: 0,
            marker_buffer: String::new(),
            updated_at: now_ms,
        }
    }

    /// Consumes one raw PTY chunk: finds markers, applies the sentinel, strips
    /// ANSI and appends the visible text to the ring.
    pub fn feed(&mut self, chunk: &str, now_ms: i64) -> FeedOutcome {
        let mut outcome = FeedOutcome::default();
        if chunk.is_empty() {
            return outcome;
        }

        let previous_cwd = self.cwd.clone();
        let mut combined = String::with_capacity(self.marker_buffer.len() + chunk.len());
        combined.push_str(&self.marker_buffer);
        combined.push_str(chunk);
        self.marker_buffer = take_last_chars(&combined, MARKER_BUFFER_LIMIT);

        if let Some(sentinel) = extract_sentinel(&self.marker_buffer) {
            self.marker_buffer = self.marker_buffer.replacen(sentinel.raw.as_str(), "", 1);
            self.apply_sentinel(&sentinel, now_ms);
            outcome.sentinel = Some(sentinel);
            outcome.state_changed = true;
        }

        let osc_cwds = extract_all_osc7_cwd(&self.marker_buffer);
        if let Some(last) = osc_cwds.last() {
            self.cwd = last.clone();
        }

        let clean = strip_ansi(chunk);
        if !clean.is_empty() {
            self.append_output(&clean);
        }

        self.updated_at = now_ms;

        if self.cwd != previous_cwd {
            outcome.state_changed = true;
        }
        outcome
    }

    fn append_output(&mut self, text: &str) {
        self.chunks.push(text.to_string());
        self.retained_length += text.chars().count();

        let mut overflow = self.retained_length.saturating_sub(MAX_OUTPUT_CHARS);
        while overflow > 0 && self.head < self.chunks.len() {
            let head_length = self.chunks[self.head].chars().count();
            if head_length <= overflow {
                overflow -= head_length;
                self.retained_length -= head_length;
                self.head += 1;
                continue;
            }
            let trimmed: String = self.chunks[self.head].chars().skip(overflow).collect();
            self.retained_length -= overflow;
            self.chunks[self.head] = trimmed;
            overflow = 0;
        }

        // Reclaim the consumed prefix once it dominates the array.
        if self.head > 64 && self.head * 2 >= self.chunks.len() {
            self.chunks.drain(..self.head);
            self.head = 0;
        }
    }

    fn output_text(&self) -> String {
        if self.head == 0 {
            return self.chunks.concat();
        }
        self.chunks[self.head..].concat()
    }

    fn apply_sentinel(&mut self, sentinel: &SentinelMatch, now_ms: i64) {
        if !sentinel.cwd.is_empty() {
            self.cwd = sentinel.cwd.clone();
        }
        self.last_exit_code = Some(sentinel.exit_code);
        self.running = false;
        self.updated_at = now_ms;
    }

    /// Called right before an agent-issued command is written to the PTY.
    pub fn mark_command_start(&mut self, command: &str, now_ms: i64) {
        self.last_command = Some(command.to_string());
        self.running = true;
        self.updated_at = now_ms;
    }

    /// Clears the running flag when completion could not be detected (timeout).
    /// Returns true when the flag actually changed, like the TS early return.
    pub fn mark_command_finished(&mut self, now_ms: i64) -> bool {
        if !self.running {
            return false;
        }
        self.running = false;
        self.updated_at = now_ms;
        true
    }

    pub fn state(&self) -> TerminalSessionState {
        TerminalSessionState {
            session_id: self.session_id.clone(),
            shell: shell_label(&self.shell),
            cwd: self.cwd.clone(),
            last_command: self.last_command.clone(),
            last_exit_code: self.last_exit_code,
            running: self.running,
            updated_at: self.updated_at,
        }
    }

    /// `read(lineCount = 80)`: last `line_count` lines, clamped to 1..=400.
    pub fn read(&self, line_count: usize) -> String {
        let bounded = line_count.clamp(1, MAX_READ_LINES);
        take_last_lines(&self.output_text(), bounded)
            .trim()
            .to_string()
    }

    /// Monotonic-ish marker of how much output has been produced so far.
    ///
    /// Counted in characters (the TypeScript ring counts UTF-16 code units);
    /// identical for ASCII terminal output, and [`ShellStateTracker::read_since`]
    /// interprets the same unit, so offsets round-trip consistently.
    pub fn output_length(&self) -> usize {
        self.retained_length
    }

    /// `readSince(offset, maxLines = 200)`: output produced after `offset`.
    pub fn read_since(&self, offset: usize, max_lines: usize) -> String {
        let output = self.output_text();
        let start = offset.min(output.chars().count());
        let slice: String = output.chars().skip(start).collect();
        take_last_lines(&slice, max_lines).trim().to_string()
    }
}

// ── Approvals (`src/main/terminal/approval.ts`) ───────────────────────────────

/// Input of [`ApprovalPolicy::request`], mirroring `requestTerminalApproval`.
#[derive(Debug, Clone, Copy)]
pub struct ApprovalRequestInput<'a> {
    pub session_id: &'a str,
    pub command: &'a str,
    pub reason: Option<&'a str>,
    pub destructive: bool,
    pub cwd: &'a str,
    /// `sender.isDestroyed()`: a destroyed renderer is an immediate reject.
    pub sender_destroyed: bool,
    /// `signal.aborted`: an already-cancelled turn is an immediate reject.
    pub signal_aborted: bool,
    /// Defaults to [`APPROVAL_TIMEOUT_MS`].
    pub timeout_ms: Option<i64>,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingApproval {
    request: TerminalApprovalRequest,
    deadline_ms: i64,
}

/// Exact-command allowlist plus the pending request queue.
///
/// The TypeScript module keeps pending promises in a module-level `Map`; here
/// the queue is owned data and every transition returns the reply the caller
/// must feed back to the tool loop. Timeouts, aborts and session teardown all
/// resolve to [`TerminalApprovalReply::Reject`], so the loop can never hang.
#[derive(Debug, Default, Clone)]
pub struct ApprovalPolicy {
    always_allowed: HashMap<String, HashSet<String>>,
    pending: HashMap<String, PendingApproval>,
}

impl ApprovalPolicy {
    pub fn new() -> Self {
        Self::default()
    }

    /// `isCommandAlwaysAllowed(sessionId, command)`.
    pub fn is_always_allowed(&self, session_id: &str, command: &str) -> bool {
        self.always_allowed
            .get(session_id)
            .map(|commands| commands.contains(command.trim()))
            .unwrap_or(false)
    }

    /// Parses a reply and records the allowlist entry when needed.
    ///
    /// `'always'` resolves as `'once'` for the caller and allowlists the
    /// trimmed command **unless it is destructive**.
    pub fn effective_reply(
        &mut self,
        session_id: &str,
        command: &str,
        destructive: bool,
        reply: TerminalApprovalReply,
    ) -> TerminalApprovalReply {
        if reply != TerminalApprovalReply::Always {
            return reply;
        }
        if !destructive {
            self.always_allowed
                .entry(session_id.to_string())
                .or_default()
                .insert(command.trim().to_string());
        }
        TerminalApprovalReply::Once
    }

    /// `requestTerminalApproval`: registers a pending request and returns the
    /// payload to send to the renderer. Returns `None` when the sender is gone
    /// or the turn was already cancelled (the caller resolves `reject`).
    pub fn request(&mut self, input: ApprovalRequestInput<'_>) -> Option<TerminalApprovalRequest> {
        if input.sender_destroyed || input.signal_aborted {
            return None;
        }
        let timeout_ms = input.timeout_ms.unwrap_or(APPROVAL_TIMEOUT_MS);
        let request = TerminalApprovalRequest {
            request_id: Uuid::new_v4().to_string(),
            session_id: input.session_id.to_string(),
            command: input.command.to_string(),
            reason: input.reason.map(str::to_string),
            destructive: input.destructive,
            cwd: input.cwd.to_string(),
        };
        self.pending.insert(
            request.request_id.clone(),
            PendingApproval {
                request: request.clone(),
                deadline_ms: input.now_ms.saturating_add(timeout_ms),
            },
        );
        Some(request)
    }

    /// `resolveTerminalApproval`: replies to a pending request. Returns the
    /// reply to hand to the tool loop, or `None` for an unknown request.
    pub fn resolve(
        &mut self,
        request_id: &str,
        reply: TerminalApprovalReply,
    ) -> Option<TerminalApprovalReply> {
        let pending = self.pending.remove(request_id)?;
        Some(self.effective_reply(
            &pending.request.session_id,
            &pending.request.command,
            pending.request.destructive,
            reply,
        ))
    }

    /// Cancels one pending request (aborted stream). Yields `reject`.
    pub fn cancel(&mut self, request_id: &str) -> Option<TerminalApprovalReply> {
        self.pending.remove(request_id)?;
        Some(TerminalApprovalReply::Reject)
    }

    /// `forgetSessionApprovals`: drops the allowlist and rejects every pending
    /// request of the session. Returns the rejected request ids.
    pub fn forget_session(&mut self, session_id: &str) -> Vec<String> {
        self.always_allowed.remove(session_id);
        let rejected: Vec<String> = self
            .pending
            .values()
            .filter(|pending| pending.request.session_id == session_id)
            .map(|pending| pending.request.request_id.clone())
            .collect();
        for request_id in &rejected {
            self.pending.remove(request_id);
        }
        rejected
    }

    /// Rejects requests whose deadline has passed. Returns their request ids.
    pub fn expire(&mut self, now_ms: i64) -> Vec<String> {
        let expired: Vec<String> = self
            .pending
            .values()
            .filter(|pending| now_ms >= pending.deadline_ms)
            .map(|pending| pending.request.request_id.clone())
            .collect();
        for request_id in &expired {
            self.pending.remove(request_id);
        }
        expired
    }

    /// Number of requests awaiting a reply.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// The pending request payload, for re-broadcasting or assertions.
    pub fn pending(&self, request_id: &str) -> Option<&TerminalApprovalRequest> {
        self.pending.get(request_id).map(|pending| &pending.request)
    }
}

// ── Bounds (`src/shared/terminal/dimensions.ts`) ──────────────────────────────

pub const MAX_TERMINAL_INPUT_CHUNK: usize = 8_192;
pub const DEFAULT_TERMINAL_COLS: u16 = 120;
pub const DEFAULT_TERMINAL_ROWS: u16 = 30;
pub const MIN_TERMINAL_COLS: u16 = 20;
pub const MAX_TERMINAL_COLS: u16 = 400;
pub const MIN_TERMINAL_ROWS: u16 = 5;
pub const MAX_TERMINAL_ROWS: u16 = 200;

/// `sanitizeTerminalDimension`: `finite ? floor + clamp : fallback`.
pub fn sanitize_terminal_dimension(raw: Option<f64>, fallback: u16, min: u16, max: u16) -> u16 {
    let Some(value) = raw else {
        return fallback;
    };
    if !value.is_finite() {
        return fallback;
    }
    let floored = value.floor();
    if floored <= f64::from(min) {
        return min;
    }
    if floored >= f64::from(max) {
        return max;
    }
    floored as u16
}

/// `sanitizeTerminalDimension(raw, 120, 20, 400)` for the column count.
pub fn sanitize_terminal_cols(raw: Option<f64>) -> u16 {
    sanitize_terminal_dimension(
        raw,
        DEFAULT_TERMINAL_COLS,
        MIN_TERMINAL_COLS,
        MAX_TERMINAL_COLS,
    )
}

/// `sanitizeTerminalDimension(raw, 30, 5, 200)` for the row count.
pub fn sanitize_terminal_rows(raw: Option<f64>) -> u16 {
    sanitize_terminal_dimension(
        raw,
        DEFAULT_TERMINAL_ROWS,
        MIN_TERMINAL_ROWS,
        MAX_TERMINAL_ROWS,
    )
}

/// `sanitizeTerminalInput`: non-strings and empties yield `""`, longer payloads
/// are cut to 8 192 bytes (keeping the cut on a character boundary).
pub fn sanitize_terminal_input(raw: Option<&str>) -> &str {
    let Some(raw) = raw else {
        return "";
    };
    if raw.len() <= MAX_TERMINAL_INPUT_CHUNK {
        return raw;
    }
    let mut end = MAX_TERMINAL_INPUT_CHUNK;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    &raw[..end]
}

// ── Tool definitions (`src/shared/terminal/tools.ts`) ─────────────────────────

/// `TERMINAL_TOOL_NAMES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalToolNames {
    pub get_state: &'static str,
    pub read: &'static str,
    pub run: &'static str,
}

pub const TERMINAL_TOOL_NAMES: TerminalToolNames = TerminalToolNames {
    get_state: "terminal_get_state",
    read: "terminal_read",
    run: "terminal_run",
};

/// `TERMINAL_TOOL_INSTRUCTIONS`, appended when the linked terminal is exposed.
pub const TERMINAL_TOOL_INSTRUCTIONS: &str = "You have direct access to the user's live terminal session.\n- Use terminal_get_state and terminal_read to inspect the shell before guessing.\n- Use terminal_run to execute a single-line command. The user must approve it first.\n- Prefer safe, reversible commands. Explain destructive commands before proposing them.\n- Never claim a command succeeded unless the tool result confirms it.";

/// `'A command is required.'` — `terminal_run` with an empty command.
pub const TERMINAL_RUN_MISSING_COMMAND: &str = "A command is required.";
/// `'Only single-line commands are supported.'`
pub const TERMINAL_RUN_MULTI_LINE: &str = "Only single-line commands are supported.";
/// `'The command is too long.'` (over [`MAX_TERMINAL_COMMAND_LENGTH`]).
pub const TERMINAL_RUN_TOO_LONG: &str = "The command is too long.";
/// `'The shell is currently busy running another command. Wait for it to finish or ask the user to stop it.'`
pub const TERMINAL_RUN_BUSY: &str = "The shell is currently busy running another command. Wait for it to finish or ask the user to stop it.";

/// `terminal_run` input validation (from `src/main/terminal/tools.ts`).
///
/// Trims the command and rejects empty input, multi-line input and commands
/// longer than [`MAX_TERMINAL_COMMAND_LENGTH`] before any approval is requested.
pub fn prepare_terminal_command(raw: &str) -> Result<String, &'static str> {
    let command = raw.trim();
    if command.is_empty() {
        return Err(TERMINAL_RUN_MISSING_COMMAND);
    }
    if command.contains('\n') || command.contains('\r') {
        return Err(TERMINAL_RUN_MULTI_LINE);
    }
    if command.chars().count() > MAX_TERMINAL_COMMAND_LENGTH {
        return Err(TERMINAL_RUN_TOO_LONG);
    }
    Ok(command.to_string())
}

/// `terminal_read`'s `lines` argument: finite numbers are floored and clamped
/// to 1..=400, anything else falls back to [`DEFAULT_READ_LINES`].
pub fn sanitize_terminal_read_lines(raw: Option<f64>) -> usize {
    match raw {
        Some(value) if value.is_finite() => {
            let floored = value.floor();
            if floored <= 1.0 {
                1
            } else if floored >= MAX_READ_LINES as f64 {
                MAX_READ_LINES
            } else {
                floored as usize
            }
        }
        _ => DEFAULT_READ_LINES,
    }
}

/// One function tool exposed to the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalToolDefinition {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

impl TerminalToolDefinition {
    fn function(name: &str, description: &str, parameters: Value) -> Self {
        Self {
            kind: "function".to_string(),
            name: name.to_string(),
            description: description.to_string(),
            parameters,
        }
    }
}

/// `buildTerminalToolDefinitions()`: state, read and run, in that order.
pub fn build_terminal_tool_definitions() -> Vec<TerminalToolDefinition> {
    vec![
        TerminalToolDefinition::function(
            TERMINAL_TOOL_NAMES.get_state,
            "Get the linked terminal's shell, current working directory, last command, last exit code, and whether a command is running. Read-only.",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        ),
        TerminalToolDefinition::function(
            TERMINAL_TOOL_NAMES.read,
            "Read the most recent ANSI-stripped output from the linked terminal. Read-only.",
            json!({
                "type": "object",
                "properties": {
                    "lines": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 400,
                        "description": "How many recent lines to return (default 80)."
                    }
                },
                "additionalProperties": false
            }),
        ),
        TerminalToolDefinition::function(
            TERMINAL_TOOL_NAMES.run,
            "Run a single-line shell command in the linked terminal and return its exit code, resulting cwd, and output. Requires user approval.",
            json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "The single-line shell command to execute."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Short explanation shown to the user in the approval prompt."
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        ),
    ]
}

/// Commands that always warrant an explicit re-confirmation, even after the
/// user chose "always allow" for the same exact string (15 patterns).
const DESTRUCTIVE_SOURCES: [&str; 15] = [
    r"(?i)\brm\s+-[a-zA-Z]*r[a-zA-Z]*f|\brm\s+-[a-zA-Z]*f[a-zA-Z]*r",
    r"(?i)\brm\s+-rf?\b",
    r"(?i)\bgit\s+reset\s+--hard\b",
    r"(?i)\bgit\s+clean\s+-[a-zA-Z]*f",
    r"(?i)\bmkfs(\.|\s)",
    r"(?i)\bdd\s+if=",
    r"(?i)\b(shutdown|reboot|halt|poweroff)\b",
    r"(?i)\bchmod\s+-R\s+777\s+/",
    r"(?i)\bchown\s+-R\b",
    r":\s*\(\s*\)\s*\{",
    r"(?i)\b(del|erase)\s+/[fsq]",
    r"(?i)\bformat\s+[a-z]:",
    r"(?i)\bRemove-Item\b.*-Recurse",
    r"(?i)\b(Stop-Computer|Restart-Computer)\b",
    r"(?i)>\s*/dev/sd",
];

static DESTRUCTIVE_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    DESTRUCTIVE_SOURCES
        .iter()
        .filter_map(|source| Regex::new(source).ok())
        .collect()
});

/// `isDestructiveCommand(command)`.
pub fn is_destructive_command(command: &str) -> bool {
    let normalized = command.trim();
    if normalized.is_empty() {
        return false;
    }
    DESTRUCTIVE_PATTERNS
        .iter()
        .any(|pattern| pattern.is_match(normalized))
}

/// `truncateTerminalOutput(content, maxLength = 6000)`.
pub fn truncate_terminal_output(content: &str, max_length: usize) -> String {
    let trimmed = content.trim();
    if trimmed.chars().count() <= max_length {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_length).collect();
    out.push_str("\n… (truncated)");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    #[test]
    fn strip_ansi_removes_sgr_and_osc_sequences() {
        assert_eq!(strip_ansi("\u{1B}[31merror\u{1B}[0m"), "error");
        assert_eq!(strip_ansi("\u{1B}]0;title\u{7}hello"), "hello");
        assert_eq!(strip_ansi("npm run build"), "npm run build");
        assert_eq!(strip_ansi(""), "");
    }

    #[test]
    fn osc7_reports_and_decodes_the_working_directory() {
        assert_eq!(
            extract_osc7_cwd("\u{1B}]7;file://host/Users/loic/project\u{7}").as_deref(),
            Some("/Users/loic/project")
        );
        assert_eq!(
            extract_osc7_cwd("\u{1B}]7;file://host/tmp/a%20b\u{7}").as_deref(),
            Some("/tmp/a b")
        );
        assert_eq!(extract_osc7_cwd("just output"), None);
        assert_eq!(
            extract_all_osc7_cwd("\u{1B}]7;file://h/one\u{7}mid\u{1B}]7;file://h/two\u{7}"),
            vec!["/one".to_string(), "/two".to_string()]
        );
        // Malformed escapes are left untouched instead of panicking.
        assert_eq!(
            extract_osc7_cwd("\u{1B}]7;file://h/a%zz\u{7}").as_deref(),
            Some("/a%zz")
        );
    }

    #[test]
    fn sentinel_carries_token_exit_code_and_cwd() {
        let raw = "\u{1B}]1337;Covenant;tok-1;2;/tmp/work\u{7}";
        assert_eq!(
            extract_sentinel(raw),
            Some(SentinelMatch {
                token: "tok-1".into(),
                exit_code: 2,
                cwd: "/tmp/work".into(),
                raw: raw.into(),
            })
        );
        let st = extract_sentinel("\u{1B}]1337;Covenant;t;0;/home\u{1B}\\");
        assert_eq!(st.as_ref().map(|m| m.exit_code), Some(0));
        assert_eq!(st.as_ref().map(|m| m.cwd.as_str()), Some("/home"));
        assert_eq!(extract_sentinel("no sentinel here"), None);
    }

    #[test]
    fn shell_classification_matches_the_ts_rules() {
        assert_eq!(classify_shell("/usr/bin/pwsh"), ShellKind::PowerShell);
        assert_eq!(
            classify_shell("C:/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"),
            ShellKind::PowerShell
        );
        assert_eq!(
            classify_shell("C:/Windows/System32/cmd.exe"),
            ShellKind::Cmd
        );
        assert_eq!(classify_shell("/bin/zsh"), ShellKind::Posix);
        assert_eq!(classify_shell("/bin/bash"), ShellKind::Posix);
        assert_eq!(ShellKind::Cmd.as_str(), "cmd");
    }

    #[test]
    fn posix_wrapping_emits_a_runtime_sentinel() {
        let wrapped = wrap_command_with_token("/bin/zsh", "ls -la", "tok");
        assert!(wrapped.supported);
        assert_eq!(wrapped.token, "tok");
        assert!(wrapped.wrapped.contains("ls -la"));
        assert!(wrapped.wrapped.contains("printf '\\033]1337;Covenant;"));
        assert!(wrapped.wrapped.contains("\\007"));
        // Control bytes must be emitted by printf at runtime, never typed raw.
        assert!(!wrapped.wrapped.contains('\u{1B}'));
        assert!(!wrapped.wrapped.contains('\u{7}'));
        assert!(wrapped.wrapped.contains("$?"));
        assert!(wrapped.wrapped.contains("$PWD"));
        assert!(wrapped.wrapped.ends_with("\"$?\" \"$PWD\""));
    }

    #[test]
    fn powershell_wrapping_uses_lastexitcode_and_pwd_path() {
        let wrapped = wrap_command_with_token("/usr/bin/pwsh", "Get-ChildItem", "tok");
        assert!(wrapped.supported);
        assert!(wrapped.wrapped.contains("$LASTEXITCODE"));
        assert!(wrapped.wrapped.contains("$PWD.Path"));
        assert!(wrapped.wrapped.contains("]1337;Covenant;tok;"));
        assert!(wrapped.wrapped.starts_with("Get-ChildItem;"));
    }

    #[test]
    fn cmd_wrapping_is_unsupported_and_raw() {
        let wrapped = wrap_command_with_token("C:/Windows/System32/cmd.exe", "dir", "tok");
        assert!(!wrapped.supported);
        assert_eq!(wrapped.token, "");
        assert_eq!(wrapped.wrapped, "dir");
    }

    #[test]
    fn generated_wrap_command_mints_a_token() {
        let wrapped = wrap_command("/bin/bash", "pwd");
        assert!(wrapped.supported);
        assert!(!wrapped.token.is_empty());
        assert!(wrapped.wrapped.contains(&wrapped.token));
        assert_eq!(command_terminator("/bin/bash"), "\r");
        assert_eq!(command_terminator("cmd.exe"), "\r");
    }

    #[test]
    fn tracker_reads_recent_stripped_lines() {
        let mut tracker = ShellStateTracker::new("s1", "/bin/zsh", "/start", NOW);
        tracker.feed("one\n", NOW);
        tracker.feed("two\n", NOW);
        assert_eq!(tracker.output_length(), 8);
        assert_eq!(tracker.read(DEFAULT_READ_LINES), "one\ntwo");
        // The trailing newline yields one empty line: the last line is blank.
        assert_eq!(tracker.read(1), "");
        assert_eq!(tracker.read(0), "", "line counts clamp to >= 1");
    }

    #[test]
    fn tracker_tracks_cwd_from_osc7() {
        let mut tracker = ShellStateTracker::new("s1", "/bin/zsh", "/start", NOW);
        let outcome = tracker.feed("prompt\u{1B}]7;file://host/projects/app\u{7}$ ", NOW);
        assert_eq!(tracker.state().cwd, "/projects/app");
        assert!(outcome.state_changed);
        assert_eq!(tracker.state().shell, "zsh");
    }

    #[test]
    fn tracker_resolves_a_sentinel_into_exit_code_and_cwd() {
        let mut tracker = ShellStateTracker::new("s1", "/bin/zsh", "/start", NOW);
        tracker.mark_command_start("false", NOW + 1);
        assert!(tracker.state().running);

        let outcome = tracker.feed("\u{1B}]1337;Covenant;tok;1;/next\u{7}", NOW + 2);
        let sentinel = outcome.sentinel.clone();
        assert_eq!(sentinel.as_ref().map(|m| m.token.as_str()), Some("tok"));
        assert_eq!(sentinel.as_ref().map(|m| m.exit_code), Some(1));

        let state = tracker.state();
        assert!(!state.running);
        assert_eq!(state.last_exit_code, Some(1));
        assert_eq!(state.last_command.as_deref(), Some("false"));
        assert_eq!(state.cwd, "/next");
        assert_eq!(state.updated_at, NOW + 2);
    }

    #[test]
    fn tracker_never_leaks_the_sentinel_into_ai_output() {
        let mut tracker = ShellStateTracker::new("s1", "/bin/zsh", "/start", NOW);
        tracker.feed("result\u{1B}]1337;Covenant;tok;0;/x\u{7}\n", NOW);
        let output = tracker.read(DEFAULT_READ_LINES);
        assert!(!output.contains("1337"));
        assert_eq!(output, "result");
    }

    #[test]
    fn tracker_reads_output_produced_after_a_marker() {
        let mut tracker = ShellStateTracker::new("s1", "/bin/zsh", "/start", NOW);
        tracker.feed("old line\n", NOW);
        let offset = tracker.output_length();
        tracker.feed("new line\n", NOW);
        assert_eq!(
            tracker.read_since(offset, DEFAULT_READ_SINCE_LINES),
            "new line"
        );
        assert_eq!(
            tracker.read_since(0, DEFAULT_READ_SINCE_LINES),
            "old line\nnew line"
        );
        assert_eq!(tracker.read_since(0, 2), "new line");
        assert_eq!(tracker.read_since(10_000, 200), "");
    }

    #[test]
    fn tracker_caps_read_since_to_the_requested_lines() {
        let mut tracker = ShellStateTracker::new("s1", "/bin/zsh", "/start", NOW);
        tracker.feed("a\nb\nc\nd", NOW);
        assert_eq!(tracker.read_since(0, 2), "c\nd");
        assert_eq!(tracker.read_since(0, 0), "");
    }

    #[test]
    fn tracker_bounds_retained_output() {
        let mut tracker = ShellStateTracker::new("s1", "/bin/zsh", "/start", NOW);
        tracker.feed(&"a".repeat(MAX_OUTPUT_CHARS), NOW);
        tracker.feed(&"b".repeat(1_000), NOW);
        assert_eq!(tracker.output_length(), MAX_OUTPUT_CHARS);
        let output = tracker.read_since(0, MAX_OUTPUT_CHARS);
        assert_eq!(output.chars().count(), MAX_OUTPUT_CHARS);
        assert!(output.ends_with(&"b".repeat(1_000)));
    }

    #[test]
    fn tracker_trims_across_many_small_chunks_without_losing_the_tail() {
        let mut tracker = ShellStateTracker::new("s1", "/bin/zsh", "/start", NOW);
        let chunk = format!("{}\n", "x".repeat(997));
        let total = 400usize;
        for index in 0..total {
            tracker.feed(&format!("{index:03}{chunk}"), NOW);
        }
        let expected = (total * 1_001).min(MAX_OUTPUT_CHARS);
        assert_eq!(tracker.output_length(), expected);
        let output = tracker.read_since(0, MAX_OUTPUT_CHARS);
        assert!(output.chars().count() >= expected - 1);
        assert!(output.chars().count() <= expected);
        assert!(output.ends_with(&format!("{:03}{}", total - 1, chunk).trim_end()));
    }

    #[test]
    fn tracker_mark_finished_only_clears_a_running_command() {
        let mut tracker = ShellStateTracker::new("s1", "/bin/zsh", "/start", NOW);
        assert!(!tracker.mark_command_finished(NOW));
        tracker.mark_command_start("sleep 1", NOW);
        assert!(tracker.mark_command_finished(NOW + 5));
        assert!(!tracker.state().running);
    }

    #[test]
    fn tracker_state_serializes_camel_case() {
        let mut tracker =
            ShellStateTracker::new("s1", "C:\\Windows\\System32\\cmd.exe", "/tmp", NOW);
        tracker.mark_command_start("dir", NOW);
        let value = serde_json::to_value(tracker.state()).ok();
        assert_eq!(
            value,
            Some(json!({
                "sessionId": "s1",
                "shell": "cmd",
                "cwd": "/tmp",
                "lastCommand": "dir",
                "lastExitCode": null,
                "running": true,
                "updatedAt": NOW
            }))
        );
    }

    #[test]
    fn approval_sends_and_resolves_once() {
        let mut policy = ApprovalPolicy::new();
        let request = policy
            .request(ApprovalRequestInput {
                session_id: "allow-once",
                command: "ls -la",
                reason: None,
                destructive: false,
                cwd: "/tmp",
                sender_destroyed: false,
                signal_aborted: false,
                timeout_ms: None,
                now_ms: NOW,
            })
            .expect("request is pending");
        assert_eq!(request.command, "ls -la");
        assert_eq!(request.cwd, "/tmp");
        assert_eq!(policy.pending_len(), 1);
        assert_eq!(
            policy.resolve(&request.request_id, TerminalApprovalReply::Once),
            Some(TerminalApprovalReply::Once)
        );
        assert_eq!(policy.pending_len(), 0);
        assert!(!policy.is_always_allowed("allow-once", "ls -la"));
    }

    #[test]
    fn approval_reject_is_not_remembered() {
        let mut policy = ApprovalPolicy::new();
        let request = policy
            .request(ApprovalRequestInput {
                session_id: "deny",
                command: "ls -la",
                reason: None,
                destructive: false,
                cwd: "/tmp",
                sender_destroyed: false,
                signal_aborted: false,
                timeout_ms: None,
                now_ms: NOW,
            })
            .expect("request is pending");
        assert_eq!(
            policy.resolve(&request.request_id, TerminalApprovalReply::Reject),
            Some(TerminalApprovalReply::Reject)
        );
        assert!(!policy.is_always_allowed("deny", "ls -la"));
    }

    #[test]
    fn approval_always_allowlists_non_destructive_commands() {
        let mut policy = ApprovalPolicy::new();
        let request = policy
            .request(ApprovalRequestInput {
                session_id: "always",
                command: "  npm test  ",
                reason: Some("run the suite"),
                destructive: false,
                cwd: "/tmp",
                sender_destroyed: false,
                signal_aborted: false,
                timeout_ms: None,
                now_ms: NOW,
            })
            .expect("request is pending");
        assert_eq!(
            policy.resolve(&request.request_id, TerminalApprovalReply::Always),
            Some(TerminalApprovalReply::Once)
        );
        assert!(policy.is_always_allowed("always", "npm test"));
        assert!(
            policy.is_always_allowed("always", "  npm test "),
            "command is trimmed"
        );
        assert!(!policy.is_always_allowed("other", "npm test"));
    }

    #[test]
    fn approval_never_allowlists_destructive_commands() {
        let mut policy = ApprovalPolicy::new();
        let request = policy
            .request(ApprovalRequestInput {
                session_id: "destructive",
                command: "rm -rf /tmp/x",
                reason: None,
                destructive: true,
                cwd: "/tmp",
                sender_destroyed: false,
                signal_aborted: false,
                timeout_ms: None,
                now_ms: NOW,
            })
            .expect("request is pending");
        assert_eq!(
            policy.resolve(&request.request_id, TerminalApprovalReply::Always),
            Some(TerminalApprovalReply::Once)
        );
        assert!(!policy.is_always_allowed("destructive", "rm -rf /tmp/x"));
    }

    #[test]
    fn approval_rejects_immediately_when_aborted_or_destroyed() {
        let mut policy = ApprovalPolicy::new();
        let aborted = policy.request(ApprovalRequestInput {
            session_id: "abort",
            command: "ls",
            reason: None,
            destructive: false,
            cwd: "/tmp",
            sender_destroyed: false,
            signal_aborted: true,
            timeout_ms: None,
            now_ms: NOW,
        });
        let destroyed = policy.request(ApprovalRequestInput {
            session_id: "abort",
            command: "ls",
            reason: None,
            destructive: false,
            cwd: "/tmp",
            sender_destroyed: true,
            signal_aborted: false,
            timeout_ms: None,
            now_ms: NOW,
        });
        assert!(aborted.is_none());
        assert!(destroyed.is_none());
        assert_eq!(policy.pending_len(), 0);
    }

    #[test]
    fn approval_forget_session_rejects_pending_requests() {
        let mut policy = ApprovalPolicy::new();
        let request = policy
            .request(ApprovalRequestInput {
                session_id: "forget-me",
                command: "ls",
                reason: None,
                destructive: false,
                cwd: "/tmp",
                sender_destroyed: false,
                signal_aborted: false,
                timeout_ms: None,
                now_ms: NOW,
            })
            .expect("request is pending");
        assert_eq!(policy.forget_session("forget-me"), vec![request.request_id]);
        assert_eq!(policy.pending_len(), 0);
        assert!(policy.pending("missing").is_none());
    }

    #[test]
    fn approval_ignores_unknown_requests_and_expires_on_timeout() {
        let mut policy = ApprovalPolicy::new();
        assert_eq!(policy.resolve("missing", TerminalApprovalReply::Once), None);
        assert_eq!(policy.cancel("missing"), None);

        let request = policy
            .request(ApprovalRequestInput {
                session_id: "timeout",
                command: "sleep 10",
                reason: None,
                destructive: false,
                cwd: "/tmp",
                sender_destroyed: false,
                signal_aborted: false,
                timeout_ms: Some(1_000),
                now_ms: NOW,
            })
            .expect("request is pending");
        let request_id = request.request_id.clone();
        assert!(policy.expire(NOW + 999).is_empty());
        assert_eq!(policy.expire(NOW + 1_000), vec![request_id.clone()]);
        assert_eq!(
            policy.cancel(&request_id),
            None,
            "expired ids are forgotten"
        );
    }

    #[test]
    fn approval_cancel_rejects_a_pending_request() {
        let mut policy = ApprovalPolicy::new();
        let request = policy
            .request(ApprovalRequestInput {
                session_id: "cancel",
                command: "ls",
                reason: None,
                destructive: false,
                cwd: "/tmp",
                sender_destroyed: false,
                signal_aborted: false,
                timeout_ms: None,
                now_ms: NOW,
            })
            .expect("request is pending");
        assert_eq!(
            policy.cancel(&request.request_id),
            Some(TerminalApprovalReply::Reject)
        );
        assert_eq!(policy.pending_len(), 0);
    }

    #[test]
    fn dimensions_fall_back_on_invalid_values_and_clamp() {
        assert_eq!(sanitize_terminal_cols(None), DEFAULT_TERMINAL_COLS);
        assert_eq!(
            sanitize_terminal_cols(Some(f64::NAN)),
            DEFAULT_TERMINAL_COLS
        );
        assert_eq!(
            sanitize_terminal_cols(Some(f64::INFINITY)),
            DEFAULT_TERMINAL_COLS
        );
        assert_eq!(sanitize_terminal_cols(Some(30.9)), 30);
        assert_eq!(sanitize_terminal_cols(Some(5.0)), MIN_TERMINAL_COLS);
        assert_eq!(sanitize_terminal_cols(Some(9_999.0)), MAX_TERMINAL_COLS);
        assert_eq!(sanitize_terminal_cols(Some(80.0)), 80);
        assert_eq!(sanitize_terminal_rows(None), DEFAULT_TERMINAL_ROWS);
        assert_eq!(sanitize_terminal_rows(Some(1.0)), MIN_TERMINAL_ROWS);
        assert_eq!(sanitize_terminal_rows(Some(999.0)), MAX_TERMINAL_ROWS);
    }

    #[test]
    fn terminal_input_is_empty_for_non_strings_and_capped_at_8192_bytes() {
        assert_eq!(sanitize_terminal_input(None), "");
        assert_eq!(sanitize_terminal_input(Some("")), "");
        assert_eq!(sanitize_terminal_input(Some("git status")), "git status");

        let long = "a".repeat(10_000);
        let result = sanitize_terminal_input(Some(&long));
        assert_eq!(result.len(), MAX_TERMINAL_INPUT_CHUNK);
        assert_eq!(result, "a".repeat(8_192));

        // Never split a multi-byte character.
        let accented = "é".repeat(5_000);
        let result = sanitize_terminal_input(Some(&accented));
        assert!(result.len() <= MAX_TERMINAL_INPUT_CHUNK);
        assert!(result.chars().all(|ch| ch == 'é'));
    }

    #[test]
    fn tool_definitions_expose_state_read_run_in_order() {
        let tools = build_terminal_tool_definitions();
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                TERMINAL_TOOL_NAMES.get_state,
                TERMINAL_TOOL_NAMES.read,
                TERMINAL_TOOL_NAMES.run
            ]
        );
        assert_eq!(TERMINAL_TOOL_NAMES.get_state, "terminal_get_state");
        assert!(tools.iter().all(|tool| tool.kind == "function"));

        let run = tools
            .iter()
            .find(|tool| tool.name == TERMINAL_TOOL_NAMES.run)
            .expect("run tool is defined");
        assert_eq!(run.parameters["type"], json!("object"));
        assert_eq!(run.parameters["required"], json!(["command"]));
        assert_eq!(run.parameters["additionalProperties"], json!(false));

        let read = tools
            .iter()
            .find(|tool| tool.name == TERMINAL_TOOL_NAMES.read)
            .expect("read tool is defined");
        assert_eq!(
            read.parameters["properties"]["lines"]["maximum"],
            json!(400)
        );
        assert!(TERMINAL_TOOL_INSTRUCTIONS.starts_with("You have direct access"));
        assert!(TERMINAL_TOOL_INSTRUCTIONS.contains("terminal_run"));
    }

    #[test]
    fn destructive_commands_are_flagged() {
        for command in [
            "rm -rf /",
            "rm -rf node_modules",
            "git reset --hard HEAD~1",
            "git clean -fd",
            "mkfs.ext4 /dev/sda1",
            "dd if=/dev/zero of=/dev/sda",
            "shutdown -h now",
            "chmod -R 777 /",
            "Remove-Item -Recurse -Force C:\\temp",
            ":(){ :|:& };:",
            "del /f important.txt",
            "format c:",
            "Restart-Computer",
            "echo x > /dev/sda",
            "chown -R root /",
        ] {
            assert!(is_destructive_command(command), "{command} is destructive");
        }
        for command in ["ls -la", "npm test", "git status", "echo hi", "cd src"] {
            assert!(!is_destructive_command(command), "{command} is safe");
        }
        assert!(!is_destructive_command("   "));
    }

    #[test]
    fn terminal_output_truncation() {
        assert_eq!(truncate_terminal_output("  hello  ", 6_000), "hello");
        let result = truncate_terminal_output(&"x".repeat(50), 10);
        assert!(result.starts_with(&"x".repeat(10)));
        assert!(result.contains("truncated"));
        assert_eq!(truncate_terminal_output("exact", 5), "exact");
    }

    #[test]
    fn terminal_run_input_is_validated_before_approval() {
        assert_eq!(
            prepare_terminal_command("  ls -la  "),
            Ok("ls -la".to_string())
        );
        assert_eq!(
            prepare_terminal_command("   "),
            Err(TERMINAL_RUN_MISSING_COMMAND)
        );
        assert_eq!(
            prepare_terminal_command("ls\nrm -rf /"),
            Err(TERMINAL_RUN_MULTI_LINE)
        );
        assert_eq!(
            prepare_terminal_command(&"a".repeat(MAX_TERMINAL_COMMAND_LENGTH + 1)),
            Err(TERMINAL_RUN_TOO_LONG)
        );
        assert_eq!(
            prepare_terminal_command(&"a".repeat(MAX_TERMINAL_COMMAND_LENGTH)),
            Ok("a".repeat(MAX_TERMINAL_COMMAND_LENGTH))
        );
        assert!(TERMINAL_RUN_BUSY.starts_with("The shell is currently busy"));
    }

    #[test]
    fn terminal_read_lines_default_and_clamp() {
        assert_eq!(sanitize_terminal_read_lines(None), DEFAULT_READ_LINES);
        assert_eq!(
            sanitize_terminal_read_lines(Some(f64::NAN)),
            DEFAULT_READ_LINES
        );
        assert_eq!(sanitize_terminal_read_lines(Some(12.9)), 12);
        assert_eq!(sanitize_terminal_read_lines(Some(0.0)), 1);
        assert_eq!(sanitize_terminal_read_lines(Some(9_999.0)), MAX_READ_LINES);
    }

    #[test]
    fn approval_request_serializes_camel_case() {
        let request = TerminalApprovalRequest {
            request_id: "r1".into(),
            session_id: "s1".into(),
            command: "ls".into(),
            reason: Some("list files".into()),
            destructive: false,
            cwd: "/tmp".into(),
        };
        assert_eq!(
            serde_json::to_value(&request).ok(),
            Some(json!({
                "requestId": "r1",
                "sessionId": "s1",
                "command": "ls",
                "reason": "list files",
                "destructive": false,
                "cwd": "/tmp"
            }))
        );
        assert_eq!(
            serde_json::to_value(TerminalApprovalReply::Always).ok(),
            Some(json!("always"))
        );
        assert_eq!(
            TerminalApprovalReply::parse("reject"),
            Some(TerminalApprovalReply::Reject)
        );
        assert_eq!(TerminalApprovalReply::parse(" never "), None);
        assert_eq!(TerminalApprovalReply::Always.as_str(), "always");
    }
}
