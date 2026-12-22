//! Desktop notifications for what happened while the window was NOT active
//! (the "notifications and desktop icon" task).
//!
//! The decision is pure: [`decide`] takes what happened and whether the
//! window was active, and returns the notification to send or `None`. The
//! call sites (main.rs) only supply the event and the window's active
//! state. Sending never blocks the window: [`send`] spawns `notify-send`
//! directly — no shell — and never waits on it; a missing binary or a
//! failed spawn is one line in the app's log ([`log_send_failure`]) and
//! the run goes on.
//!
//! Text rule: a notification carries only the session title, the elapsed
//! time, the cause kind and the approved command — never reasoning, never
//! file contents. An approval carries the request's `target` (the exact
//! command for bash, the resolved path for edit/write), never the call's
//! arguments: a write's content must not ride a notification.

use std::process::Command;
use std::time::Duration;

use serde_json::Value;

/// The app name notifications carry (`notify-send --app-name`).
pub const APP_NAME: &str = "dsh-rs";

/// The command cap of an approval notification, in characters (the task).
pub const MAX_COMMAND_CHARS: usize = 100;

/// What happened, as far as notifications are concerned. The call sites
/// build one of these at the event; [`decide`] turns it into a
/// notification or nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyEvent {
    /// A turn ended because the reply finished: "Done" plus the session
    /// title and the elapsed time.
    TurnFinished {
        title: String,
        elapsed: Option<Duration>,
    },
    /// A turn ended at a limit: the token limit or the step limit.
    TurnEndedByLimit,
    /// A turn ended with an error.
    TurnEndedByError,
    /// The user stopped the turn (`session/interrupt`): never notified.
    TurnStopped,
    /// An automatic continue (the agent going on by itself after a cut
    /// reply): never notified.
    AutoContinue,
    /// The engine process died.
    EngineDied,
    /// The server asks permission for a command.
    ApprovalNeeded { command: String },
}

/// One notification to send: a summary and an optional body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub summary: String,
    pub body: Option<String>,
}

/// The decision (pure): event + window active -> notification or none.
///
/// A notification goes out only while the window is NOT active; with the
/// window active the user is looking at the app and hears nothing. The two
/// "by design silent" events — a user-stopped turn and an automatic
/// continue — never notify, active or not. At most one notification per
/// event: the call sites fire one decision per event instance (one
/// `turn/end` per turn, one new approval card, one death).
pub fn decide(event: &NotifyEvent, window_active: bool) -> Option<Notification> {
    if window_active {
        return None;
    }
    match event {
        NotifyEvent::TurnFinished { title, elapsed } => {
            let body = match elapsed {
                Some(d) => format!("{title} · {}", format_elapsed(*d)),
                None => title.clone(),
            };
            Some(Notification {
                summary: "Done".to_string(),
                body: Some(body),
            })
        }
        NotifyEvent::TurnEndedByLimit => Some(Notification {
            summary: "dsh-rs: turn ended at the limit".to_string(),
            body: None,
        }),
        NotifyEvent::TurnEndedByError => Some(Notification {
            summary: "dsh-rs: turn ended with an error".to_string(),
            body: None,
        }),
        NotifyEvent::EngineDied => Some(Notification {
            summary: "dsh-rs: the engine died".to_string(),
            body: None,
        }),
        NotifyEvent::ApprovalNeeded { command } => {
            let command = clamp_chars(command, MAX_COMMAND_CHARS);
            Some(Notification {
                summary: "Needs your permission".to_string(),
                body: if command.is_empty() {
                    None
                } else {
                    Some(command)
                },
            })
        }
        // A user stop and an automatic continue are never notified.
        NotifyEvent::TurnStopped | NotifyEvent::AutoContinue => None,
    }
}

/// The notification event of a `turn/end`'s reason kind, with the session
/// title and the turn's elapsed time for the "Done" body. `aborted` and
/// `interrupted` are the user's stop — [`NotifyEvent::TurnStopped`], which
/// decides to nothing. An unknown kind returns `None`: the app says nothing
/// rather than guess.
pub fn turn_end_event(
    kind: &str,
    title: String,
    elapsed: Option<Duration>,
) -> Option<NotifyEvent> {
    match kind {
        "completed" => Some(NotifyEvent::TurnFinished { title, elapsed }),
        "max-tokens" | "step-limit" => Some(NotifyEvent::TurnEndedByLimit),
        "error" => Some(NotifyEvent::TurnEndedByError),
        "aborted" | "interrupted" => Some(NotifyEvent::TurnStopped),
        _ => None,
    }
}

