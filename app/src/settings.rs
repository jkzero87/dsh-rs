//! Settings part 1 (Juan 2026-12-24): the new-session defaults and the look
//! preferences, saved in `~/.local/state/dsh-app/settings.json` the moment a
//! choice is clicked. Written atomically — a temporary file renamed into
//! place, the way [`super::layout`] and [`super::last_folder`] do it — so a
//! crash mid-write leaves the old memory in place. A missing file, JSON that
//! does not parse, or a value outside the allowed set falls back to the
//! default for that one field, never for the whole file; the app never fails
//! to start over a settings file.
//!
//! Under `cfg(test)` the view starts from the defaults and neither reads nor
//! writes the real file: [`load`] returns [`Settings::default`] and [`save`]
//! does nothing, while [`load_in`] / [`save_in`] stay real so the round-trip
//! test can use a temporary directory.
//!
//! The settings panel itself lives here too ([`panel`]): a card over the chat
//! column with the sidebar and the title bar still visible.

use std::path::Path;

use serde::Serialize;

use super::*;

/// The saved settings. `effort`, `auto_approve` and `folder` decide what a
/// new session starts with; `text_size`, the reading width (stored in
/// [`super::layout`], not here) and `wallpaper` decide how the window looks.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Settings {
    /// The reasoning effort a new session starts with: `low`, `high` or
    /// `xhigh`. A command-line `--effort` still wins.
    pub(crate) effort: String,
    /// The permission a new session starts with: `false` asks, `true`
    /// auto-approves the task's commands.
    #[serde(rename = "autoApprove")]
    pub(crate) auto_approve: bool,
    /// The folder a new session starts in. Absent means the last folder used
    /// (today's behaviour); a path means always that folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) folder: Option<String>,
    /// The conversation text size in px: 15, 16, 17, 18 or 20.
    #[serde(rename = "textSize")]
    pub(crate) text_size: u32,
    /// How dark the image is behind the window: `soft`, `medium` or `dark`.
    pub(crate) wallpaper: String,
    /// Settings task part 2: the agent keeps a map of what it read, for
    /// after it forgets. On by default.
    pub(crate) notebook: bool,
    /// Settings task part 2: shorten the old long thoughts when the context
    /// fills up. Off by default: they are kept.
    #[serde(rename = "keepThinking")]
    pub(crate) keep_thinking: bool,
    /// The fold of applied edits (2026-12-26): old applied edits leave the
    /// context for one note. On by default — the live trial passed; a saved
    /// `false` stays false.
    #[serde(rename = "foldEdits")]
    pub(crate) fold_edits: bool,
    /// The optional automatic review (2026-12-27): when a task that changed
    /// code ends well, a new session reviews the changes by itself. Off by
    /// default; it applies at once and adds no engine argument.
    #[serde(rename = "autoReview")]
    pub(crate) auto_review: bool,
    /// Settings task part 2: notify when a task ends. On by default.
    #[serde(rename = "notifyFinished")]
    pub(crate) notify_finished: bool,
    /// Settings task part 2: notify when a command waits for the answer.
    /// On by default.
    #[serde(rename = "notifyPermission")]
    pub(crate) notify_permission: bool,
    /// Settings task part 2: notify about errors, limits and the engine
    /// stopping. On by default.
    #[serde(rename = "notifyProblems")]
    pub(crate) notify_problems: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            effort: super::DEFAULT_NEW_SESSION_EFFORT.to_string(),
            auto_approve: false,
            folder: None,
            text_size: 17,
            wallpaper: "medium".to_string(),
            notebook: true,
            keep_thinking: false,
            fold_edits: true,
            auto_review: false,
            notify_finished: true,
            notify_permission: true,
            notify_problems: true,
        }
    }
}

/// The state directory: `~/.local/state/dsh-app`. `None` when HOME is not
/// set — then nothing is remembered and the defaults show. Only the real
/// load and save use it; under `cfg(test)` they never touch the file.
#[cfg(not(test))]
fn state_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| {
        Path::new(&home)
            .join(".local")
            .join("state")
            .join("dsh-app")
    })
}

/// Load the settings from `dir`: a missing file, JSON that does not parse, or
/// a value outside the allowed set falls back to the default for that one
/// field, never for the whole file.
pub fn load_in(dir: &Path) -> Settings {
    let Ok(text) = std::fs::read_to_string(dir.join("settings.json")) else {
        return Settings::default();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Settings::default();
    };
    Settings {
        effort: sane_effort(value.get("effort")),
        auto_approve: sane_bool(value.get("autoApprove"), false),
        folder: sane_folder(value.get("folder")),
        text_size: sane_text_size(value.get("textSize")),
        wallpaper: sane_wallpaper(value.get("wallpaper")),
        notebook: sane_bool(value.get("notebook"), true),
        keep_thinking: sane_bool(value.get("keepThinking"), false),
        fold_edits: sane_bool(value.get("foldEdits"), true),
        auto_review: sane_bool(value.get("autoReview"), false),
        notify_finished: sane_bool(value.get("notifyFinished"), true),
        notify_permission: sane_bool(value.get("notifyPermission"), true),
        notify_problems: sane_bool(value.get("notifyProblems"), true),
    }
}

/// An effort value the selector offers. Anything else is the default —
/// [`super::DEFAULT_NEW_SESSION_EFFORT`], not a "high" written by hand
/// (Rustia, Juan 2026-12-24).
fn sane_effort(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "low" | "high" | "xhigh"))
        .unwrap_or(super::DEFAULT_NEW_SESSION_EFFORT)
        .to_string()
}

/// A boolean; anything that is not one is `default`, the field's own default.
fn sane_bool(value: Option<&Value>, default: bool) -> bool {
    value.and_then(Value::as_bool).unwrap_or(default)
}

