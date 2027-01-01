//! Desktop notifications for what happened while the window was NOT active
//! (the "notifications and desktop icon" task).
//!
//! The decision is pure: [`decide`] takes what happened and whether the
//! window was active, and returns the notification to send or `None`. The
//! call sites (main.rs) only supply the event and the window's active
//! state. [`notify_event`] is the whole path: decide, send or skip, and
//! one line per event in `~/.local/state/dsh-app/serve.log` — time, event
//! kind, window active yes/no/unknown, sent or not, and notify-send's
//! exit code and stderr (never titles, commands or text). Sending never
//! blocks the window: the command is spawned — no shell — and only a side
//! thread waits on it; a missing binary or a failed spawn is one log line
//! and the run goes on.
//!
//! The GNOME fact behind the app name (tested on this GNOME 50 desktop
//! with four notifications): every one linked to the installed app — app
//! name `dsh-rs` or the `desktop-entry=dsh-rs` hint — does not stay in
//! the notification list; the one with app name `RS window` and no hint
//! does. Hence [`APP_NAME`] and the never-send-a-hint rule in
//! [`build_command`].
//!
//! Text rule: a notification carries only the session title, the elapsed
//! time, the cause kind and the approved command — never reasoning, never
//! file contents. An approval carries the request's `target` (the exact
//! command for bash, the resolved path for edit/write) and, when the
//! request carries one, its `warning` — never the call's arguments: a
//! write's content must not ride a notification.

use std::process::Command;
use std::time::Duration;

use serde_json::Value;

/// The app name notifications carry (`notify-send --app-name`), and why it
/// is not `dsh-rs`: tested on this GNOME 50 desktop with four
/// notifications, every one linked to the installed app — app name
/// `dsh-rs` or the `desktop-entry=dsh-rs` hint — does not stay in the
/// notification list, while the one named `RS window` with no hint does.
/// So the app never sends a desktop-entry hint either ([`build_command`]).
pub const APP_NAME: &str = "Rustia";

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
    /// The 2026-12-26 task: the SPEED cell's lamp became Dead. The
    /// sentence is the lamp tooltip's — "No answer from the engine for
    /// 8 s", "The engine died", … — and goes once per Dead, until Alive.
    LampDead { sentence: String },
}

/// One notification to send: a summary, an optional body, and whether it
/// joins the "Done" replace chain (see [`replace_id_for`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub summary: String,
    pub body: Option<String>,
    /// True for the "Done" notifications: a new "Done" replaces the
    /// previous one instead of stacking (`--replace-id`). Every other
    /// notification keeps its own id and is never replaced by a "Done".
    pub done: bool,
}

/// Whether the window was active when the event arrived. An unreadable
/// state (the window handle gone) is [`ActiveState::Unknown`]: the window
/// is then treated as NOT active — the user may not be looking — while
/// the log line says "unknown".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveState {
    Active,
    Inactive,
    Unknown,
}

impl ActiveState {
    /// The state `decide` goes by: unknown counts as not active.
    pub fn is_active(self) -> bool {
        self == ActiveState::Active
    }

    /// The word the log line carries.
    pub fn label(self) -> &'static str {
        match self {
            ActiveState::Active => "yes",
            ActiveState::Inactive => "no",
            ActiveState::Unknown => "unknown",
        }
    }
}