/// The event of a `session.event` envelope when it is an automatic
/// continue — a `user/message` whose `source.kind` is `auto-continue`, the
/// agent going on by itself after a reply cut by the token limit
/// (state.rs `user/message`). `None` for every other envelope.
pub fn auto_continue_event(env: &Value) -> Option<NotifyEvent> {
    if env.get("type").and_then(Value::as_str) != Some("user/message") {
        return None;
    }
    let kind = env
        .get("data")
        .and_then(|data| data.get("source"))
        .and_then(|source| source.get("kind"))
        .and_then(Value::as_str);
    (kind == Some("auto-continue")).then_some(NotifyEvent::AutoContinue)
}

/// The text an approval notification carries: the request's `target` — the
/// exact command for bash, the resolved path for edit/write — with its
/// whitespace collapsed so a multi-line command reads as one line. When
/// the request carries no target, the tool name stands in. Never the
/// call's arguments: a write's content must not ride a notification.
pub fn approval_command(params: &Value) -> String {
    let target = params
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let base = if target.trim().is_empty() {
        params
            .get("toolName")
            .and_then(Value::as_str)
            .unwrap_or_default()
    } else {
        target
    };
    one_line(base)
}

/// Runs of whitespace become a single space; the result is trimmed.
fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            in_space = !out.is_empty();
        } else {
            if in_space {
                out.push(' ');
                in_space = false;
            }
            out.push(c);
        }
    }
    out
}

/// Cut `text` at `max` characters — never mid-character — with a "…" tail
/// when anything was cut, so the result is at most `max` characters long.
/// A `max` of 0 yields the empty string: nothing fits.
pub fn clamp_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// The elapsed time of the "Done" body: `1h 05m`, `12m 03s` or `45s`.
pub fn format_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

