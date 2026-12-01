//! Terminal approvals and the `terminal_run` validation gate.
//!
//! Ported from `src/main/terminal/approval.ts`, `src/main/terminal/tools.ts`
//! and `src/shared/terminal/tools.ts` (`docs/rust-port/02-business-core-audit.md`
//! §3.10). The 15 destructive patterns, the exact-command allowlist and the
//! two-minute approval timeout are normative; they live in
//! [`covenant_core::terminal`] and are re-exported here so platform callers have
//! a single import path.
//!
//! The only platform-specific addition is [`validate_terminal_run`], which
//! applies the model-facing `terminal_run` rules **before** an approval prompt
//! is shown: single line, at most 4 000 characters, and a shell that is not
//! already busy.

pub use covenant_core::terminal::{
    is_destructive_command, prepare_terminal_command, truncate_terminal_output, ApprovalPolicy,
    ApprovalRequestInput, TerminalApprovalReply, TerminalApprovalRequest, APPROVAL_TIMEOUT_MS,
    MAX_TERMINAL_COMMAND_LENGTH, MAX_TERMINAL_TOOL_OUTPUT, TERMINAL_COMMAND_TIMEOUT_MS,
    TERMINAL_RUN_BUSY, TERMINAL_RUN_MISSING_COMMAND, TERMINAL_RUN_MULTI_LINE,
    TERMINAL_RUN_TOO_LONG,
};

/// Why a `terminal_run` request was refused before approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TerminalRunError {
    #[error("A command is required.")]
    MissingCommand,
    #[error("Only single-line commands are supported.")]
    MultiLine,
    #[error("The command is too long.")]
    TooLong,
    #[error("The shell is currently busy running another command. Wait for it to finish or ask the user to stop it.")]
    Busy,
}

impl TerminalRunError {
    /// Exact user-facing message (also sent back to the model).
    pub fn message(self) -> &'static str {
        match self {
            TerminalRunError::MissingCommand => TERMINAL_RUN_MISSING_COMMAND,
            TerminalRunError::MultiLine => TERMINAL_RUN_MULTI_LINE,
            TerminalRunError::TooLong => TERMINAL_RUN_TOO_LONG,
            TerminalRunError::Busy => TERMINAL_RUN_BUSY,
        }
    }
}

/// A command that passed validation and still needs approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedTerminalCommand {
    /// Trimmed command line.
    pub command: String,
    /// Trimmed, non-empty reason from the model.
    pub reason: Option<String>,
    /// Destructive commands are re-confirmed even after "always allow".
    pub destructive: bool,
}

/// `terminal_run` argument validation.
///
/// Order matters and matches the TypeScript handler: missing command,
/// multi-line, length, then the busy shell. Approval is requested only when
/// this returns `Ok`.
pub fn validate_terminal_run(
    raw_command: &str,
    raw_reason: Option<&str>,
    running: bool,
) -> Result<ValidatedTerminalCommand, TerminalRunError> {
    // Reject line endings before trimming: a lone trailing `\r` is still a
    // multi-line command and must never reach a shell.
    if raw_command.contains('\n') || raw_command.contains('\r') {
        return Err(TerminalRunError::MultiLine);
    }
    let command = raw_command.trim();
    if command.is_empty() {
        return Err(TerminalRunError::MissingCommand);
    }
    if command.chars().count() > MAX_TERMINAL_COMMAND_LENGTH {
        return Err(TerminalRunError::TooLong);
    }
    if running {
        return Err(TerminalRunError::Busy);
    }

    let reason = raw_reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(str::to_string);
    Ok(ValidatedTerminalCommand {
        command: command.to_string(),
        reason,
        destructive: is_destructive_command(command),
    })
}

