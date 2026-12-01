//! `ipc/terminal.ts` — pseudo-terminal sessions.
//!
//! PTY spawn/IO lives in `covenant-platform::pty`, which is not ported yet, so
//! every command answers `NOT_IMPLEMENTED` with the exact channel name. The
//! command surface is kept complete so the UI can be wired today and the
//! handlers only have to call the platform adapter later.

use covenant_core::protocol::{TerminalCommand, TerminalEvent, UiError};

use crate::commands::Dispatcher;

/// Reason attached to every terminal `NOT_IMPLEMENTED` event.
pub const NOT_PORTED: &str = "The terminal needs covenant-platform::pty (not ported yet).";

impl Dispatcher {
    pub(crate) async fn terminal(&self, command: TerminalCommand) {
        let channel = match &command {
            TerminalCommand::Start { .. } => "terminal:start",
            TerminalCommand::Write { .. } => "terminal:input",
            TerminalCommand::Resize { .. } => "terminal:resize",
            TerminalCommand::Kill(_) => "terminal:kill",
            TerminalCommand::Run { .. } => "terminal:run-command",
            TerminalCommand::ReplyApproval { .. } => "terminal:approval-reply",
            TerminalCommand::GetState(_) => "terminal:state",
        };
        tracing::info!(channel, "terminal command refused");
        self.ui.terminal(TerminalEvent::Error(UiError::new(
            "NOT_IMPLEMENTED",
            format!("{channel}: {NOT_PORTED}"),
        )));
    }
}

#[cfg(test)]
mod tests {
    use crate::commands::test_support::{temp_root, Harness};
    use covenant_core::protocol::{AppCommand, AppEvent, TerminalCommand, TerminalEvent};

    #[tokio::test]
    async fn every_terminal_command_reports_not_implemented() {
        let mut harness = Harness::new(
            temp_root("terminal"),
            crate::chat_backend::default_backend(),
        );
        let commands = [
            TerminalCommand::Start { session_id: None },
            TerminalCommand::Write {
                session_id: "s".into(),
                data: "ls\n".into(),
            },
            TerminalCommand::Resize {
                session_id: "s".into(),
                cols: 80,
                rows: 24,
            },
            TerminalCommand::Kill("s".into()),
            TerminalCommand::Run {
                session_id: "s".into(),
                command: "ls".into(),
            },
            TerminalCommand::ReplyApproval {
                request_id: "r".into(),
                reply: "once".into(),
            },
            TerminalCommand::GetState("s".into()),
        ];
        for command in commands {
            harness.run(AppCommand::Terminal(command)).await;
            let events = harness.events();
            assert!(events.iter().any(|event| matches!(
                event,
                AppEvent::Terminal(TerminalEvent::Error(error))
                    if error.code == "NOT_IMPLEMENTED"
            )));
        }
    }
}