/// Send one notification without a shell and without blocking: `notify-send`
/// is spawned and its exit is never waited on. `Err` when the binary is
/// missing or the spawn fails; the caller logs one line and goes on.
pub fn send(notification: &Notification) -> Result<(), String> {
    let mut cmd = Command::new("notify-send");
    cmd.arg("--app-name").arg(APP_NAME);
    cmd.arg(&notification.summary);
    if let Some(body) = &notification.body {
        cmd.arg(body);
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    // Reap on a side thread: the window never waits on the daemon, and the
    // child is still waited on, so no zombie lingers in the process table.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// One line to the app's log — the same file the server's stderr rides,
/// `~/.local/state/dsh-app/serve.log` (client.rs `open_log`): what failed
/// to send, then the run goes on. A log that cannot be opened is skipped:
/// a missing notification daemon must never stall the window.
pub fn log_send_failure(summary: &str, error: &str) {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let dir = std::path::Path::new(&home).join(".local/state/dsh-app");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("serve.log"))
    else {
        return;
    };
    use std::io::Write;
    let _ = writeln!(file, "notify-send failed for {summary:?}: {error}");
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    fn finished() -> NotifyEvent {
        NotifyEvent::TurnFinished {
            title: "fix the parser".to_string(),
            elapsed: Some(Duration::from_secs(75)),
        }
    }

    /// Every event with the window active: nothing goes out — the user is
    /// looking at the app.
    #[test]
    fn window_active_says_nothing_for_every_event() {
        let events = [
            finished(),
            NotifyEvent::TurnEndedByLimit,
            NotifyEvent::TurnEndedByError,
            NotifyEvent::EngineDied,
            NotifyEvent::ApprovalNeeded {
                command: "rm -rf build".to_string(),
            },
            NotifyEvent::TurnStopped,
            NotifyEvent::AutoContinue,
        ];
        for event in &events {
            assert_eq!(decide(event, true), None, "{event:?} must stay silent");
        }
    }

    /// The same events with the window NOT active: the four real events
    /// notify, with their texts; the two silent ones stay silent.
    #[test]
    fn window_inactive_notifies_the_real_events() {
        assert_eq!(
            decide(&finished(), false),
            Some(Notification {
                summary: "Done".to_string(),
                body: Some("fix the parser · 1m 15s".to_string()),
            })
        );
        assert_eq!(
            decide(&NotifyEvent::TurnEndedByLimit, false),
            Some(Notification {
                summary: "dsh-rs: turn ended at the limit".to_string(),
                body: None,
            })
        );
        assert_eq!(
            decide(&NotifyEvent::TurnEndedByError, false),
            Some(Notification {
                summary: "dsh-rs: turn ended with an error".to_string(),
                body: None,
            })
        );
        assert_eq!(
            decide(&NotifyEvent::EngineDied, false),
            Some(Notification {
                summary: "dsh-rs: the engine died".to_string(),
                body: None,
            })
        );
        assert_eq!(
            decide(
                &NotifyEvent::ApprovalNeeded {
                    command: "cargo test".to_string()
                },
                false
            ),
            Some(Notification {
                summary: "Needs your permission".to_string(),
                body: Some("cargo test".to_string()),
            })
        );
    }

    /// The user's stop and the automatic continue never notify, even with
    /// the window away: they are events by design, not news.
    #[test]
    fn stops_and_auto_continues_never_notify() {
        assert_eq!(decide(&NotifyEvent::TurnStopped, false), None);
        assert_eq!(decide(&NotifyEvent::AutoContinue, false), None);
    }

    /// A finished turn without an elapsed time carries the title alone.
    #[test]
    fn done_without_elapsed_is_just_the_title() {
        let event = NotifyEvent::TurnFinished {
            title: "dsh-rs".to_string(),
            elapsed: None,
        };
        assert_eq!(
            decide(&event, false),
            Some(Notification {
                summary: "Done".to_string(),
                body: Some("dsh-rs".to_string()),
            })
        );
    }

    /// An approval with nothing to show (no target, no tool name) carries
    /// no body rather than an empty one.
    #[test]
    fn approval_without_a_command_has_no_body() {
        let event = NotifyEvent::ApprovalNeeded {
            command: String::new(),
        };
        assert_eq!(
            decide(&event, false),
            Some(Notification {
                summary: "Needs your permission".to_string(),
                body: None,
            })
        );
    }

    /// The wire kinds map to the events they mean; an unknown kind says
    /// nothing rather than guessing.
    #[test]
    fn turn_end_kinds_map_to_events() {
        let title = "t".to_string();
        assert_eq!(
            turn_end_event("completed", title.clone(), None),
            Some(NotifyEvent::TurnFinished {
                title: "t".to_string(),
                elapsed: None
            })
        );
        assert_eq!(turn_end_event("max-tokens", title.clone(), None), Some(NotifyEvent::TurnEndedByLimit));
        assert_eq!(turn_end_event("step-limit", title.clone(), None), Some(NotifyEvent::TurnEndedByLimit));
        assert_eq!(turn_end_event("error", title.clone(), None), Some(NotifyEvent::TurnEndedByError));
        assert_eq!(turn_end_event("aborted", title.clone(), None), Some(NotifyEvent::TurnStopped));
        assert_eq!(turn_end_event("interrupted", title.clone(), None), Some(NotifyEvent::TurnStopped));
        assert_eq!(turn_end_event("something-new", title, None), None);
    }

    /// Only a `user/message` whose source is an automatic continue is the
    /// continue event; every other envelope is not.
    #[test]
    fn auto_continue_recognises_only_the_auto_continue_message() {
        let cont = json!({
            "type": "user/message",
            "data": { "source": { "kind": "auto-continue" } }
        });
        assert!(auto_continue_event(&cont).is_some());
        let plain = json!({
            "type": "user/message",
            "data": { "source": { "kind": "user" } }
        });
        assert!(auto_continue_event(&plain).is_none());
        let other = json!({ "type": "turn/end", "data": {} });
        assert!(auto_continue_event(&other).is_none());
    }

    /// The approval text is the request's target, one line; with no target
    /// the tool name stands in; never the arguments.
    #[test]
    fn approval_command_is_the_target_on_one_line() {
        let params = json!({
            "toolName": "bash",
            "target": "cargo test\n  --release",
            "arguments": { "command": "secret content" }
        });
        assert_eq!(approval_command(&params), "cargo test --release");
        let no_target = json!({ "toolName": "edit" });
        assert_eq!(approval_command(&no_target), "edit");
        let nothing = json!({});
        assert_eq!(approval_command(&nothing), "");
    }

    /// The clamp: at most `max` characters, never mid-character, "…" when
    /// anything was cut.
    #[test]
    fn clamp_respects_the_character_cap() {
        assert_eq!(clamp_chars("short", 100), "short");
        assert_eq!(clamp_chars("exactly100!", 0).chars().count(), 0);
        let cut = clamp_chars(&"a".repeat(150), 100);
        assert_eq!(cut.chars().count(), 100);
        assert!(cut.ends_with('…'));
        assert!(cut.starts_with('a'));
        // Multi-byte characters are never split: 100 characters of "ñ"
        // (two bytes each) clamp to 100 characters, not 100 bytes.
        let wide = "ñ".repeat(150);
        let cut = clamp_chars(&wide, 100);
        assert_eq!(cut.chars().count(), 100);
        assert!(cut.chars().all(|c| c == 'ñ' || c == '…'));
    }

    /// The elapsed time reads as hours/minutes/seconds.
    #[test]
    fn elapsed_reads_as_time() {
        assert_eq!(format_elapsed(Duration::from_secs(45)), "45s");
        assert_eq!(format_elapsed(Duration::from_secs(75)), "1m 15s");
        assert_eq!(format_elapsed(Duration::from_secs(3661)), "1h 01m");
    }
}