/// A folder path: a non-empty string, else no preference (last folder used).
fn sane_folder(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// A text size the row offers. Anything else is the default.
fn sane_text_size(value: Option<&Value>) -> u32 {
    value
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| matches!(n, 15 | 16 | 17 | 18 | 20))
        .unwrap_or(17)
}

/// A wallpaper choice the row offers. Anything else is the default.
fn sane_wallpaper(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "soft" | "medium" | "dark"))
        .unwrap_or("medium")
        .to_string()
}

/// The saved settings from the real state directory, best effort. Under
/// `cfg(test)` the view starts from the defaults and never reads the file.
#[cfg(not(test))]
pub fn load() -> Settings {
    match state_dir() {
        Some(dir) => load_in(&dir),
        None => Settings::default(),
    }
}

/// Save `settings` to the real state directory, best effort. Under `cfg(test)`
/// this does nothing: the tests never write the real file.
#[cfg(not(test))]
pub fn save(settings: &Settings) {
    if let Some(dir) = state_dir() {
        let _ = save_in(&dir, settings);
    }
}

/// Under `cfg(test)` the view starts from the defaults.
#[cfg(test)]
pub fn load() -> Settings {
    Settings::default()
}

/// Under `cfg(test)` nothing is written to the real file.
#[cfg(test)]
pub fn save(_settings: &Settings) {}

/// Save `settings` into `dir` atomically: written to a temporary name first
/// and renamed into place, so a crash mid-write leaves the old memory in
/// place. Best effort: a failure says nothing and the next save retries.
pub fn save_in(dir: &Path, settings: &Settings) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let text = serde_json::to_string_pretty(settings)?;
    let tmp = dir.join(format!("settings.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, dir.join("settings.json"))
}

/// Settings task part 2: the extra arguments the engine starts with. The
/// working memory off asks for `--no-notebook`; keeping the old thoughts
/// asks for `--keep-thinking`; the fold of applied edits off asks for
/// `--no-fold-edits` (it is on by default, so on it asks for nothing). With
/// the defaults there are none.
pub fn engine_args(settings: &Settings) -> Vec<&'static str> {
    let mut args = Vec::new();
    if !settings.notebook {
        args.push("--no-notebook");
    }
    if settings.keep_thinking {
        args.push("--keep-thinking");
    }
    if !settings.fold_edits {
        args.push("--no-fold-edits");
    }
    args
}

/// Settings task part 2: whether the user wants this event's notification.
/// The finished switch answers for a finished turn, the permission switch
/// for an approval, the problems switch for a limit, an error and the
/// engine dying. The user's stop and the automatic continue have no
/// switch: they go on as today.
pub fn wants(settings: &Settings, event: &NotifyEvent) -> bool {
    match event {
        NotifyEvent::TurnFinished { .. } => settings.notify_finished,
        NotifyEvent::ApprovalNeeded { .. } => settings.notify_permission,
        NotifyEvent::TurnEndedByLimit | NotifyEvent::TurnEndedByError | NotifyEvent::EngineDied => {
            settings.notify_problems
        }
        NotifyEvent::TurnStopped | NotifyEvent::AutoContinue => true,
        // The 2026-12-26 task: the lamp's Dead sentence is an alert about
        // the engine itself — it goes on as today, no switch of its own.
        NotifyEvent::LampDead { .. } => true,
    }
}

// ---------------------------------------------------------------------------
// Settings task part 3 (Juan 2026-12-24): the Storage and Engine sections
// ---------------------------------------------------------------------------

/// The sizes of the three data folders and the window log, in bytes.
/// `None` when the folder or the file does not exist — the row shows "—"
/// for it. Filled by [`storage_info`] when the settings panel opens.
#[derive(Debug, Clone, Default)]
pub struct StorageInfo {
    /// `~/.local/share/dsh-rs/sessions`: every session, with its log.
    pub sessions: Option<u64>,
    /// `~/.local/share/dsh-rs/snapshots`: the per-turn git records.
    pub snapshots: Option<u64>,
    /// `~/.local/share/dsh-rs/images`: what was attached to messages.
    pub images: Option<u64>,
    /// `~/.local/state/dsh-app/serve.log`: the window's log file.
    pub log: Option<u64>,
}

/// Fill [`StorageInfo`] from the data folder (`~/.local/share/dsh-rs`)
/// and the log path. The folders are walked without following links; a
/// missing folder is `None`.
pub fn storage_info(data_dir: &Path, log_path: &Path) -> StorageInfo {
    StorageInfo {
        sessions: folder_bytes(&data_dir.join("sessions")),
        snapshots: folder_bytes(&data_dir.join("snapshots")),
        images: folder_bytes(&data_dir.join("images")),
        log: file_bytes(log_path),
    }
}

/// The real paths: the data folder `~/.local/share/dsh-rs` and the window
/// log `~/.local/state/dsh-app/serve.log` — the folders the engine
/// ([`super::client`]'s log, the session writer) already uses. `None`
/// without HOME.
pub fn real_paths() -> Option<(PathBuf, PathBuf)> {
    let home = std::env::var_os("HOME")?;
    let home = Path::new(&home);
    Some((
        home.join(".local/share/dsh-rs"),
        home.join(".local/state/dsh-app/serve.log"),
    ))
}

/// The bytes of a folder, walking it without following links: a
/// symlinked folder is not entered and a symlinked file is not counted.
/// `None` when the folder does not exist; an unreadable subfolder is
/// skipped, never a failure.
fn folder_bytes(dir: &Path) -> Option<u64> {
    std::fs::metadata(dir).ok()?;
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            // `file_type` reads the entry itself (lstat), so a link is
            // neither a directory to enter nor a file to count.
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file() {
                if let Ok(meta) = entry.metadata() {
                    total += meta.len();
                }
            }
        }
    }
    Some(total)
}

/// The bytes of one file; `None` when it does not exist.
fn file_bytes(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|meta| meta.len())
}