/// `isError = !result.success || (exitCode != null && exitCode !== 0)`.
pub fn terminal_result_is_error(success: bool, exit_code: Option<i32>) -> bool {
    // `exitCode !== 0` in JS: an unknown exit code (timeout) is an error.
    !success || exit_code != Some(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn destructive(command: &str) -> bool {
        is_destructive_command(command)
    }

    #[test]
    fn every_dangerous_pattern_is_detected() {
        // 1/2: recursive+force rm, in both flag spellings and `-r`.
        assert!(destructive("rm -rf /"));
        assert!(destructive("rm -fr build"));
        assert!(destructive("sudo rm -r -f /tmp/x"));
        assert!(destructive("rm -r old-project"));
        // 3/4: history/untracked destruction.
        assert!(destructive("git reset --hard HEAD~1"));
        assert!(destructive("git clean -fdx"));
        // 5: filesystems.
        assert!(destructive("mkfs.ext4 /dev/sdb1"));
        assert!(destructive("mkfs /dev/sdb1"));
        // 6: raw disk writes.
        assert!(destructive("dd if=/dev/zero of=/dev/sda bs=1M"));
        // 7: power state.
        assert!(destructive("sudo shutdown -h now"));
        assert!(destructive("reboot"));
        assert!(destructive("halt"));
        assert!(destructive("poweroff"));
        // 8/9: ownership/mode on the whole tree.
        assert!(destructive("chmod -R 777 /"));
        assert!(destructive("chown -R me:me /"));
        // 10: fork bomb.
        assert!(destructive(":(){ :|:& };:"));
        // 11: Windows delete.
        assert!(destructive("del /f important.txt"));
        assert!(destructive("erase /s C:\\Temp"));
        assert!(destructive("del /q file"));
        // 12: Windows format.
        assert!(destructive("format c:"));
        // 13/14: PowerShell.
        assert!(destructive("Remove-Item -Recurse -Force C:\\Temp"));
        assert!(destructive("Stop-Computer"));
        assert!(destructive("Restart-Computer -Force"));
        // 15: raw disk redirection.
        assert!(destructive("cat image.iso > /dev/sda"));
    }

    #[test]
    fn safe_commands_are_not_flagged() {
        for command in [
            "rm notes.txt",
            "rm -i notes.txt",
            "git reset --soft HEAD~1",
            "git clean -n",
            "mkfsx --version",
            "echo dd",
            "chmod -R 755 ./build",
            "chown me notes.txt",
            "format --help",
            "Remove-Item notes.txt",
            "Stop-ComputerService",
            "cat notes.txt > /dev/null",
            "",
            "   ",
        ] {
            assert!(!destructive(command), "false positive for {command:?}");
        }
    }

    #[test]
    fn validation_trims_and_keeps_a_reason() {
        let validated = validate_terminal_run("  ls -la  ", Some("  list files "), false)
            .expect("valid");
        assert_eq!(validated.command, "ls -la");
        assert_eq!(validated.reason.as_deref(), Some("list files"));
        assert!(!validated.destructive);
    }

    #[test]
    fn validation_rejects_empty_and_multiline_commands() {
        assert_eq!(
            validate_terminal_run("  ", None, false),
            Err(TerminalRunError::MissingCommand)
        );
        assert_eq!(
            validate_terminal_run("echo one\nrm -rf /", None, false),
            Err(TerminalRunError::MultiLine)
        );
        assert_eq!(
            validate_terminal_run("echo one\r", None, false),
            Err(TerminalRunError::MultiLine)
        );
    }

    #[test]
    fn validation_enforces_the_four_thousand_character_cap() {
        let allowed = "a".repeat(MAX_TERMINAL_COMMAND_LENGTH);
        assert!(validate_terminal_run(&allowed, None, false).is_ok());
        let too_long = "a".repeat(MAX_TERMINAL_COMMAND_LENGTH + 1);
        assert_eq!(
            validate_terminal_run(&too_long, None, false),
            Err(TerminalRunError::TooLong)
        );
    }

    #[test]
    fn validation_rejects_a_busy_shell() {
        assert_eq!(
            validate_terminal_run("ls", None, true),
            Err(TerminalRunError::Busy)
        );
        assert_eq!(TerminalRunError::Busy.message(), TERMINAL_RUN_BUSY);
    }

    #[test]
    fn validation_flags_destructive_commands() {
        let validated = validate_terminal_run("rm -rf /tmp/x", None, false).expect("valid");
        assert!(validated.destructive);
        let reason = validate_terminal_run("ls", Some("   "), false).expect("valid");
        assert_eq!(reason.reason, None);
    }

    #[test]
    fn allowlist_is_exact_and_trimmed() {
        let mut policy = ApprovalPolicy::new();
        let session = "session-1";
        assert!(!policy.is_always_allowed(session, "ls"));

        assert_eq!(
            policy.effective_reply(
                session,
                "  ls -la  ",
                false,
                TerminalApprovalReply::Always
            ),
            TerminalApprovalReply::Once
        );
        assert!(policy.is_always_allowed(session, "ls -la"));
        assert!(!policy.is_always_allowed(session, "ls"));
        assert!(!policy.is_always_allowed("other-session", "ls -la"));
    }

    #[test]
    fn destructive_commands_are_never_allowlisted() {
        let mut policy = ApprovalPolicy::new();
        assert_eq!(
            policy.effective_reply("s", "rm -rf /", true, TerminalApprovalReply::Always),
            TerminalApprovalReply::Once
        );
        assert!(!policy.is_always_allowed("s", "rm -rf /"));
    }

    #[test]
    fn pending_requests_resolve_once_and_can_be_rejected() {
        let mut policy = ApprovalPolicy::new();
        let request = policy
            .request(ApprovalRequestInput {
                session_id: "s",
                command: "ls",
                reason: Some("list"),
                destructive: false,
                cwd: "/tmp",
                sender_destroyed: false,
                signal_aborted: false,
                timeout_ms: None,
                now_ms: 1_000,
            })
            .expect("request");
        assert_eq!(policy.pending_len(), 1);
        assert_eq!(
            policy.resolve(&request.request_id, TerminalApprovalReply::Once),
            Some(TerminalApprovalReply::Once)
        );
        assert_eq!(
            policy.resolve(&request.request_id, TerminalApprovalReply::Once),
            None
        );

        let second = policy
            .request(ApprovalRequestInput {
                session_id: "s",
                command: "pwd",
                reason: None,
                destructive: false,
                cwd: "/tmp",
                sender_destroyed: false,
                signal_aborted: false,
                timeout_ms: None,
                now_ms: 2_000,
            })
            .expect("request");
        assert_eq!(
            policy.cancel(&second.request_id),
            Some(TerminalApprovalReply::Reject)
        );
    }

    #[test]
    fn destroyed_senders_and_cancelled_turns_are_rejected_immediately() {
        let mut policy = ApprovalPolicy::new();
        for (destroyed, aborted) in [(true, false), (false, true), (true, true)] {
            assert!(policy
                .request(ApprovalRequestInput {
                    session_id: "s",
                    command: "ls",
                    reason: None,
                    destructive: false,
                    cwd: "/",
                    sender_destroyed: destroyed,
                    signal_aborted: aborted,
                    timeout_ms: None,
                    now_ms: 0,
                })
                .is_none());
        }
        assert_eq!(policy.pending_len(), 0);
    }

    #[test]
    fn approvals_expire_at_the_two_minute_deadline() {
        assert_eq!(APPROVAL_TIMEOUT_MS, 120_000);
        assert_eq!(TERMINAL_COMMAND_TIMEOUT_MS, 60_000);

        let mut policy = ApprovalPolicy::new();
        let request = policy
            .request(ApprovalRequestInput {
                session_id: "s",
                command: "sleep 5",
                reason: None,
                destructive: false,
                cwd: "/",
                sender_destroyed: false,
                signal_aborted: false,
                timeout_ms: None,
                now_ms: 1_000,
            })
            .expect("request");

        assert!(policy.expire(120_999).is_empty());
        assert_eq!(policy.expire(121_000), vec![request.request_id.clone()]);
        assert!(policy.pending(&request.request_id).is_none());
        assert_eq!(policy.pending_len(), 0);
    }

    #[test]
    fn forgetting_a_session_drops_its_allowlist_and_pending_requests() {
        let mut policy = ApprovalPolicy::new();
        policy.effective_reply("s1", "ls", false, TerminalApprovalReply::Always);
        policy.effective_reply("s2", "pwd", false, TerminalApprovalReply::Always);
        let request = policy
            .request(ApprovalRequestInput {
                session_id: "s1",
                command: "cat x",
                reason: None,
                destructive: false,
                cwd: "/",
                sender_destroyed: false,
                signal_aborted: false,
                timeout_ms: None,
                now_ms: 0,
            })
            .expect("request");

        let rejected = policy.forget_session("s1");
        assert_eq!(rejected, vec![request.request_id]);
        assert!(!policy.is_always_allowed("s1", "ls"));
        assert!(policy.is_always_allowed("s2", "pwd"));
    }

    #[test]
    fn terminal_results_treat_non_zero_exit_codes_as_errors() {
        assert!(!terminal_result_is_error(true, Some(0)));
        assert!(terminal_result_is_error(true, Some(1)));
        assert!(terminal_result_is_error(true, None)); // timed out
        assert!(terminal_result_is_error(false, Some(0)));
    }
}
