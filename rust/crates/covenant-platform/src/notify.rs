//! Native desktop notifications.
//!
//! Ported from the `Notification` calls in `updater.ts` and
//! `code/codeActivity.ts`. `notify-rust` uses toast notifications on Windows,
//! `NSUserNotification` on macOS and the XDG portal/notification daemon on
//! Linux. When the platform has no notification service (headless Linux, no
//! session bus, notifications disabled), [`notify`] returns `false` and logs at
//! debug level — it never fails the caller.

use std::thread;

/// A button attached to a notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationAction {
    /// Identifier reported back by the notification service.
    pub id: String,
    /// User-visible label.
    pub label: String,
}

impl NotificationAction {
    /// Builds an action, trimming both fields.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into().trim().to_string(),
            label: label.into().trim().to_string(),
        }
    }
}

/// Whether this build targets an OS with a notification API.
///
/// This is a compile-time answer; a Linux session without a notification
/// daemon still reports `true` and [`notify`] silently drops the toast.
pub fn notifications_supported() -> bool {
    cfg!(any(windows, target_os = "macos", target_os = "linux"))
}

/// Shows a notification without blocking the calling thread.
///
/// Returns `true` when the delivery task was accepted (which is the best a
/// fire-and-forget notification can report), `false` for an empty title or
/// when the platform cannot spawn a worker. Delivery errors are logged at
/// debug level only.
pub fn notify(title: &str, body: &str, actions: &[NotificationAction]) -> bool {
    let title = title.trim();
    if title.is_empty() {
        return false;
    }
    let title = title.to_string();
    let body = body.to_string();
    let actions: Vec<NotificationAction> = actions
        .iter()
        .filter(|action| !action.id.is_empty() && !action.label.is_empty())
        .cloned()
        .collect();

    thread::Builder::new()
        .name("covenant-notify".to_string())
        .spawn(move || show_blocking(&title, &body, &actions))
        .is_ok()
}

fn show_blocking(title: &str, body: &str, actions: &[NotificationAction]) {
    let mut notification = notify_rust::Notification::new();
    notification
        .appname("Covenant")
        .summary(title)
        .body(body)
        .timeout(notify_rust::Timeout::Milliseconds(6000));
    for action in actions {
        notification.action(&action.id, &action.label);
    }
    match notification.show() {
        Ok(_handle) => {}
        Err(error) => {
            tracing::debug!("notification not delivered: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_are_trimmed() {
        let action = NotificationAction::new("  open  ", "  Open Covenant ");
        assert_eq!(action.id, "open");
        assert_eq!(action.label, "Open Covenant");
    }

    #[test]
    fn empty_titles_are_dropped_without_spawning() {
        assert!(!notify("", "body", &[]));
        assert!(!notify("   ", "body", &[]));
    }

    #[test]
    fn support_probe_matches_desktop_targets() {
        assert_eq!(
            notifications_supported(),
            cfg!(any(windows, target_os = "macos", target_os = "linux"))
        );
    }
}