/// Bytes to a readable size: "340 KB", "149 MB", "1.2 GB"; the plain
/// count with "B" under 1000. The largest unit the number fits, one
/// decimal under ten and whole from ten on ("1 MB", "1.2 GB", "340 KB").
/// `None` is the dash "—".
pub fn format_bytes(bytes: Option<u64>) -> String {
    let Some(bytes) = bytes else {
        return "—".to_string();
    };
    if bytes < 1_000 {
        return format!("{bytes} B");
    }
    let (divisor, unit) = if bytes < 1_000_000 {
        (1_000u64, "KB")
    } else if bytes < 1_000_000_000 {
        (1_000_000, "MB")
    } else if bytes < 1_000_000_000_000 {
        (1_000_000_000, "GB")
    } else {
        (1_000_000_000_000, "TB")
    };
    let tenths = (bytes.saturating_mul(10) + divisor / 2) / divisor;
    if tenths >= 100 || tenths % 10 == 0 {
        format!("{} {unit}", tenths / 10)
    } else {
        format!("{}.{} {unit}", tenths / 10, tenths % 10)
    }
}

/// The Engine row's value. `started` is when the running engine started
/// and `built` the engine file's modification time. When the file is
/// newer than the running engine, the text is the restart reminder and
/// the flag is true — the row draws it amber. Otherwise the two local
/// times: "running since 19:03 · built 19:01".
pub fn engine_line(started: SystemTime, built: SystemTime) -> (String, bool) {
    if built > started {
        return (
            "A newer engine is built. Restart Rustia to use it.".to_string(),
            true,
        );
    }
    (
        format!(
            "running since {} · built {}",
            local_hhmm(started),
            local_hhmm(built)
        ),
        false,
    )
}

/// An instant as the local `HH:MM`, with the machine's UTC offset — the
/// same read [`super::clock`] uses for the sidebar's row clocks.
fn local_hhmm(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let local = secs + super::clock::local_utc_offset_secs();
    let hour = local.div_euclid(3_600).rem_euclid(24);
    let minute = local.div_euclid(60).rem_euclid(60);
    format!("{hour:02}:{minute:02}")
}

// ---------------------------------------------------------------------------
// The settings panel (settings.rs, as the task requires)
// ---------------------------------------------------------------------------

/// What a choice click does. Each variant carries the value it applies, so
/// the panel's click closures stay `Copy` and `'static`.
#[derive(Debug, Clone, Copy)]
pub enum SettingAction {
    /// Set the new-session effort.
    Effort(&'static str),
    /// Set the new-session permission.
    AutoApprove(bool),
    /// Go back to the last folder used.
    FolderLast,
    /// Open the folder picker and pin the chosen folder.
    FolderPick,
    /// Set the conversation text size.
    TextSize(u32),
    /// Set the reading width.
    ReadingWidth(f32),
    /// Set the wallpaper darkness.
    Wallpaper(&'static str),
    /// Set one of the flag rows: the Agent and Notifications switches.
    Flag(Flag, bool),
    /// The custom reading-width button: it only shows the dragged width,
    /// a click does nothing.
    None,
}

/// The flag rows of the Agent and Notifications sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flag {
    /// Working memory: the map of what the agent read.
    Notebook,
    /// Old long thoughts: shortened when the context fills up.
    KeepThinking,
    /// Old applied edits: folded into one note when the context fills up.
    FoldEdits,
    /// A task that changed code is reviewed by itself when it ends well.
    AutoReview,
    /// A task ended.
    NotifyFinished,
    /// A command waits for the answer.
    NotifyPermission,
    /// Errors, limits, or the engine stopped.
    NotifyProblems,
}

impl Flag {
    /// The flag's name in the element id: `settings-{flag}-{value}`.
    fn slug(self) -> &'static str {
        match self {
            Flag::Notebook => "notebook",
            Flag::KeepThinking => "keep-thinking",
            Flag::FoldEdits => "fold-edits",
            Flag::AutoReview => "auto-review",
            Flag::NotifyFinished => "notify-finished",
            Flag::NotifyPermission => "notify-permission",
            Flag::NotifyProblems => "notify-problems",
        }
    }
}

/// The panel over the chat column: the sidebar and the title bar stay
/// visible. Centred, at most 860 px wide, 32 px of margin around it; the
/// card's list of options scrolls when the window is short, under its fixed
/// title row. The overlay is a `#02060A` wash at
/// alpha 0.6 that takes the mouse away from what is behind it, and a click
/// outside the card closes Settings, the way the ✕ does. The overlay and
/// the card register for UI observation, the way the sidebar rows do, so
/// the layout tests click them by id.
pub fn panel(
    view: &ChatView,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> gpui::AnyElement {
    div()
        .id("settings-overlay")
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .flex_col()
        .justify_center()
        .items_center()
        .p(px(32.))
        .overflow_y_scroll()
        .bg(Hsla::from(rgb(0x02060A)).alpha(0.6))
        .occlude()
        .on_click({
            let weak = weak.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |view, cx| {
                        view.settings_open = false;
                        cx.notify();
                    });
                }
            }
        })
        .child(card(view, weak, probe))
        .test_support()
        .into_any_element()
}