/// The event kind the log line names — the same words [`decide`] knows.
pub fn event_kind(event: &NotifyEvent) -> &'static str {
    match event {
        NotifyEvent::TurnFinished { .. } => "done",
        NotifyEvent::TurnEndedByLimit => "limit",
        NotifyEvent::TurnEndedByError => "error",
        NotifyEvent::TurnStopped => "stopped",
        NotifyEvent::AutoContinue => "auto-continue",
        NotifyEvent::EngineDied => "engine-died",
        NotifyEvent::ApprovalNeeded { .. } => "approval",
        NotifyEvent::LampDead { .. } => "lamp-dead",
    }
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
                done: true,
            })
        }
        NotifyEvent::TurnEndedByLimit => Some(Notification {
            summary: "Rustia: turn ended at the limit".to_string(),
            body: None,
            done: false,
        }),
        NotifyEvent::TurnEndedByError => Some(Notification {
            summary: "Rustia: turn ended with an error".to_string(),
            body: None,
            done: false,
        }),
        NotifyEvent::EngineDied => Some(Notification {
            summary: "Rustia: the engine died".to_string(),
            body: None,
            done: false,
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
                done: false,
            })
        }
        // A user stop and an automatic continue are never notified.
        NotifyEvent::TurnStopped | NotifyEvent::AutoContinue => None,
        // The 2026-12-26 task: the lamp became Dead — the same sentence
        // as its tooltip, the "Rustia:" prefix like the rest.
        NotifyEvent::LampDead { sentence } => Some(Notification {
            summary: format!("Rustia: {sentence}"),
            body: None,
            done: false,
        }),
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
///
/// The driver/kernel task: when the request carries a `warning`, it goes
/// first, then " — ", then the text above; an absent or empty warning
/// reads as none and the text stays as it is.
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
    let base = one_line(base);
    let warning = one_line(
        params
            .get("warning")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    if warning.is_empty() {
        return base;
    }
    if base.is_empty() {
        return warning;
    }
    format!("{warning} — {base}")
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

/// The notify-send command for one notification — exact arguments, no
/// shell: `--app-name` [`APP_NAME`], `--icon` only when the installed icon
/// file exists, `--print-id` always (every send carries its own id),
/// `--replace-id` only when a previous "Done" is to be replaced, then the
/// summary and the body. Never a `--hint`: the desktop-entry hint is what
/// links a notification to the installed app, and GNOME 50 does not keep
/// those in the notification list (see [`APP_NAME`]).
pub fn build_command(
    notification: &Notification,
    icon: Option<&std::path::Path>,
    replace_id: Option<u32>,
) -> Command {
    let mut cmd = Command::new("notify-send");
    cmd.arg("--app-name").arg(APP_NAME);
    if let Some(icon) = icon {
        cmd.arg("--icon").arg(icon);
    }
    cmd.arg("--print-id");
    if let Some(id) = replace_id {
        cmd.arg("--replace-id").arg(id.to_string());
    }
    cmd.arg(&notification.summary);
    if let Some(body) = &notification.body {
        cmd.arg(body);
    }
    cmd
}

/// The replace-id for one send: only a "Done" replaces — the previous
/// "Done" — so a permission request keeps its own id (from `--print-id`)
/// and no "Done" ever replaces it. None until the first "Done" has an id.
pub fn replace_id_for(notification: &Notification, last_done: Option<u32>) -> Option<u32> {
    if notification.done {
        last_done
    } else {
        None
    }
}

/// The absolute path of the installed desktop icon —
/// `~/.local/share/icons/hicolor/scalable/apps/dsh-rs.svg`, written by
/// tools/install_desktop.sh — when the file exists; None otherwise, and
/// then the notification carries no icon.
pub fn installed_icon(home: &std::path::Path) -> Option<std::path::PathBuf> {
    let path = home.join(".local/share/icons/hicolor/scalable/apps/dsh-rs.svg");
    path.is_file().then_some(path)
}

fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// The id of the last "Done" notification sent, so the next "Done"
/// replaces it instead of stacking. Only "Done" notifications join the
/// chain; a side thread sets it after the send, so a second "Done" that
/// races the first one's reply simply has no id to replace yet.
static LAST_DONE_ID: std::sync::Mutex<Option<u32>> = std::sync::Mutex::new(None);

fn last_done_id() -> Option<u32> {
    *LAST_DONE_ID
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn set_last_done_id(id: u32) {
    *LAST_DONE_ID.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(id);
}

/// What one notify-send run reported: the exit code (None when the child
/// could not be waited on), its stderr, and the notification id
/// `--print-id` gave (None when there was none to read).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendReport {
    pub exit_code: Option<i32>,
    pub stderr: String,
    pub id: Option<u32>,
}

/// The id `--print-id` wrote to stdout: the first token, a u32. None when
/// there is nothing to read (notify-send failed before posting anything).
pub fn parse_print_id(stdout: &[u8]) -> Option<u32> {
    std::str::from_utf8(stdout)
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn wait_report(child: std::process::Child) -> SendReport {
    match child.wait_with_output() {
        Ok(out) => SendReport {
            exit_code: out.status.code(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            id: parse_print_id(&out.stdout),
        },
        Err(_) => SendReport {
            exit_code: None,
            stderr: String::new(),
            id: None,
        },
    }
}

/// One notification event end to end: decide, send or skip, and one log
/// line in serve.log. The window thread builds the command and spawns it;
/// the wait, the id capture and the log line of a spawned send happen on
/// the side thread, so the window never blocks on the daemon. An event
/// that decides to nothing (window active, or silent by design) is logged
/// and stops here.
///
/// Test builds (`cfg(test)`) never run this path — see the test stub
/// below: no notify-send, no serve.log line, so the suite never touches
/// the desktop. The decision and the texts ([`decide`], [`build_command`],
/// [`format_log_line`]) are pure and identical in every build; their
/// tests keep working.
#[cfg(not(test))]
pub fn notify_event(event: &NotifyEvent, active: ActiveState) {
    let kind = event_kind(event);
    let Some(notification) = decide(event, active.is_active()) else {
        append_log(&format_log_line(now_secs(), kind, active, false, None, None));
        return;
    };
    let done = notification.done;
    let icon = home_dir().and_then(|home| installed_icon(&home));
    let replace_id = replace_id_for(&notification, last_done_id());
    match build_command(&notification, icon.as_deref(), replace_id).spawn() {
        Ok(child) => {
            std::thread::spawn(move || {
                let report = wait_report(child);
                if done {
                    if let Some(id) = report.id {
                        set_last_done_id(id);
                    }
                }
                append_log(&format_log_line(
                    now_secs(),
                    kind,
                    active,
                    true,
                    report.exit_code,
                    Some(&report.stderr),
                ));
            });
        }
        Err(e) => {
            append_log(&format_log_line(
                now_secs(),
                kind,
                active,
                false,
                None,
                Some(&e.to_string()),
            ));
        }
    }
}

/// Test builds (`cfg(test)`): the suite must never post a desktop
/// notification nor write the real serve.log, so the end-to-end path does
/// nothing here. The tests check the command and the log line as text —
/// [`build_command`] and [`format_log_line`] are pure and unchanged.
#[cfg(test)]
pub fn notify_event(_event: &NotifyEvent, _active: ActiveState) {}

/// Send one notification and wait for notify-send, returning its report —
/// the `--test-notification` path: the same command [`notify_event`]
/// builds, waited on here instead of on a side thread. The "Done" chain is
/// updated as in the app, so the test notification replaces the previous
/// "Done" like any other.
pub fn send_blocking(notification: &Notification) -> Result<SendReport, String> {
    let icon = home_dir().and_then(|home| installed_icon(&home));
    let replace_id = replace_id_for(notification, last_done_id());
    let child = build_command(notification, icon.as_deref(), replace_id)
        .spawn()
        .map_err(|e| e.to_string())?;
    let report = wait_report(child);
    if notification.done {
        if let Some(id) = report.id {
            set_last_done_id(id);
        }
    }
    Ok(report)
}

/// The UTC time as `YYYY-MM-DDTHH:MM:SSZ` from seconds since the epoch
/// (no calendar crate: the days-since-epoch arithmetic is Hinnant's).
pub fn format_utc(unix_secs: u64) -> String {
    let secs = unix_secs as i64;
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (y + i64::from(m <= 2), m, d)
}

#[cfg(not(test))]
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One log line per notification event: time, event kind, window active
/// yes/no/unknown, sent or not, notify-send's exit code and stderr —
/// never titles, commands or notification text. `exit` and `stderr` are
/// None when notify-send never ran; a failed spawn puts its error in
/// `stderr`.
pub fn format_log_line(
    unix_secs: u64,
    kind: &str,
    active: ActiveState,
    sent: bool,
    exit: Option<i32>,
    stderr: Option<&str>,
) -> String {
    let exit = exit
        .map(|c| c.to_string())
        .unwrap_or_else(|| "-".to_string());
    let stderr = match stderr.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => s.to_string(),
        None => "-".to_string(),
    };
    format!(
        "{} notify event={kind} window_active={} sent={} exit={exit} stderr={stderr}",
        format_utc(unix_secs),
        active.label(),
        if sent { "yes" } else { "no" },
    )
}

/// One line to the app's log — the same file the server's stderr rides,
/// `~/.local/state/dsh-app/serve.log` (client.rs `open_log`). A log that
/// cannot be opened is skipped: a missing notification daemon must never
/// stall the window.
#[cfg(not(test))]
fn append_log(line: &str) {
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
    let _ = writeln!(file, "{line}");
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
    /// notify, with their texts; the two silent ones stay silent. Only the
    /// "Done" joins the replace chain.
    #[test]
    fn window_inactive_notifies_the_real_events() {
        assert_eq!(
            decide(&finished(), false),
            Some(Notification {
                summary: "Done".to_string(),
                body: Some("fix the parser · 1m 15s".to_string()),
                done: true,
            })
        );
        assert_eq!(
            decide(&NotifyEvent::TurnEndedByLimit, false),
            Some(Notification {
                summary: "Rustia: turn ended at the limit".to_string(),
                body: None,
                done: false,
            })
        );
        assert_eq!(
            decide(&NotifyEvent::TurnEndedByError, false),
            Some(Notification {
                summary: "Rustia: turn ended with an error".to_string(),
                body: None,
                done: false,
            })
        );
        assert_eq!(
            decide(&NotifyEvent::EngineDied, false),
            Some(Notification {
                summary: "Rustia: the engine died".to_string(),
                body: None,
                done: false,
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
                done: false,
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
                done: true,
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
                done: false,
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

    /// The driver/kernel warning goes first, then " — ", then the text;
    /// an absent or empty warning reads as none and the text stays as it
    /// is. A warning with no text at all stands alone.
    #[test]
    fn approval_command_puts_the_warning_first() {
        let params = json!({
            "toolName": "bash",
            "target": "sudo apt-get install nvidia-driver-580",
            "warning": "This changes the NVIDIA driver. A local patch of the driver would be lost."
        });
        assert_eq!(
            approval_command(&params),
            "This changes the NVIDIA driver. A local patch of the driver would be lost. — sudo apt-get install nvidia-driver-580"
        );
        // No warning: the text stays as it is.
        let plain = json!({ "toolName": "bash", "target": "cargo test" });
        assert_eq!(approval_command(&plain), "cargo test");
        // An empty warning reads as none.
        let empty = json!({ "target": "cargo test", "warning": "" });
        assert_eq!(approval_command(&empty), "cargo test");
        // A warning with no target and no tool name stands alone.
        let lone = json!({
            "warning": "This changes the kernel. The NVIDIA driver must be built again for it."
        });
        assert_eq!(
            approval_command(&lone),
            "This changes the kernel. The NVIDIA driver must be built again for it."
        );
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

    /// The app name is the one GNOME 50 keeps: not the installed app's
    /// name (tested with four notifications — every one linked to
    /// `dsh-rs.desktop`, by app name or by hint, vanishes from the list).
    #[test]
    fn app_name_is_the_gnome_kept_one() {
        assert_eq!(APP_NAME, "Rustia");
    }

    /// The exact arguments: app name first, the icon only when one is
    /// given, `--print-id` always, `--replace-id` only when given, then
    /// summary and body — and never a hint of any kind, least of all the
    /// desktop-entry hint that links a notification to the installed app.
    #[test]
    fn command_carries_the_exact_arguments() {
        let icon = std::path::Path::new(
            "/home/x/.local/share/icons/hicolor/scalable/apps/dsh-rs.svg",
        );
        let done = Notification {
            summary: "Done".to_string(),
            body: Some("t · 1s".to_string()),
            done: true,
        };
        let args: Vec<String> = build_command(&done, Some(icon), Some(42))
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "--app-name",
                "Rustia",
                "--icon",
                "/home/x/.local/share/icons/hicolor/scalable/apps/dsh-rs.svg",
                "--print-id",
                "--replace-id",
                "42",
                "Done",
                "t · 1s",
            ]
        );

        // No icon, no replace-id, no body: the permission request — its
        // own id, never replaced by a "Done".
        let approval = Notification {
            summary: "Needs your permission".to_string(),
            body: None,
            done: false,
        };
        let args: Vec<String> = build_command(&approval, None, None)
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec!["--app-name", "Rustia", "--print-id", "Needs your permission"]
        );
        assert!(
            args.iter().all(|a| !a.contains("hint") && !a.contains("desktop")),
            "no desktop-entry hint, ever"
        );
    }

    /// Only a "Done" replaces: the permission request keeps its own id and
    /// no "Done" ever replaces it; the first "Done" has nothing to replace.
    #[test]
    fn only_done_replaces_a_previous_done() {
        let done = Notification {
            summary: "Done".to_string(),
            body: None,
            done: true,
        };
        let approval = Notification {
            summary: "Needs your permission".to_string(),
            body: None,
            done: false,
        };
        assert_eq!(replace_id_for(&done, Some(7)), Some(7));
        assert_eq!(replace_id_for(&done, None), None);
        assert_eq!(replace_id_for(&approval, Some(7)), None);
    }

    /// The active state: unknown counts as NOT active (the user may not
    /// be looking) and the log line says "unknown".
    #[test]
    fn unknown_active_is_treated_as_not_active() {
        assert!(ActiveState::Active.is_active());
        assert!(!ActiveState::Inactive.is_active());
        assert!(!ActiveState::Unknown.is_active());
        assert_eq!(ActiveState::Active.label(), "yes");
        assert_eq!(ActiveState::Inactive.label(), "no");
        assert_eq!(ActiveState::Unknown.label(), "unknown");
    }

    /// Every event names itself in the log line.
    #[test]
    fn events_name_themselves_in_the_log() {
        assert_eq!(event_kind(&finished()), "done");
        assert_eq!(event_kind(&NotifyEvent::TurnEndedByLimit), "limit");
        assert_eq!(event_kind(&NotifyEvent::TurnEndedByError), "error");
        assert_eq!(event_kind(&NotifyEvent::TurnStopped), "stopped");
        assert_eq!(event_kind(&NotifyEvent::AutoContinue), "auto-continue");
        assert_eq!(event_kind(&NotifyEvent::EngineDied), "engine-died");
        assert_eq!(
            event_kind(&NotifyEvent::ApprovalNeeded {
                command: String::new()
            }),
            "approval"
        );
    }

    /// The log line: time, event kind, window active, sent or not, exit
    /// code and stderr — never titles or notification text. An empty
    /// stderr reads as `-`, and one that never ran has no exit code.
    #[test]
    fn log_line_records_every_decision() {
        assert_eq!(
            format_log_line(0, "done", ActiveState::Inactive, true, Some(0), Some("")),
            "1970-01-01T00:00:00Z notify event=done window_active=no sent=yes exit=0 stderr=-"
        );
        assert_eq!(
            format_log_line(0, "approval", ActiveState::Active, false, None, None),
            "1970-01-01T00:00:00Z notify event=approval window_active=yes sent=no exit=- stderr=-"
        );
        assert_eq!(
            format_log_line(
                0,
                "error",
                ActiveState::Unknown,
                false,
                None,
                Some("spawn failed: No such file or directory")
            ),
            "1970-01-01T00:00:00Z notify event=error window_active=unknown sent=no exit=- stderr=spawn failed: No such file or directory"
        );
        assert_eq!(
            format_log_line(
                0,
                "done",
                ActiveState::Inactive,
                true,
                Some(1),
                Some("notification not supported\n")
            ),
            "1970-01-01T00:00:00Z notify event=done window_active=no sent=yes exit=1 stderr=notification not supported"
        );
    }

    /// The UTC time reads as ISO 8601, checked against the epoch, the
    /// day's end, and two known year boundaries (2024 is a leap year).
    #[test]
    fn utc_time_reads_as_iso() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(86_399), "1970-01-01T23:59:59Z");
        assert_eq!(format_utc(90_061), "1970-01-02T01:01:01Z");
        assert_eq!(format_utc(1_709_164_800), "2024-02-29T00:00:00Z");
        assert_eq!(format_utc(1_767_225_600), "2026-01-01T00:00:00Z");
    }

    /// The icon: the installed file's absolute path when it exists, else
    /// nothing — then the notification carries no icon.
    #[test]
    fn icon_only_when_the_installed_file_exists() {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        // The name carries the nanoseconds of the clock, so a folder left
        // by an old run never collides, and the folder is removed when the
        // test ends, also when it fails.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after the epoch")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "dsh-notify-icon-{}-{}-{nanos}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        struct TempFolder(std::path::PathBuf);
        impl Drop for TempFolder {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _folder = TempFolder(dir.clone());
        assert_eq!(installed_icon(&dir), None);
        let icon = dir.join(".local/share/icons/hicolor/scalable/apps/dsh-rs.svg");
        std::fs::create_dir_all(icon.parent().unwrap()).unwrap();
        std::fs::write(&icon, b"<svg/>").unwrap();
        assert_eq!(installed_icon(&dir), Some(icon.clone()));
        assert!(icon.ends_with("dsh-rs.svg"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The id `--print-id` wrote: the first token of stdout, a u32;
    /// nothing to read when notify-send failed before posting anything.
    #[test]
    fn print_id_is_the_first_token() {
        assert_eq!(parse_print_id(b"1234\n"), Some(1234));
        assert_eq!(parse_print_id(b"  7 \n"), Some(7));
        assert_eq!(parse_print_id(b""), None);
        assert_eq!(parse_print_id(b"not a number"), None);
    }
}