/// The card: radius 16, opaque `#02060A`, a 1 px `#124752` border,
/// a `#22E4F2` alpha `0x2E` shadow with 14 px blur. The title row stays
/// fixed at the top of the card; only the list of options scrolls under
/// it, in one div that fills the rest of the card.
fn card(
    view: &ChatView,
    weak: &WeakEntity<ChatView>,
    probe: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
) -> gpui::AnyElement {
    let fill = Hsla::from(rgb(0x02060A));
    let glow = theme::nn_start_card_focus_glow();
    // Settings task part 3: the Storage and Engine values. The sizes come
    // from the background read the panel's opening started ("…" until it
    // answers); the engine line from the start `main` recorded and the
    // engine file's time the read brought back.
    let paths = real_paths();
    let storage_size = |get: fn(&StorageInfo) -> Option<u64>| -> String {
        match &view.settings_storage {
            Some(storage) => format_bytes(get(storage)),
            None => "…".to_string(),
        }
    };
    // The context figures from the session on screen's last
    // `context/parts`; without one, the window alone.
    let context_value = view
        .active
        .as_deref()
        .and_then(|id| view.sessions.get(id))
        .and_then(|chat| chat.state.context_parts)
        .map(|parts| {
            format!(
                "{}, compacts at {}",
                state::short_number(parts.window),
                state::short_number(parts.compact_at)
            )
        })
        .unwrap_or_else(|| state::short_number(CONTEXT_WINDOW));
    let engine_value = match (
        view.settings_storage.is_some(),
        view.engine_started.as_ref(),
        view.settings_engine_built.as_ref(),
    ) {
        (true, Some(started), Some(built)) => engine_line(*started, *built),
        (true, Some(started), None) => (format!("running since {}", local_hhmm(*started)), false),
        _ => ("…".to_string(), false),
    };
    // Settings fix (Juan 2026-12-30): only the list of options scrolls, in
    // one div under the fixed title row; the header never scrolls.
    let mut list = div()
        .id("settings-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .child(
            section_header("New sessions").on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("settings-first-section".into(), bounds);
                }
            }),
        )
        .child(row(
            weak,
            "Effort",
            "How much the model reasons before it acts.",
            effort_choices(weak, view),
        ))
        .child(row(
            weak,
            "Permission",
            "Auto approves the commands of a task by itself.",
            permission_choices(weak, view),
        ));
    // The folder row plus the pinned path under it when "Always this one".
    let folder_row = row(
        weak,
        "Folder",
        "Where a new session starts.",
        folder_choices(weak, view),
    );
    list = match view.settings.folder.as_deref().filter(|p| !p.is_empty()) {
        Some(path) => list.child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .child(folder_row)
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(theme::nn_dim_ink())
                        .pt(px(4.))
                        .whitespace_nowrap()
                        .child(path.to_string()),
                ),
        ),
        None => list.child(folder_row),
    };
    let list = list
        .child(section_header("Look"))
        .child(row(
            weak,
            "Text size",
            "The text of the conversation.",
            text_size_choices(weak, view),
        ))
        .child(row(
            weak,
            "Reading width",
            "How wide the text runs.",
            reading_width_choices(weak, view),
        ))
        .child(row(
            weak,
            "Wallpaper",
            "How dark the image is behind the window.",
            wallpaper_choices(weak, view),
        ))
        .child(section_header("Agent"))
        .child(row(
            weak,
            "Working memory",
            "Keeps a map of what it read, for after it forgets.",
            flag_choices(
                weak,
                Flag::Notebook,
                view.settings.notebook,
                [("On", true), ("Off", false)],
            ),
        ))
        .child(row(
            weak,
            "Old long thoughts",
            "Shortens them when the context fills up.",
            flag_choices(
                weak,
                Flag::KeepThinking,
                view.settings.keep_thinking,
                [("Shorten", false), ("Keep", true)],
            ),
        ))
        .child(row(
            weak,
            "Old applied edits",
            "Frees context in long sessions. The files are not touched.",
            flag_choices(
                weak,
                Flag::FoldEdits,
                view.settings.fold_edits,
                fold_edits_labels(),
            ),
        ))
        .child(
            div()
                .text_size(px(13.))
                .text_color(theme::nn_dim_ink())
                .pt(px(4.))
                .whitespace_nowrap()
                .child("Applies the next time Rustia starts."),
        )
        .child(row(
            weak,
            "Review when a task ends",
            "A new session reviews the code changes by itself. The model is busy while it does.",
            flag_choices(
                weak,
                Flag::AutoReview,
                view.settings.auto_review,
                [("On", true), ("Off", false)],
            ),
        ))
        .child(section_header("Notifications"))
        .child(row(
            weak,
            "Finished",
            "When a task ends.",
            flag_choices(
                weak,
                Flag::NotifyFinished,
                view.settings.notify_finished,
                [("On", true), ("Off", false)],
            ),
        ))
        .child(row(
            weak,
            "Permission",
            "When a command waits for your answer.",
            flag_choices(
                weak,
                Flag::NotifyPermission,
                view.settings.notify_permission,
                [("On", true), ("Off", false)],
            ),
        ))
        .child(row(
            weak,
            "Problems",
            "Errors, limits, or the engine stopped.",
            flag_choices(
                weak,
                Flag::NotifyProblems,
                view.settings.notify_problems,
                [("On", true), ("Off", false)],
            ),
        ))
        // Settings task part 3: the Storage section — the sizes the
        // background read brought back, each with a button that opens the
        // folder or the file outside the window. Nothing here changes a
        // file.
        .child(section_header("Storage"))
        .child(storage_row(
            weak,
            "Conversations",
            "Every session, with its full log.",
            storage_size(|s| s.sessions),
            "settings-open-sessions",
            "Open folder",
            paths.as_ref().map(|(data, _)| data.join("sessions")),
        ))
        .child(storage_row(
            weak,
            "Snapshots",
            "Git copies of the files, to go back in time.",
            storage_size(|s| s.snapshots),
            "settings-open-snapshots",
            "Open folder",
            paths.as_ref().map(|(data, _)| data.join("snapshots")),
        ))
        .child(storage_row(
            weak,
            "Images",
            "What you attached to a message.",
            storage_size(|s| s.images),
            "settings-open-images",
            "Open folder",
            paths.as_ref().map(|(data, _)| data.join("images")),
        ))
        .child(storage_row(
            weak,
            "Window log",
            "What the engine and the window wrote.",
            storage_size(|s| s.log),
            "settings-open-log",
            "Open file",
            paths.as_ref().map(|(_, log)| log.clone()),
        ))
        // Settings task part 3: the Engine section — the model the start
        // named, the context the session on screen fills, and the engine
        // this window started (amber when a newer engine file waits for
        // the next start).
        .child(section_header("Engine"))
        .child(engine_row(
            weak,
            "Model",
            "settings-engine-model",
            MODEL.to_string(),
            false,
        ))
        .child(engine_row(
            weak,
            "Context",
            "settings-engine-context",
            context_value,
            false,
        ))
        .child(engine_row(
            weak,
            "Engine",
            "settings-engine-value",
            engine_value.0,
            engine_value.1,
        ))
        .test_support();
    div()
        .id("settings-panel")
        .max_w(px(860.))
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        // Capped to the chat column's height: the title row stays fixed at
        // the top and only the list below it scrolls inside the card.
        .max_h_full()
        .rounded(px(16.))
        .bg(fill)
        .border_1()
        .border_color(theme::nn_start_card_border())
        .shadow(vec![BoxShadow::new(px(0.), px(0.), glow).blur_radius(px(14.))])
        .p(px(24.))
        .on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("settings-panel".into(), bounds);
            }
        })
        // The fixed header: the card's opaque fill, so the scrolled list
        // cannot show through it.
        .child(
            title_row(weak)
                .bg(fill)
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("settings-title".into(), bounds);
                    }
                }),
        )
        .child(list)
        // A click inside the card stops here: it must not reach the
        // overlay's close handler.
        .on_click(|_: &ClickEvent, _: &mut Window, cx: &mut App| {
            cx.stop_propagation();
        })
        .test_support()
        .into_any_element()
}

/// The title row: "Settings" at 28 px bold and a close button at the right.
fn title_row(weak: &WeakEntity<ChatView>) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .pb(px(12.))
        .child(
            div()
                .text_size(px(28.))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::nn_ink())
                .child("Settings"),
        )
        .child(
            div()
                .id("settings-close")
                .cursor_pointer()
                .rounded(px(8.))
                .px(px(10.))
                .py(px(6.))
                .text_size(px(16.))
                .text_color(theme::nn_dim_ink())
                .on_click({
                    let weak = weak.clone();
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak.upgrade() {
                            view.update(cx, |view, cx| {
                                view.settings_open = false;
                                cx.notify();
                            });
                        }
                    }
                })
                .child("✕"),
        )
}

/// A section heading: 20 px bold in `nn_cyan`.
fn section_header(title: &'static str) -> Div {
    div()
        .text_size(px(20.))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::nn_cyan())
        .pt(px(12.))
        .pb(px(6.))
        .child(title)
}

/// One setting row: the name (17 px bold) and the explanation (15 px
/// `nn_dim_ink`) at the left, the choices at the right. The choices are
/// any elements — the reading-width row hands over observed buttons, the
/// rest plain `Stateful<Div>`s.
fn row(
    _weak: &WeakEntity<ChatView>,
    name: &'static str,
    explanation: &'static str,
    choices: impl IntoIterator<Item = impl IntoElement>,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .py(px(8.))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(17.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::nn_ink())
                        .child(name),
                )
                .child(
                    div()
                        .text_size(px(15.))
                        .text_color(theme::nn_dim_ink())
                        .child(explanation),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .flex_shrink_0()
                .children(choices),
        )
}

/// One choice button: radius 8, `#02060A` fill, `#124752` border and
/// `nn_dim_ink` text; the chosen one takes `accent` for border and text and
/// `accent` at alpha `0x14` for the fill. A click applies the action and
/// saves the file at once.
fn choice(
    weak: &WeakEntity<ChatView>,
    id: String,
    label: &str,
    chosen: bool,
    accent: Hsla,
    action: SettingAction,
) -> gpui::Stateful<Div> {
    let (border, text, bg) = if chosen {
        (
            accent,
            accent,
            accent.alpha(0x14 as f32 / 255.),
        )
    } else {
        (
            theme::nn_start_card_border(),
            theme::nn_dim_ink(),
            Hsla::from(rgb(0x02060A)),
        )
    };
    div()
        .id(id)
        .cursor_pointer()
        .rounded(px(8.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .px(px(12.))
        .py(px(6.))
        .text_size(px(14.))
        .text_color(text)
        .whitespace_nowrap()
        .on_click({
            let weak = weak.clone();
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                if let Some(view) = weak.upgrade() {
                    view.update(cx, |view, cx| match action {
                        SettingAction::Effort(effort) => view.settings_set_effort(effort, cx),
                        SettingAction::AutoApprove(auto) => {
                            view.settings_set_auto_approve(auto, cx)
                        }
                        SettingAction::FolderLast => view.settings_set_folder_last(cx),
                        SettingAction::FolderPick => view.settings_pick_folder(cx),
                        SettingAction::TextSize(size) => view.settings_set_text_size(size, cx),
                        SettingAction::ReadingWidth(width) => {
                            view.settings_set_reading_width(width, cx)
                        }
                        SettingAction::Wallpaper(wallpaper) => {
                            view.settings_set_wallpaper(wallpaper, cx)
                        }
                        SettingAction::Flag(flag, value) => {
                            view.settings_set_flag(flag, value, cx)
                        }
                        SettingAction::None => {}
                    });
                }
            }
        })
        .child(label.to_string())
}

/// One Storage row: the name and explanation at the left, the size in
/// `nn_ink` and the open button at the right. The size is the formatted
/// bytes ("…" while the read is in flight, "—" for a missing folder);
/// `path` `None` (no HOME) drops the button.
fn storage_row(
    weak: &WeakEntity<ChatView>,
    name: &'static str,
    explanation: &'static str,
    size: String,
    id: &'static str,
    label: &'static str,
    path: Option<PathBuf>,
) -> Div {
    let mut choices: Vec<gpui::Stateful<Div>> = vec![div()
        .id(format!("{id}-size"))
        .text_size(px(15.))
        .text_color(theme::nn_ink())
        .whitespace_nowrap()
        .child(size)];
    if let Some(path) = path {
        choices.push(open_button(id, label, path));
    }
    row(weak, name, explanation, choices)
}

/// The Storage rows' open button: the `choice` style without a chosen
/// state — `#02060A` fill, `#124752` border, `nn_dim_ink` text. The click
/// runs `xdg-open` on the path in a fresh thread and does not wait for
/// it: a missing path or opener does nothing and never fails the window.
fn open_button(id: &'static str, label: &'static str, path: PathBuf) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .cursor_pointer()
        .rounded(px(8.))
        .border_1()
        .border_color(theme::nn_start_card_border())
        .bg(Hsla::from(rgb(0x02060A)))
        .px(px(12.))
        .py(px(6.))
        .text_size(px(14.))
        .text_color(theme::nn_dim_ink())
        .whitespace_nowrap()
        .on_click(move |_: &ClickEvent, _: &mut Window, _: &mut App| {
            let path = path.clone();
            std::thread::spawn(move || {
                let _ = std::process::Command::new("xdg-open").arg(&path).status();
            });
        })
        .child(label)
}

/// One Engine row: the name at the left — no explanation, the value
/// carries it — and the value at the right in 15 px `nn_ink`, or
/// `nn_amber` when `amber`: the newer-engine line.
fn engine_row(
    weak: &WeakEntity<ChatView>,
    name: &'static str,
    value_id: &'static str,
    value: String,
    amber: bool,
) -> Div {
    row(
        weak,
        name,
        "",
        vec![div()
            .id(value_id)
            .text_size(px(15.))
            .text_color(if amber {
                theme::nn_amber()
            } else {
                theme::nn_ink()
            })
            .whitespace_nowrap()
            .child(value)],
    )
}

/// The effort choices: Low, High, xHigh. The chosen one wears the effort's
/// own colour.
fn effort_choices(weak: &WeakEntity<ChatView>, view: &ChatView) -> Vec<gpui::Stateful<Div>> {
    super::EFFORT_CHOICES
        .iter()
        .map(|(label, value)| {
            let chosen = view.settings.effort == *value;
            let accent = theme::nn_effort_color(value);
            choice(
                weak,
                format!("settings-effort-{value}"),
                label,
                chosen,
                accent,
                SettingAction::Effort(if *value == "low" {
                    "low"
                } else if *value == "high" {
                    "high"
                } else {
                    "xhigh"
                }),
            )
        })
        .collect()
}

/// The permission choices: Ask, Auto.
fn permission_choices(weak: &WeakEntity<ChatView>, view: &ChatView) -> Vec<gpui::Stateful<Div>> {
    [("Ask", false), ("Auto", true)]
        .iter()
        .map(|(label, auto)| {
            choice(
                weak,
                format!("settings-permission-{auto}"),
                label,
                view.settings.auto_approve == *auto,
                theme::nn_cyan(),
                SettingAction::AutoApprove(*auto),
            )
        })
        .collect()
}

/// The folder choices: Last used, Always this one (the second opens the
/// picker).
fn folder_choices(weak: &WeakEntity<ChatView>, view: &ChatView) -> Vec<gpui::Stateful<Div>> {
    let last = view.settings.folder.is_none();
    vec![
        choice(
            weak,
            "settings-folder-last".into(),
            "Last used",
            last,
            theme::nn_cyan(),
            SettingAction::FolderLast,
        ),
        choice(
            weak,
            "settings-folder-pick".into(),
            "Always this one",
            !last,
            theme::nn_cyan(),
            SettingAction::FolderPick,
        ),
    ]
}

/// The text size choices: 15, 16, 17, 18, 20.
fn text_size_choices(weak: &WeakEntity<ChatView>, view: &ChatView) -> Vec<gpui::Stateful<Div>> {
    [15u32, 16, 17, 18, 20]
        .iter()
        .map(|size| {
            choice(
                weak,
                format!("settings-text-size-{size}"),
                &size.to_string(),
                view.settings.text_size == *size,
                theme::nn_cyan(),
                SettingAction::TextSize(*size),
            )
        })
        .collect()
}

/// The reading width choices: Narrow 760, Medium 960, Wide 1200. No
/// preference means the default, so Narrow shows as chosen. A dragged
/// width matches none of the three: a fourth "Custom <rounded>" button
/// takes the choice, lit, and a click on it does nothing. The buttons
/// come back as `AnyElement` so the custom one can carry the observation
/// node the layout test finds by id (transparent in production).
fn reading_width_choices(
    weak: &WeakEntity<ChatView>,
    view: &ChatView,
) -> Vec<gpui::AnyElement> {
    let offered = [760.0f32, 960.0, 1200.0];
    let mut choices: Vec<gpui::AnyElement> = [
        ("Narrow", 760.0f32),
        ("Medium", 960.0),
        ("Wide", 1200.0),
    ]
    .iter()
    .map(|(label, width)| {
        choice(
            weak,
            format!("settings-reading-width-{width}"),
            label,
            view.reading_width_pref.is_none_or(|pref| pref == *width),
            theme::nn_cyan(),
            SettingAction::ReadingWidth(*width),
        )
        .into_any_element()
    })
    .collect();
    if let Some(pref) = view.reading_width_pref {
        if !offered.contains(&pref) {
            choices.push(
                choice(
                    weak,
                    "settings-reading-width-custom".into(),
                    &format!("Custom {}", pref.round() as u32),
                    true,
                    theme::nn_cyan(),
                    SettingAction::None,
                )
                .test_support()
                .into_any_element(),
            );
        }
    }
    choices
}

/// The "Old applied edits" row's two labels, each tied to the value its
/// button sets: "Keep" leaves the edits as they are (the flag off),
/// "Fold into a note" folds them (the flag on). The 2026-12-26 fix had
/// them the wrong way round — "Keep" set the flag to true.
fn fold_edits_labels() -> [(&'static str, bool); 2] {
    [("Keep", false), ("Fold into a note", true)]
}

/// The two buttons of a flag row: `value` says which is chosen, the labels
/// come with the value each button sets. The ids are
/// `settings-{flag}-{value}`.
fn flag_choices(
    weak: &WeakEntity<ChatView>,
    flag: Flag,
    value: bool,
    labels: [(&'static str, bool); 2],
) -> Vec<gpui::Stateful<Div>> {
    labels
        .iter()
        .map(|(label, on)| {
            choice(
                weak,
                format!("settings-{}-{}", flag.slug(), if *on { "true" } else { "false" }),
                label,
                value == *on,
                theme::nn_cyan(),
                SettingAction::Flag(flag, *on),
            )
        })
        .collect()
}

/// The wallpaper choices: Soft, Medium, Dark.
fn wallpaper_choices(weak: &WeakEntity<ChatView>, view: &ChatView) -> Vec<gpui::Stateful<Div>> {
    [("Soft", "soft"), ("Medium", "medium"), ("Dark", "dark")]
        .iter()
        .map(|(label, value)| {
            choice(
                weak,
                format!("settings-wallpaper-{value}"),
                label,
                view.settings.wallpaper == *value,
                theme::nn_cyan(),
                SettingAction::Wallpaper(if *value == "soft" {
                    "soft"
                } else if *value == "medium" {
                    "medium"
                } else {
                    "dark"
                }),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        engine_args, engine_line, fold_edits_labels, format_bytes, storage_info, wants, Settings,
        load_in, save_in,
    };

    use crate::notify::NotifyEvent;

    /// A temp folder that removes itself when the test ends, even on
    /// failure.
    struct TempFolder(std::path::PathBuf);

    impl TempFolder {
        fn new(path: std::path::PathBuf) -> Self {
            TempFolder(path)
        }
    }

    impl Drop for TempFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl std::ops::Deref for TempFolder {
        type Target = std::path::PathBuf;
        fn deref(&self) -> &std::path::PathBuf {
            &self.0
        }
    }

    impl AsRef<std::path::Path> for TempFolder {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl AsRef<std::ffi::OsStr> for TempFolder {
        fn as_ref(&self) -> &std::ffi::OsStr {
            self.0.as_os_str()
        }
    }

    /// A fresh temporary directory for one test: the name carries the
    /// nanoseconds of the clock, so a folder left by an old run never
    /// collides.
    fn temp_dir(tag: &str) -> TempFolder {
        let dir = std::env::temp_dir().join(format!(
            "dsh-app-settings-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempFolder::new(dir)
    }

    /// The settings file round-trips — a saved settings reads back exactly
    /// and the temporary file is renamed away — and a bad value falls back
    /// to the default for its field only, the rest of the file still reading.
    #[test]
    fn the_settings_file_round_trips_and_bad_values_fall_back_per_field() {
        // A saved settings file reads back exactly.
        let dir = temp_dir("roundtrip");
        let settings = Settings {
            effort: "low".to_string(),
            auto_approve: true,
            folder: Some("/tmp/some folder".to_string()),
            text_size: 20,
            wallpaper: "dark".to_string(),
            notebook: false,
            keep_thinking: true,
            fold_edits: true,
            auto_review: true,
            notify_finished: false,
            notify_permission: false,
            notify_problems: false,
        };
        save_in(&dir, &settings).unwrap();
        assert_eq!(load_in(&dir), settings);
        assert!(dir.join("settings.json").is_file());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "the temporary file must be renamed away");
        std::fs::remove_dir_all(&dir).unwrap();

        // A bad value falls back to the default for its field only: the rest
        // of the file still reads.
        let dir = temp_dir("bad");
        std::fs::write(
            dir.join("settings.json"),
            r#"{"effort": "extreme", "autoApprove": true, "textSize": 19, "wallpaper": "neon", "notebook": "yes", "keepThinking": 1, "foldEdits": 1, "autoReview": "yes"}"#,
        )
        .unwrap();
        let settings = load_in(&dir);
        assert_eq!(
            settings.effort,
            crate::DEFAULT_NEW_SESSION_EFFORT,
            "an unknown effort is the default"
        );
        assert!(settings.auto_approve, "a good value still reads");
        assert_eq!(settings.text_size, 17, "19 is not on the row");
        assert_eq!(settings.wallpaper, "medium", "neon is not on the row");
        assert!(settings.notebook, "a wrong value is its own default");
        assert!(!settings.keep_thinking, "a wrong value is its own default");
        assert!(settings.fold_edits, "a wrong value is its own default");
        assert!(!settings.auto_review, "a wrong value is its own default");
        std::fs::remove_dir_all(&dir).unwrap();

        // An old file without the part 2 fields loads with their defaults.
        let dir = temp_dir("old");
        std::fs::write(
            dir.join("settings.json"),
            r#"{"effort": "high", "autoApprove": false, "textSize": 17, "wallpaper": "medium"}"#,
        )
        .unwrap();
        let settings = load_in(&dir);
        assert!(settings.notebook, "the notebook defaults to on");
        assert!(!settings.keep_thinking, "the thoughts default to kept");
        assert!(settings.fold_edits, "the fold defaults to on");
        assert!(settings.notify_finished, "finished defaults to on");
        assert!(settings.notify_permission, "permission defaults to on");
        assert!(settings.notify_problems, "problems default to on");
        assert!(!settings.auto_review, "auto review defaults to off");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Settings task part 2: the engine arguments — nothing with the
    /// defaults, both flags when the agent rows change.
    #[test]
    fn engine_args_carry_only_the_changed_agent_flags() {
        assert!(engine_args(&Settings::default()).is_empty());
        let settings = Settings {
            notebook: false,
            keep_thinking: true,
            ..Settings::default()
        };
        assert_eq!(
            engine_args(&settings),
            vec!["--no-notebook", "--keep-thinking"]
        );
    }

    /// The fold of applied edits (2026-12-26, on by default after the live
    /// trial passed): the switch defaults to on and on it carries no flag,
    /// a saved false stays false across a save and a load, and off it the
    /// engine args carry exactly `--no-fold-edits`.
    #[test]
    fn fold_edits_defaults_on_round_trips_and_carries_no_flag_when_off_only() {
        assert!(Settings::default().fold_edits, "the fold defaults to on");
        assert!(
            engine_args(&Settings::default()).is_empty(),
            "on carries no flag"
        );
        let dir = temp_dir("fold-edits");
        let off = Settings {
            fold_edits: false,
            ..Settings::default()
        };
        save_in(&dir, &off).unwrap();
        assert_eq!(load_in(&dir), off, "a saved false stays false");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(engine_args(&off), vec!["--no-fold-edits"]);
    }

    /// The 2026-12-26 fix: the "Old applied edits" row's labels carry the
    /// right values. "Keep" must set the flag to false and "Fold into a
    /// note" to true — the old order had them the wrong way round, so this
    /// test fails with it.
    #[test]
    fn the_fold_edits_labels_carry_the_right_values() {
        let labels = fold_edits_labels();
        let keep = labels
            .iter()
            .find(|(label, _)| *label == "Keep")
            .expect("the Keep label");
        let fold = labels
            .iter()
            .find(|(label, _)| *label == "Fold into a note")
            .expect("the Fold into a note label");
        assert!(!keep.1, "\"Keep\" must set fold_edits to false");
        assert!(fold.1, "\"Fold into a note\" must set fold_edits to true");
        assert_eq!(labels.len(), 2, "the row has exactly two labels");
    }

    /// Settings task part 2: each notification switch silences its own kind
    /// only; the two switchless kinds always go on.
    #[test]
    fn wants_follows_the_notification_switches() {
        let finished = NotifyEvent::TurnFinished {
            title: "t".to_string(),
            elapsed: None,
        };
        let approval = NotifyEvent::ApprovalNeeded {
            command: "ls".to_string(),
        };
        let limit = NotifyEvent::TurnEndedByLimit;
        let error = NotifyEvent::TurnEndedByError;
        let died = NotifyEvent::EngineDied;

        let settings = Settings::default();
        assert!(wants(&settings, &finished));
        assert!(wants(&settings, &approval));
        assert!(wants(&settings, &limit));
        assert!(wants(&settings, &error));
        assert!(wants(&settings, &died));
        assert!(wants(&settings, &NotifyEvent::TurnStopped));
        assert!(wants(&settings, &NotifyEvent::AutoContinue));

        let settings = Settings {
            notify_finished: false,
            ..Settings::default()
        };
        assert!(!wants(&settings, &finished));
        assert!(wants(&settings, &approval));

        let settings = Settings {
            notify_permission: false,
            ..Settings::default()
        };
        assert!(!wants(&settings, &approval));
        assert!(wants(&settings, &finished));

        let settings = Settings {
            notify_problems: false,
            ..Settings::default()
        };
        assert!(!wants(&settings, &limit));
        assert!(!wants(&settings, &error));
        assert!(!wants(&settings, &died));
        assert!(wants(&settings, &finished));
    }

    /// Settings task part 3: the sizes walk the folders — the nested file
    /// counts too — and a missing folder is `None`, the row's dash. Two
    /// files in one folder, two folders missing, the log file counted.
    #[test]
    fn storage_sizes_walk_the_folders_and_miss_the_absent() {
        let dir = temp_dir("storage");
        std::fs::create_dir_all(dir.join("sessions/nested")).unwrap();
        std::fs::write(dir.join("sessions/one.log"), vec![0u8; 1000]).unwrap();
        std::fs::write(dir.join("sessions/nested/two.log"), vec![0u8; 250]).unwrap();
        let log = dir.join("serve.log");
        std::fs::write(&log, vec![0u8; 7]).unwrap();

        let info = storage_info(&dir, &log);
        assert_eq!(info.sessions, Some(1250), "both files count, nested too");
        assert_eq!(info.snapshots, None, "the missing folder is None");
        assert_eq!(info.images, None, "the missing folder is None");
        assert_eq!(info.log, Some(7));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Settings task part 3: the byte text — the plain count under 1000,
    /// whole from ten and one decimal under ten ("1 MB", "1.2 GB"), the
    /// dash for a missing value.
    #[test]
    fn format_bytes_reads_like_the_rows_show() {
        assert_eq!(format_bytes(None), "—");
        assert_eq!(format_bytes(Some(0)), "0 B");
        assert_eq!(format_bytes(Some(999)), "999 B");
        assert_eq!(format_bytes(Some(1_000)), "1 KB");
        assert_eq!(format_bytes(Some(340_000)), "340 KB");
        assert_eq!(format_bytes(Some(1_012_206)), "1 MB");
        assert_eq!(format_bytes(Some(149_000_000)), "149 MB");
        assert_eq!(format_bytes(Some(1_234_567_890)), "1.2 GB");
    }

    /// Settings task part 3: the engine line — the built time newer than
    /// the start is the amber restart reminder; older, the two local
    /// times on one line.
    #[test]
    fn engine_line_flags_a_newer_engine_file() {
        let started = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let older = started - std::time::Duration::from_secs(120);
        let (text, newer) = engine_line(started, older);
        assert!(!newer, "an older file is no reminder");
        assert!(text.starts_with("running since "), "{text}");
        assert!(text.contains(" · built "), "{text}");
        let newer_time = started + std::time::Duration::from_secs(120);
        let (text, newer) = engine_line(started, newer_time);
        assert!(newer, "a newer file waits for the restart");
        assert_eq!(text, "A newer engine is built. Restart Rustia to use it.");
    }
}