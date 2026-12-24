//! dsh-app: a thin GPUI chat client for `dsh-rs serve` (piece 10 step 2).
//!
//! One window: a virtualized transcript (markdown with code highlighting,
//! collapsed reasoning rows, tool-call lines), a streaming input box, and a
//! Send/Stop button. The server is a subprocess speaking NDJSON JSON-RPC on
//! stdio (see `client.rs`); events are folded into items by `state.rs`.

// The kit re-exports gpui under its own name; examples alias it so the
// component docs' `use gpui::...` paths keep working.
extern crate gpui_kit as gpui;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::base::ElementExt as _;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_kit::assets::Assets;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::input::{
    Enter as InputEnter, Escape as InputEscape, IndentInline, Input, InputEvent, InputState,
    MoveDown, MoveUp, Textarea, TextareaState,
};
use gpui_kit::component::menu::{
    ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem,
};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::text::{TextView, TextViewState, TextViewStyle};
use gpui_kit::component::{ActiveTheme, IconName, Theme, ThemeMode, TitleBar};
use serde_json::{json, Value};
use uuid::Uuid;

mod client;
mod last_folder;
mod layout;
mod notify;
mod state;
mod theme;
// ASK task (Juan 2026-12-23): the question/option block split.
mod ask;
mod cli;
mod clock;
mod commands;
mod mentions;
mod popup;
mod widths;
mod sending;
mod server_events;
mod transcript;
mod composer;
mod eta;
// Images task (Juan 2026-12-23): thumbnails for the pasted image markers.
mod images;
mod sidebar;
mod session_actions;
mod strip;
// Title status task (Juan 2026-12-23): the title-bar git and GPU reads.
mod title_status;
// Settings task part 1 (Juan 2026-12-24): the new-session defaults, the look
// preferences, and the settings panel over the chat column.
mod settings;
// Dock-polish task STEP 3: the row tooltip's card and data.
use sidebar::{RowTooltip, row_tooltip_card};
#[cfg(test)]
mod layout_test;

use client::{next_batch, Client, ClientOpts, ServerMsg};
use notify::NotifyEvent;
use state::{
    agent_step_runs, defer_sentence, parse_turn_changes, step_count, strip_step_prefix,
    todo_shown_status, AppMsg, ApprovalChoice, ApprovalStatus, ChatState, Changes, DeltaEffect,
    Item, ItemKind, Status, StepRun, TodoStatus,
};
use cli::{parse_args, resolve_server, send_test_notification};
use clock::{
    civil_from_days, clock_label, elapsed_label, idle_worked_label, local_day_number,
    local_utc_offset_secs, worked_label,
};
use commands::{classify_send, repo_warning, SendKind};
use widths::{WidthDrag, WidthHandle};
use transcript::{first_line_preview, row_gap, RowMark};

actions!(chat, [Stop, FocusSessionSearch, NewSession, OpenSettings, ToggleSidebar]);

/// Context for app-level key bindings (Escape -> Stop when the input is not
/// focused; the input's own "Input" context handles Escape while focused and
/// propagates it here when there is nothing to dismiss).
const CHAT_CONTEXT: &str = "Chat";

const TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Title status task: how often the title bar re-reads the git state and
/// the graphics cards while the window is active.
const TITLE_STATUS_INTERVAL: Duration = Duration::from_secs(5);

const PROVIDER: &str = "basalt-local";
const MODEL: &str = "qwen4-35b-a3b-nvfp4";
const MAX_TOKENS: u64 = 32768;

/// Piece 10 step 7: the context window the status bar footer measures use
/// against. Tokens show in thousands (`42310 -> 42K`); the use turns
/// `nn_amber` from 80 % up.
const CONTEXT_WINDOW: u64 = 131_072;

/// Piece 10 step 6: the effort a new session starts with when `--effort`
/// was not given. `--effort` overrides it (and the route the server was
/// initialized with); the selector offers the three visible choices.
const DEFAULT_NEW_SESSION_EFFORT: &str = "high";
const EFFORT_CHOICES: [(&str, &str); 3] = [("Low", "low"), ("High", "high"), ("xHigh", "xhigh")];

/// Piece 10 step 7 (queue card): one row's height in pixels — py_1 around
/// the taller of the row's text (text_sm) and the xsmall buttons (h_5).
/// Measured: the layout test that fits six queued messages in a 600x400
/// window reads a row's bounds and pins the card to three of these rows.
const QUEUE_ROW_H: Pixels = px(30.5);

/// The selector's label for an effort value; unknown values show as they
/// are, so a session resumed with an effort outside the three stays legible.
fn effort_label(effort: &str) -> String {
    match effort {
        "off" => "Off".into(),
        "low" => "Low".into(),
        "high" => "High".into(),
        "xhigh" => "xHigh".into(),
        other => other.to_string(),
    }
}

/// Format a token count with thousands separators ("92,300").
fn format_count(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    // A separator goes in front of every group of three digits counted from
    // the right, so the first (left-most) group is `len % 3` digits wide.
    let first = bytes.len() % 3;
    let mut out = String::with_capacity(bytes.len() + bytes.len() / 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && i % 3 == first {
            out.push(',');
        }
        out.push(*b as char);
    }
    out
}

/// How a session entered the view (piece 10 step 4b).
#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionKind {
    /// Created here with "New session": an empty transcript, no resume.
    Created,
    /// Opened from the sidebar: the log's events are folded into the state.
    Loaded,
}

/// One session's chat: its reducer state and everything the transcript needs
/// that is not the state itself. The textarea draft lives here so switching
/// sessions carries each draft with it (piece 10 step 4b).
struct SessionChat {
    state: ChatState,
    kind: SessionKind,
    /// The transcript is ready to show: `Created` immediately, `Loaded` once
    /// the events response has been folded in.
    loaded: bool,
    /// The textarea draft belonging to this session.
    draft: String,
    /// True between sending a prompt (or a resume that will send one) and
    /// the server's `idle` status.
    running: bool,
    /// When the current turn started (for the footer's elapsed seconds).
    started: Option<Instant>,
    /// The in-flight prompt's request id, matched on the response.
    prompt_id: Option<i64>,
    /// Markdown state per assistant-text item, keyed by item index
    /// (items are append-only, so indices stay stable).
    text_states: HashMap<usize, Entity<TextViewState>>,
    /// When each approval card was appended, keyed by item index. The
    /// "Allow once" button ignores clicks within 500 ms of this: a click
    /// landing right as the card appears is a misclick (piece 10 step 3).
    approval_shown_at: HashMap<usize, Instant>,
    /// Piece 11: which file's diff is unfolded inside a file-changes card,
    /// keyed by the card's item index. A card shows at most one file's diff
    /// at a time (clicking another file switches; clicking the open one
    /// closes it). Items are append-only, so indices stay stable.
    open_diff_file: HashMap<usize, usize>,
    /// `Loaded` sessions only: the resume went out and answered OK, so
    /// further prompts go straight out (piece 10 step 4b).
    resumed: bool,
    /// Piece 10 step 6: the folder this session runs in. `None` until the
    /// folder control picks one (a created session) or the sidebar row
    /// supplies it (a loaded session); the first prompt of a created
    /// session carries it and the server records it.
    folder: Option<String>,
    /// Piece 10 step 6: the session's reasoning effort. Every prompt
    /// carries it, so a change applies from the next message on.
    effort: String,
    /// True once the first prompt went out: the folder locks with it,
    /// because the server records the session's folder on its first prompt.
    prompted: bool,
    /// A muted line above the input: the last resume's error, or a log that
    /// would not load. Cleared on the next successful message.
    notice: Option<String>,
    /// "Go back" task: the muted line a forked copy owes the user — set
    /// when the copy is created, moved to [`notice`] when its log opens
    /// (the answer that sets `notice` to `None` takes it instead).
    open_notice: Option<String>,
    /// The 2026-12-21 audit: the wrong-folder warning. Two tasks that said
    /// "Repo: ~/biblioteca" were sent from a session whose folder was
    /// ~/dsh-rs. When the text to send names another repo folder, the first
    /// Send does not send: this holds the muted line shown above the
    /// composer. A second Send with the same text goes through, and editing
    /// the text clears it.
    repo_warning: Option<String>,
    /// Piece 10 step 7: messages typed while the session runs wait here,
    /// in order, until an idle sends them one at a time. The queue lives in
    /// the window (a session's chat), never in the engine.
    queue: Vec<String>,
    /// Design task step 5: the task list lives in the composer card's first
    /// line — "TASK 2/4", its segment bar and the current task. The full list
    /// is collapsed by default and expands on a click; the state is kept per
    /// session, so folding one session does not fold another.
    todo_folded: bool,
    /// Correction 1a, dock-polish task STEP 2: the sidebar list refreshes
    /// at the first `request/header` of every turn, once per turn. At the
    /// first `step/start` the worker has not written the session's user
    /// message to the log yet, so the list answer missed the running
    /// session; `request/header` is logged right after the user messages,
    /// so the answer holds the session while the turn runs. The flag says
    /// the refresh already went out for the current turn; `turn/end`
    /// clears it.
    turn_list_refreshed: bool,
    /// Dock-polish task STEP 2: the last turn refresh's answer lacked the
    /// running session. The next `step/start` asks again — at most
    /// `MAX_TURN_LIST_ASKS` times per turn.
    turn_list_missing: bool,
    /// Dock-polish task STEP 2: the turn refreshes asked so far this turn —
    /// the `request/header` one plus the `step/start` retries.
    turn_list_attempts: u8,
    /// STEP 2/3 of the status strip task, correction 1b: the time-estimate
    /// text the last frame computed while THIS session's turn ran. While the
    /// turn waits for approval the text freezes: the wait is not work, so
    /// the estimate must not drift while nobody answers. The field was one
    /// field for the whole view; the sidebar's running rows read their own
    /// session's estimate, so it lives per session.
    eta_frozen: Option<String>,
    /// The per-session permission selector: "Ask" (false) or "Auto" (true).
    /// With Auto on, a request whose card offers "Allow for this task"
    /// (`canGrantTurn`) is answered with the turn grant by itself. New
    /// sessions never inherit it and it is not saved to disk.
    auto_approve: bool,
}

impl SessionChat {
    fn new(state: ChatState, kind: SessionKind, folder: Option<String>, effort: String) -> Self {
        Self {
            state,
            kind,
            // A created session is ready to show at once; a loaded one waits
            // for its events response.
            loaded: kind == SessionKind::Created,
            draft: String::new(),
            running: false,
            started: None,
            prompt_id: None,
            text_states: HashMap::new(),
            approval_shown_at: HashMap::new(),
            open_diff_file: HashMap::new(),
            resumed: false,
            folder,
            effort,
            prompted: false,
            notice: None,
            open_notice: None,
            repo_warning: None,
            queue: Vec::new(),
            // Design task step 5: the task list starts collapsed; a click in
            // the composer card's first line expands it for this session.
            todo_folded: true,
            // Correction 1a, dock-polish task STEP 2: the list refresh goes
            // out at the first `request/header` of the turn; no turn has run
            // yet.
            turn_list_refreshed: false,
            turn_list_missing: false,
            turn_list_attempts: 0,
            // Correction 1b: no estimate computed yet.
            eta_frozen: None,
            // The permission selector starts on "Ask"; a new session never
            // inherits the previous session's choice.
            auto_approve: false,
        }
    }
}

/// One row of the sidebar: a `session/list` entry plus the live dots
/// (piece 10 step 4b). The sidebar task (step 2) reads the engine's summary
/// fields — `label`, `lastEnd`, `workedMs`, `turns` and the change reports —
/// so a row can say what the session did, not just where it ran.
struct SessionRow {
    id: String,
    /// The one-line label from the engine: what the session did.
    label: String,
    cwd: String,
    /// `updatedAt` in epoch milliseconds, for the clock time.
    updated: u64,
    /// Live: the session's last known status.
    running: bool,
    /// Live: the session has a pending approval card.
    waiting_approval: bool,
    /// The reason kind of the last turn/end (`completed`, `aborted`,
    /// `error`, `max-tokens`, ...), or `"open"` when the last turn has no
    /// end.
    last_end: String,
    /// Sum of the turn durations, in milliseconds.
    worked_ms: u64,
    /// Number of turns in the log.
    turns: u64,
    /// Change reports beside the log: distinct files changed, and the lines
    /// added and removed. `None` when the session has no reports.
    files_changed: Option<u64>,
    added: Option<u64>,
    removed: Option<u64>,
    /// Sessions task STEP 3: `true` when the engine's meta.json archives
    /// the session. Archived rows leave the sidebar list; the bottom
    /// "Archived (n)" toggle brings them back.
    archived: bool,
}

/// What a pending request id is waiting for, so responses and errors route
/// back to the right session (piece 10 step 4b).
enum PendingRequest {
    Prompt { session: String },
    /// The resume of a `Loaded` session: on OK the carried text prompts.
    Resume { session: String, text: String },
    Events { session: String },
    /// Interrupt acks need no handling: the server ends the turn with an
    /// `idle` status like any other end (piece 10 step 3).
    Interrupt,
    /// The turn grant's Revoke: the window drops its grant state when the
    /// button is clicked, so the ack needs no handling — like Interrupt.
    Revoke,
    /// `session/list`. `session` names the session the answer must hold —
    /// the turn refresh at `request/header` (dock-polish task STEP 2); the
    /// startup, new-session and turn-end refreshes carry `None`. When the
    /// answer lacks it, the session is marked missing and the next
    /// `step/start` asks again.
    List { session: Option<String> },
    /// A `session/compact` (the `/compact` command): the response is one
    /// muted line in the transcript and updates the context figure.
    Compact { session: String },
    /// A `files/list` for the `@` popup. `query` is the text the popup still
    /// shows, so an answer for an older query is dropped instead of replacing
    /// the newer rows.
    FileList { query: String },
    /// Sessions task STEP 3: a `session/search` from the sidebar's search
    /// field. `query` and `generation` mark the ask — an answer for an older
    /// query (or an older generation) is dropped instead of replacing the
    /// newer hits.
    SessionSearch { query: String, generation: u64 },
    /// Sessions task STEP 3: a `session/update` (rename or archive) from a
    /// row's menu or the `/rename` command. The response only says OK; the
    /// fresh list arrives with the next `session/list`.
    SessionUpdate { session: String },
    /// Sessions task STEP 3: a `session/export` from a row's menu or the
    /// `/export` command. The answer carries the final path as a muted
    /// notice in the session's transcript.
    SessionExport { session: String },
    /// "Go back" task: a `session/fork` of the session on screen at a turn
    /// ("Go back" on one of its user messages). `source` is the session
    /// the fork came from; `text` is the message's text, which goes back
    /// in the copy's text box once the new session's log is open.
    Fork { source: String, text: String },
}

/// Dock-polish task STEP 2: at most this many list requests per turn when
/// the answer keeps missing the running session — the `request/header`
/// refresh plus the `step/start` retries.
const MAX_TURN_LIST_ASKS: u8 = 3;

struct ChatView {
    /// Every session the view knows about, keyed by session id. The first
    /// session is created at startup; sidebar rows open more (piece 10 step
    /// 4b).
    sessions: HashMap<String, SessionChat>,
    /// The session on screen. Always `Some` after `new`.
    active: Option<String>,
    /// The focus handle tracked by the root div: a click that no child took
    /// focuses it by itself, which releases the focus held by the text box
    /// or the search field — the cursor goes away and the hints come back.
    root_focus: FocusHandle,
    /// The sidebar rows from the last `session/list` response, plus the live
    /// dots (piece 10 step 4b).
    rows: Vec<SessionRow>,
    /// Dock-polish task STEP 3: the row tooltip's hover state. `row_hover`
    /// is the row under the pointer; hovering it schedules the show task,
    /// which draws the card 500 ms later — beside the sidebar, never over
    /// the rows. A leave bumps [`row_tooltip_generation`], which cancels a
    /// pending show; the shown card clears on leave or when its row leaves
    /// the list.
    row_hover: Option<String>,
    /// Dock-polish task STEP 3: bumped on every hover change; a show task
    /// whose generation went stale draws nothing.
    row_tooltip_generation: u64,
    /// Dock-polish task STEP 3: the row tooltip card on screen, `None`
    /// when no row is hovered past the 500 ms delay.
    row_tooltip: Option<RowTooltip>,
    /// STEP 2 of the status strip task: the engine's time-estimate sample —
    /// the top-level `taskMinutes` of the last `session/list`: the durations
    /// in minutes of every completed turn of 1 minute or more in all
    /// sessions, oldest first, newest 12. The cwd filter does not touch it.
    task_minutes: Vec<f64>,
    // Correction 1b: `eta_frozen` moved to `SessionChat` — the estimate is
    // per session, so the sidebar's running rows can read their own.
    /// Whether the sidebar is shown.
    sidebar: bool,
    /// In-flight client requests by their id, so responses route back to the
    /// right session (piece 10 step 4b).
    pending_requests: HashMap<i64, PendingRequest>,
    /// `None` in layout tests (no server needed); the real app always has one.
    client: Option<Client>,
    /// Session cwd, shown in the footer (folder basename) and the default
    /// for sessions that never pick a folder.
    cwd: String,
    /// Settings task part 1: the effort new sessions take. It starts from
    /// the saved settings and `main` overrides it with `--effort` when that
    /// was given; the default is [`DEFAULT_NEW_SESSION_EFFORT`].
    default_effort: String,
    /// Settings task part 1: the saved settings the new-session defaults and
    /// the look come from. Under `cfg(test)` this is the default.
    settings: settings::Settings,
    /// Settings task part 1: whether the settings panel is open over the
    /// chat column. Escape, opening a session and New session close it.
    settings_open: bool,
    scroller: Entity<MessageScrollerState>,
    textarea: Entity<TextareaState>,
    /// The `@`/`/` popup floating above the composer's text box (mentions and
    /// commands share it). `None` kind means closed.
    popup: popup::PopupState,
    /// Sessions task STEP 3: the sidebar's search field under "New session".
    /// Its text is the live filter (rows match on label and folder) and, from
    /// three characters on, the query of a debounced `session/search`.
    session_search: Entity<InputState>,
    /// The filter text the rows are matched against, synced from
    /// `session_search` on every change.
    session_filter: String,
    /// Bumped on every search-field change; an answer whose generation is no
    /// longer current is dropped (the search twin of the file popup's query
    /// guard).
    search_generation: u64,
    /// The last `session/search` answer: hits for the current query. Rows
    /// already shown by the live filter are skipped when the
    /// "IN CONVERSATIONS" section draws, so only sessions found by their
    /// content appear there.
    search_hits: Vec<session_actions::SearchHit>,
    /// Sessions task STEP 3: the row being renamed in place. Its label
    /// becomes the `rename_input` text box; Enter saves, Esc cancels.
    renaming: Option<String>,
    /// The rename text box, created with the view and reused by every row.
    rename_input: Entity<InputState>,
    /// Sessions task STEP 3: the "Archived (n)" toggle. `false` keeps
    /// archived rows out of the list.
    show_archived: bool,
    initialized: bool,
    init_id: i64,
    /// This view's window. The event pump asks the window for attention
    /// (X11 urgency) when an approval card appears while unfocused.
    window_handle: AnyWindowHandle,
    /// Generation counter for the 1 Hz footer tick. The tick task exists
    /// only while a turn runs: it refreshes the elapsed seconds and exits
    /// when the generation moves (stop, or a newer tick superseded it), so
    /// an idle app wakes on nothing but server messages (piece 10 step 3).
    tick_generation: u64,
    /// Title status task (Juan 2026-12-23): the last title-bar read — the
    /// git text of the folder on screen and the graphics cards. `None`
    /// until the first background read answers;
    /// [`ChatView::start_title_status`] is the only writer.
    title_status: Option<title_status::TitleStatus>,
    /// ASK-resume bug fix (Juan 2026-12-23): the draft an [`answer_ask`]
    /// stored while its session's resume was in flight — `(session id,
    /// draft)`. `on_resume_response` takes it when the session matches: on
    /// success the draft goes back to the text box (session on screen) or
    /// to that chat's draft; on error it drops.
    ask_draft: Option<(String, String)>,
    /// Bounds captured during paint by the `on_prepaint` probes in `render`
    /// (composer card, Send/Stop button, footer). The layout tests read this
    /// after a draw; in normal use it is written but never read.
    bounds_probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    /// Piece 10 step 6b: strings captured during paint (the folder
    /// control's label). The bounds probes carry no text, so the layout
    /// tests read the rendered label from here; in normal use it is
    /// written but never read.
    text_probe: Rc<RefCell<HashMap<String, String>>>,
    /// Where the wallpapers live (piece 10 step 5): `wallpaper.jpg` behind
    /// the whole window, `wallpaper-blur.jpg` behind the sidebar. Copied
    /// from the lab theme into `~/.local/share/dsh-rs/theme` (RESULTS.md);
    /// a missing file falls back to the theme colours, never to a blank.
    theme_dir: PathBuf,
    /// The reading column's text width preference, in px (sidebar task step
    /// 3); `None` means the default 760. Loaded from layout.json at startup
    /// and saved when a drag ends. A small window clamps the width for
    /// display without ever touching this preference.
    reading_width_pref: Option<f32>,
    /// The sidebar width preference, in px (sidebar task step 3); `None`
    /// means the default 300. Saved with the reading preference on release.
    sidebar_width_pref: Option<f32>,
    /// The width drag in flight, if any (sidebar task step 3). While it is
    /// set, the root's mouse listeners advance the width and the mouse up
    /// saves it.
    width_drag: Option<WidthDrag>,
    /// The handle the pointer hovers, if any (sidebar task step 3): its thin
    /// cyan line shows while hovered or dragged.
    width_hover: Option<WidthHandle>,
    /// The reading width the last frame drew, in px. The transcript list is
    /// full width, so GPUI does not invalidate measured row heights when the
    /// column changes; a difference here means `render` asks the scroller to
    /// remeasure every row.
    rendered_reading_width: f32,
}

impl ChatView {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        client: Option<Client>,
        cwd: String,
        bounds_probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    ) -> Self {
        let init_id = client.as_ref().map_or(0, Client::init_id);
        // Window key bindings: escape stops the turn on screen, Ctrl+K focuses
        // the sidebar's search field from anywhere. Bound here (not in `main`)
        // so the layout tests exercise the same bindings the running window
        // uses; `Context` derefs to `App`, so this registers app-wide.
        cx.bind_keys([
            KeyBinding::new("escape", Stop, Some(CHAT_CONTEXT)),
            // Sessions task STEP 3: Ctrl+K focuses the sidebar's search
            // field from anywhere in the window.
            KeyBinding::new("ctrl-k", FocusSessionSearch, Some(CHAT_CONTEXT)),
            // Settings task part 1: Ctrl+, opens the settings panel and
            // Ctrl+B toggles the sidebar, both from the ☰ menu or the key.
            KeyBinding::new("ctrl-,", OpenSettings, Some(CHAT_CONTEXT)),
            // The bigger New session button task: Ctrl+N starts a new
            // session from anywhere in the window, the same as the click.
            KeyBinding::new("ctrl-n", NewSession, Some(CHAT_CONTEXT)),
            KeyBinding::new("ctrl-b", ToggleSidebar, Some(CHAT_CONTEXT)),
        ]);
        // Sidebar task step 3: the saved layout (reading column and sidebar
        // widths) loads here; a missing or corrupt file leaves the defaults.
        let layout = layout::load();
        // Settings task part 1: the saved settings the new-session defaults
        // and the look come from; under `cfg(test)` this is the default.
        let settings = settings::load();
        let scroller =
            cx.new(|cx| MessageScrollerState::new(0, cx).with_alignment(ListAlignment::Bottom));
        let textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                // Window dock card task point 2: no placeholder of its own —
                // composer.rs draws the hint over the box while it is empty.
                .submit_on_enter(true)
                // Design task step 5: the composer is one line high and grows
                // with the text; Rustia (Juan 2026-12-24): up to 6 lines, then
                // scrolls inside. The kit rounds the height to a whole number
                // of lines, so no line is cut in half at the bottom.
                .auto_grow(1, 6)
        });
        // Sessions task STEP 3: the sidebar's search field and the in-place
        // rename text box. Both are kit inputs; the search field's changes
        // drive the live row filter and the debounced `session/search` (the
        // subscription below).
        let session_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search sessions…  (Ctrl+K)")
        });
        let rename_input = cx.new(|cx| InputState::new(window, cx));

        // The first session: created here, empty, no resume (piece 10 step
        // 4b). Its id has the UUID form the server adopts as the log id.
        let first_id = new_session_id();
        let mut sessions = HashMap::new();
        // Settings task part 1: the first session takes the effort and the
        // permission from the settings; `main` overrides the effort with
        // `--effort` when it was given.
        let mut first = SessionChat::new(
            ChatState::new(cwd.clone()),
            SessionKind::Created,
            None,
            settings.effort.clone(),
        );
        first.auto_approve = settings.auto_approve;
        sessions.insert(first_id.clone(), first);

        let mut view = Self {
            sessions,
            active: Some(first_id),
            root_focus: cx.focus_handle(),
            rows: Vec::new(),
            // Dock-polish task STEP 3: no row hovered, no card shown.
            row_hover: None,
            row_tooltip_generation: 0,
            row_tooltip: None,
            // STEP 2 of the status strip task: empty until the first
            // `session/list` answers.
            task_minutes: Vec::new(),
            // Correction 1b: the frozen estimate moved to `SessionChat`.
            sidebar: true,
            pending_requests: HashMap::new(),
            client,
            cwd,
            // Settings task part 1: the new-session effort comes from the
            // settings; `main` overrides it with `--effort` when given.
            default_effort: settings.effort.clone(),
            settings,
            settings_open: false,
            scroller,
            textarea: textarea.clone(),
            popup: popup::PopupState::new(),
            // Sessions task STEP 3: the sidebar's search field and the
            // in-place rename text box start empty; no filter, no hits, no
            // row being renamed, archived rows hidden.
            session_search: session_search.clone(),
            session_filter: String::new(),
            search_generation: 0,
            search_hits: Vec::new(),
            renaming: None,
            rename_input,
            show_archived: false,
            initialized: false,
            init_id,
            window_handle: window.window_handle(),
            tick_generation: 0,
            // Title status task: empty until the first read answers; the
            // tests never start the reads (only `main` calls
            // `start_title_status`).
            title_status: None,
            // ASK-resume bug fix: no draft stored for a resume yet.
            ask_draft: None,
            bounds_probe,
            text_probe: Rc::new(RefCell::new(HashMap::new())),
            theme_dir: theme::default_theme_dir(),
            // Sidebar task step 3: the draggable widths come from the saved
            // layout; a missing or corrupt file leaves the defaults.
            reading_width_pref: layout.reading_width,
            sidebar_width_pref: layout.sidebar_width,
            width_drag: None,
            width_hover: None,
            // Sentinel: the first frame always "changes" the width so the
            // transcript remeasures once after the first items load.
            rendered_reading_width: -1.,
        };

        // Input events: Enter sends (submit_on_enter means a plain Enter
        // emits PressEnter without inserting a newline; Shift+Enter inserts
        // one and emits with shift: true), any change re-renders the button.
        cx.subscribe_in(&textarea, window, {
            let textarea = textarea.clone();
            move |this: &mut ChatView, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::PressEnter { shift, .. } if !shift => {
                    // Window task STEP 3/4: while the `@`/`/` popup is open,
                    // Enter accepts the selected row — its text lands in the
                    // box — instead of sending. With the popup closed, Enter
                    // sends as before. (Shift+Enter never reaches here: the
                    // guard above lets it insert a newline.)
                    if this.popup.is_open() && !this.popup.items.is_empty() {
                        this.accept_popup(window, cx);
                    } else {
                        let text = textarea.read(cx).value().to_string();
                        this.send(&text, window, cx);
                    }
                }
                InputEvent::Change => {
                    // The 2026-12-21 audit: editing the text clears the
                    // wrong-folder warning.
                    if let Some(chat) = this.active_chat_mut() {
                        chat.repo_warning = None;
                    }
                    // The `@`/`/` popup follows the caret: open it on a token,
                    // close it otherwise.
                    this.on_text_changed(window, cx);
                    cx.notify()
                }
                // Piece 10 step 6b: the composer card's edge turns cyan
                // while the textarea has focus, so a focus change repaints
                // the view.
                InputEvent::Focus | InputEvent::Blur => cx.notify(),
                _ => {}
            }
        })
        .detach();

        // Sessions task STEP 3: every edit of the sidebar's search field
        // syncs the live row filter and (re)arms the debounced
        // `session/search`. `set_value` does not emit Change, so the
        // programmatic paths call the handler themselves.
        cx.subscribe_in(&session_search, window, {
            move |this: &mut ChatView, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.on_session_search_changed(window, cx);
                }
            }
        })
        .detach();

        // Event pump: the client's threads own the server pipes; this task
        // folds their channel into the state on the main thread. It awaits
        // the next message and then drains everything already queued in one
        // pass, so a burst of deltas costs one redraw per frame instead of
        // one per message, and an idle app wakes on nothing (piece 10
        // step 3). When the view is gone (window closed) the update fails
        // and the task ends. Layout tests build a view without a client, so
        // the pump only exists with one.
        if let Some(client) = &mut view.client {
            let rx = client.events();
            let window_handle = view.window_handle;
            cx.spawn(async move |this, cx: &mut AsyncApp| {
                loop {
                    // One wake-up per batch. The message `recv` returned
                    // is the batch's first element: dropping it loses
                    // every lone message, which is what froze the window
                    // on "connecting…" (initialize response included).
                    let Some(batch) = next_batch(&rx).await else {
                        return; // the channel closed: the client is gone
                    };
                    let mut approval_shown = false;
                    for msg in batch {
                        match this.update(cx, |view, cx| view.on_server_msg(msg, cx)) {
                            Ok(shown) => approval_shown |= shown,
                            Err(_) => return, // the view is gone
                        }
                    }
                    if approval_shown {
                        // A pending approval needs the user even when they
                        // scrolled up or the window is not focused: raise
                        // the window's urgency hint (X11).
                        let _ = cx.update_window(window_handle, |_, window, _| {
                            window.request_attention()
                        });
                    }
                }
            })
            .detach();
        }

        // Startup list refresh (piece 10 step 4b): the sidebar fills from
        // the server's session list; the response routes through
        // pending_requests like every other answer.
        view.request_list(None);

        // Start with the keyboard in the input.
        view.textarea.update(cx, |s, cx| s.focus(window, cx));
        view
    }

    /// Start the 1 Hz footer tick for the running turn. The tick refreshes
    /// the footer's elapsed seconds; it exists only while a turn runs, so an
    /// idle app wakes on nothing but server messages (piece 10 step 3). A
    /// superseded tick notices its stale generation at its next wake and
    /// exits, so at most one tick is ever notifying.
    fn ensure_tick(&mut self, cx: &mut Context<Self>) {
        if !self.active_running() {
            return;
        }
        self.tick_generation += 1;
        let generation = self.tick_generation;
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(TICK_INTERVAL).await;
                let alive = this.update(cx, |view, cx| {
                    if view.tick_generation != generation {
                        // Stopped, or superseded by a newer tick.
                        return false;
                    }
                    if view.active_running() && view.active_started().is_some() {
                        cx.notify();
                    }
                    true
                });
                if !matches!(alive, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Retire the footer tick: nothing is running, so nothing needs
    /// refreshing every second. Any in-flight tick exits at its next wake.
    fn stop_tick(&mut self) {
        self.tick_generation += 1;
    }

    /// The folder the title status reads (title status task): the active
    /// chat's folder, else its sidebar row's cwd when not empty, else the
    /// view's cwd.
    fn title_status_folder(&self) -> String {
        if let Some(folder) = self
            .active_chat()
            .and_then(|chat| chat.folder.as_deref())
            .filter(|folder| !folder.is_empty())
        {
            return folder.to_string();
        }
        if let Some(id) = self.active.as_deref() {
            if let Some(row) = self.rows.iter().find(|row| row.id == id) {
                if !row.cwd.is_empty() {
                    return row.cwd.clone();
                }
            }
        }
        self.cwd.clone()
    }

    /// Start the title status refresh (title status task): read the git
    /// state of the folder on screen and the graphics cards every five
    /// seconds, and once at once without the active check. Both commands
    /// run on background threads via [`BackgroundExecutor::spawn`], never
    /// on the main thread; the result is stored and `cx.notify()` fires
    /// only when it changed. The loop exits when the view goes away.
    fn start_title_status(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let mut last: Option<title_status::TitleStatus> = None;
            let mut first = true;
            loop {
                if first {
                    // The first read runs at once, without the active check.
                    first = false;
                } else {
                    cx.background_executor().timer(TITLE_STATUS_INTERVAL).await;
                    let handle = match this.update(cx, |view, _| view.window_handle) {
                        Ok(handle) => handle,
                        Err(_) => return,
                    };
                    let active = cx
                        .update_window(handle, |_, window, _| window.is_window_active())
                        .unwrap_or(false);
                    if !active {
                        continue;
                    }
                }
                let folder = match this.update(cx, |view, _| view.title_status_folder()) {
                    Ok(folder) => folder,
                    Err(_) => return,
                };
                let git = cx
                    .background_executor()
                    .spawn(async move { title_status::git_status(&folder) })
                    .await;
                let gpus = cx
                    .background_executor()
                    .spawn(async move { title_status::gpu_cards() })
                    .await;
                let status = title_status::TitleStatus { git, gpus };
                if last.as_ref() == Some(&status) {
                    continue;
                }
                last = Some(status.clone());
                let _ = this.update(cx, |view, cx| {
                    view.title_status = Some(status);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// "New session" (piece 10 step 4b): a fresh `session-<uuid>` chat on
    /// screen with an empty draft. The transcript stays empty until the
    /// first message; the row appears in the sidebar once the list refresh
    /// brings it back.
    fn new_session(&mut self, cx: &mut Context<Self>) {
        // Settings task part 1: New session closes the settings panel.
        self.settings_open = false;
        let id = new_session_id();
        // Settings task part 1: the effort and the permission come from the
        // settings, never inherited from the session on screen; `main`
        // overrides the effort with `--effort` when it was given. The folder
        // is the pinned one when "Always this one", else the last folder
        // used (today's behaviour: the folder on screen).
        let effort = self.default_effort.clone();
        let folder = match self.settings.folder.as_deref().filter(|f| !f.is_empty()) {
            Some(folder) => Some(folder.to_string()),
            None => self
                .active
                .as_deref()
                .and_then(|id| self.sessions.get(id))
                .and_then(|chat| chat.folder.clone()),
        };
        // The 2026-12-22 audit: a new session that uses a folder remembers
        // it as the last folder used.
        if let Some(folder) = folder.as_deref() {
            last_folder::remember(folder);
        }
        let mut chat = SessionChat::new(
            ChatState::new(self.cwd.clone()),
            SessionKind::Created,
            folder,
            effort,
        );
        chat.auto_approve = self.settings.auto_approve;
        self.sessions.insert(id.clone(), chat);
        self.activate(&id, cx);
        // Refresh rule (piece 10 step 4b): a new session refreshes the list.
        self.request_list(None);
        cx.notify();
    }

    /// Piece 10 step 6: the folder control's button. A directories-only
    /// picker; the session on screen takes the first folder chosen, while
    /// it still has no messages — a late answer never overwrites a session
    /// that has started, because the server records the folder on the
    /// first prompt.
    fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.active.clone() else {
            return;
        };
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the session's folder".into()),
        };
        let answer = cx.prompt_for_paths(options);
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(path) = paths.first() else {
                return;
            };
            let folder = path.to_string_lossy().into_owned();
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.update(cx, |view, cx| {
                if let Some(chat) = view.sessions.get_mut(&session_id) {
                    if chat.state.items.is_empty() {
                        chat.folder = Some(folder.clone());
                        chat.state.set_cwd(folder.clone());
                        // The 2026-12-22 audit: the folder a new session
                        // uses is remembered for the next start.
                        last_folder::remember(&folder);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Piece 10 step 6: the effort selector's choice. Every prompt carries
    /// the session's effort, so a change applies from the next message on;
    /// a running turn keeps the effort it was claimed with.
    fn set_effort(&mut self, effort: &str, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            chat.effort = effort.to_string();
        }
        cx.notify();
    }

    /// The permission selector's choice: "Ask" (false) or "Auto" (true) on
    /// the session on screen. With Auto on, a request whose card offers
    /// "Allow for this task" is answered with the turn grant by itself.
    fn set_auto_approve(&mut self, auto: bool, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            chat.auto_approve = auto;
        }
        cx.notify();
    }

    // Settings task part 1: the settings panel's actions. Each applies the
    // choice and saves the file at once; the new-session settings also hand
    // the value to the empty session on screen — a session that already has
    // messages never changes.

    /// The effort choice: the new-session effort and the default, and the
    /// empty session on screen when it has no messages.
    fn settings_set_effort(&mut self, effort: &str, cx: &mut Context<Self>) {
        self.settings.effort = effort.to_string();
        self.default_effort = effort.to_string();
        if let Some(chat) = self.active_chat_mut() {
            if chat.state.items.is_empty() {
                chat.effort = effort.to_string();
            }
        }
        settings::save(&self.settings);
        cx.notify();
    }

    /// The permission choice: the new-session permission and the empty
    /// session on screen when it has no messages.
    fn settings_set_auto_approve(&mut self, auto: bool, cx: &mut Context<Self>) {
        self.settings.auto_approve = auto;
        if let Some(chat) = self.active_chat_mut() {
            if chat.state.items.is_empty() {
                chat.auto_approve = auto;
            }
        }
        settings::save(&self.settings);
        cx.notify();
    }

    /// "Last used": new sessions start in the last folder used again.
    fn settings_set_folder_last(&mut self, cx: &mut Context<Self>) {
        self.settings.folder = None;
        settings::save(&self.settings);
        cx.notify();
    }

    /// "Always this one": open the folder picker; the chosen folder becomes
    /// the pinned one and the empty session on screen takes it.
    fn settings_pick_folder(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the folder for new sessions".into()),
        };
        let answer = cx.prompt_for_paths(options);
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(path) = paths.first() else {
                return;
            };
            let folder = path.to_string_lossy().into_owned();
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.update(cx, |view, cx| {
                view.settings.folder = Some(folder.clone());
                if let Some(chat) = view.active_chat_mut() {
                    if chat.state.items.is_empty() {
                        chat.folder = Some(folder.clone());
                        chat.state.set_cwd(folder.clone());
                    }
                }
                settings::save(&view.settings);
                cx.notify();
            });
        })
        .detach();
    }

    /// The text size choice: the kit theme's font size, and the window
    /// refreshes so the whole window redraws at the new size.
    fn settings_set_text_size(&mut self, size: u32, cx: &mut Context<Self>) {
        self.settings.text_size = size;
        settings::save(&self.settings);
        Theme::update(cx, |theme| theme.font_size = px(size as f32));
        cx.refresh_windows();
        cx.notify();
    }

    /// The reading width choice: written to the layout exactly as a drag
    /// ends, so the sidebar width is kept.
    fn settings_set_reading_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.reading_width_pref = Some(width);
        layout::save(&layout::Layout {
            reading_width: self.reading_width_pref,
            sidebar_width: self.sidebar_width_pref,
        });
        cx.notify();
    }

    /// The wallpaper choice: how dark the image behind the window is.
    fn settings_set_wallpaper(&mut self, wallpaper: &str, cx: &mut Context<Self>) {
        self.settings.wallpaper = wallpaper.to_string();
        settings::save(&self.settings);
        cx.notify();
    }

    /// The folder `files/list` searches: the session on screen's cwd, falling
    /// back to the window's.
    fn files_cwd(&self) -> String {
        self.active_chat()
            .map(|chat| chat.state.cwd.clone())
            .unwrap_or_else(|| self.cwd.clone())
    }

    /// The text box changed: work out which popup (if any) the caret sits in
    /// and open it. A `@` token opens the file list — a query the engine has
    /// not answered yet goes out as `files/list`; the same query keeps the rows
    /// already on screen. A leading `/` with no space opens the command list,
    /// filtered locally. Anything else closes the popup.
    fn on_text_changed(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let text = self.textarea.read(cx).value().to_string();
        let cursor = self.textarea.read(cx).cursor();
        match popup::detect_popup(&text, cursor) {
            None => {
                if self.popup.is_open() {
                    self.popup.close();
                }
            }
            Some(detect) if detect.kind == popup::PopupKind::Files => {
                let same_query = self.popup.kind == Some(popup::PopupKind::Files)
                    && self.popup.query == detect.query;
                if same_query {
                    // Keep the rows and any answer in flight; only the token
                    // bounds may have moved.
                    self.popup.detect = Some(detect);
                } else {
                    self.popup.open_files(detect.clone());
                    self.request_file_list(&detect.query);
                }
            }
            Some(detect) => {
                self.popup.open_commands(detect.clone());
                let items = popup::command_items(&detect.query);
                self.popup.set_items(items);
            }
        }
    }

    /// Ask the engine for the `@` candidates. The answer is routed by its id
    /// back to `on_file_list_response`, which drops it if the query has moved
    /// on. Without a client (the layout test's window) there is nothing to ask.
    fn request_file_list(&mut self, query: &str) {
        let Some(client) = &self.client else {
            return;
        };
        let params = json!({ "cwd": self.files_cwd(), "query": query });
        let id = client.request("files/list", params);
        self.popup.request_id = Some(id);
        self.pending_requests
            .insert(id, PendingRequest::FileList { query: query.to_string() });
    }

    /// Accept the selected row: a file mention goes into the text as plain
    /// `@path` (a directory keeps the list open inside it — no trailing space —
    /// a file closes it), a command inserts `/name ` for the user to send.
    fn accept_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detect) = self.popup.detect.clone() else {
            self.popup.close();
            return;
        };
        match self.popup.kind {
            Some(popup::PopupKind::Files) => {
                let Some(candidate) = self.popup.selected_candidate().cloned() else {
                    return;
                };
                let Some(mention) =
                    crate::mentions::format_file_mention(&candidate, detect.quoted)
                else {
                    // A path with a quote or a control char cannot be a mention;
                    // leave the popup as it is.
                    return;
                };
                let insert = if candidate.is_dir {
                    mention
                } else {
                    format!("{mention} ")
                };
                self.replace_token(&detect, &insert, window, cx);
            }
            Some(popup::PopupKind::Commands) => {
                let Some(command) = self.popup.selected_command().map(str::to_string)
                else {
                    return;
                };
                self.replace_token(&detect, &format!("/{command} "), window, cx);
            }
            None => {}
        }
    }

    /// Replace the token slice with `insert` and re-evaluate the popup. The
    /// textarea's `replace` is silent — it emits no Change — so the popup is
    /// refreshed by hand: a directory mention reopens the list inside it, a
    /// file mention (now followed by a space) closes it.
    fn replace_token(
        &mut self,
        detect: &popup::PopupDetect,
        insert: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = detect.token_start.min(detect.token_end);
        let end = detect.token_end.max(start);
        self.textarea.update(cx, |s, cx| {
            s.set_selected_range(start..end, cx);
            s.replace(insert.to_string(), window, cx);
        });
        self.on_text_changed(window, cx);
        cx.notify();
    }

    /// Close the popup (Escape, or a click elsewhere).
    fn popup_close(&mut self, cx: &mut Context<Self>) {
        if self.popup.is_open() {
            self.popup.close();
            cx.notify();
        }
    }

    /// Move the popup's selection (Up/Down).
    fn popup_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.popup.move_selection(delta);
        cx.notify();
    }

    /// A sidebar row was clicked (piece 10 step 4b). A session whose log was
    /// never folded in loads it with `session/events`; the transcript shows
    /// empty until the answer lands. The session's own draft returns to the
    /// textarea.
    fn open_session(&mut self, id: &str, cx: &mut Context<Self>) {
        // Settings task part 1: opening a session closes the settings panel.
        if self.settings_open {
            self.settings_open = false;
            cx.notify();
        }
        if self.active.as_deref() == Some(id) {
            return;
        }
        let needs_load = !self
            .sessions
            .get(id)
            .is_some_and(|chat| chat.loaded);
        if needs_load {
            let cwd = self.cwd.clone();
            // Piece 10 step 6: a loaded session's folder is the sidebar
            // row's — the log's header carries it — and the transcript
            // folds tool paths relative to it.
            let folder = self
                .rows
                .iter()
                .find(|row| row.id == id)
                .map(|row| row.cwd.clone())
                .filter(|cwd| !cwd.is_empty());
            let default_effort = self.default_effort.clone();
            self.sessions.entry(id.to_string()).or_insert_with(|| {
                SessionChat::new(
                    ChatState::new(folder.clone().unwrap_or(cwd)),
                    SessionKind::Loaded,
                    folder,
                    default_effort,
                )
            });
            if let Some(client) = &self.client {
                let request_id = client.request("session/events", json!({ "sessionId": id }));
                self.pending_requests.insert(
                    request_id,
                    PendingRequest::Events {
                        session: id.to_string(),
                    },
                );
            }
        }
        self.activate(id, cx);
    }

    /// Make `id` the session on screen: the outgoing draft goes back to its
    /// session, the transcript resets to the incoming one, and the textarea
    /// carries the incoming draft (piece 10 step 4b).
    fn activate(&mut self, id: &str, cx: &mut Context<Self>) {
        // The outgoing draft returns to its session before anything changes.
        if let Some(current) = self.active.clone() {
            if current != id {
                let draft = self.textarea.read(cx).value().to_string();
                if let Some(chat) = self.sessions.get_mut(&current) {
                    chat.draft = draft;
                }
            }
        }
        self.active = Some(id.to_string());
        let count = self
            .sessions
            .get(id)
            .map(|chat| chat.state.items.len())
            .unwrap_or(0);
        self.scroller.update(cx, |s, cx| {
            s.reset(count, cx);
            s.scroll_to_end(cx);
        });
        let draft = self
            .sessions
            .get(id)
            .map(|chat| chat.draft.clone())
            .unwrap_or_default();
        let textarea = self.textarea.clone();
        let window_handle = self.window_handle;
        let _ = cx.update_window(window_handle, |_, window, cx| {
            textarea.update(cx, |s, cx| {
                s.set_value(draft, window, cx);
                s.focus(window, cx);
            });
        });
        cx.notify();
    }

    /// Refresh the sidebar's rows from the server's session list. Called at
    /// startup, after "New session", and at every turn end (idle) — the
    /// three refresh points of piece 10 step 4b — and at the first
    /// `request/header` of every turn (dock-polish task STEP 2). No
    /// polling. `for_session` names the session the answer must hold — the
    /// turn refresh; when the answer lacks it, the session is marked
    /// missing and the next `step/start` asks again (at most
    /// `MAX_TURN_LIST_ASKS` times per turn).
    fn request_list(&mut self, for_session: Option<&str>) {
        if let Some(client) = &self.client {
            // Piece 10 step 6: the list spans every folder — no cwd filter,
            // the sidebar shows all of the server's sessions.
            let id = client.request("session/list", json!({}));
            self.pending_requests.insert(
                id,
                PendingRequest::List {
                    session: for_session.map(str::to_string),
                },
            );
        }
    }

    /// Dock-polish task STEP 3: a row got hovered — schedule its tooltip
    /// card. The show task waits 500 ms, then draws the card only while
    /// its generation is current (a leave bumps it) — the card opens to the
    /// right of the sidebar, never over the other rows.
    fn show_row_tooltip_after_delay(&mut self, data: RowTooltip, cx: &mut Context<Self>) {
        self.row_tooltip_generation += 1;
        let generation = self.row_tooltip_generation;
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let _ = this.update(cx, |view, cx| {
                if view.row_tooltip_generation != generation {
                    return;
                }
                view.row_tooltip = Some(data);
                cx.notify();
            });
        })
        .detach();
    }

    /// Dock-polish task STEP 3: the hovered row left — a pending show is
    /// cancelled (its generation goes stale) and the card clears.
    fn row_hover_leave(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.row_hover.as_deref() != Some(id) {
            return;
        }
        self.row_hover = None;
        self.row_tooltip_generation += 1;
        if self.row_tooltip.take().is_some() {
            cx.notify();
        }
    }

    /// The title a notification carries for a session: its sidebar row's
    /// label once the list knows it (sidebar task step 2 — what the session
    /// did), else the session folder's basename (a brand-new session's row
    /// arrives only after its first idle), else the plain word.
    fn session_title(&self, session: &str) -> String {
        self.rows
            .iter()
            .find(|row| row.id == session)
            .map(|row| row.label.clone())
            .or_else(|| {
                self.sessions
                    .get(session)
                    .and_then(|chat| chat.folder.as_deref())
                    .map(folder_name)
            })
            .unwrap_or_else(|| "session".to_string())
    }

    /// The session on screen, if any (piece 10 step 4b).
    fn active_chat(&self) -> Option<&SessionChat> {
        self.active
            .as_deref()
            .and_then(|id| self.sessions.get(id))
    }

    fn active_chat_mut(&mut self) -> Option<&mut SessionChat> {
        let id = self.active.as_deref()?;
        self.sessions.get_mut(id)
    }

    /// The active session's chat state, for tests and the few callers that
    /// only need the transcript/error (piece 10 step 4b).
    #[cfg(test)]
    fn active_state_mut(&mut self) -> Option<&mut state::ChatState> {
        self.active_chat_mut().map(|chat| &mut chat.state)
    }

    /// True while the session on screen has a turn in flight. The footer's
    /// elapsed seconds and the Stop button follow this session only; a
    /// background session's status updates its row's dot, nothing else
    /// (piece 10 step 4b).
    fn active_running(&self) -> bool {
        self.active_chat().is_some_and(|chat| chat.running)
    }

    fn active_started(&self) -> Option<Instant> {
        self.active_chat().and_then(|chat| chat.started)
    }

    /// The active session's transcript (piece 10 step 4b).
    fn active_items(&self) -> &[Item] {
        self.active_chat()
            .map(|chat| chat.state.items.as_slice())
            .unwrap_or_default()
    }

    /// The session's chat, created as a `Loaded` placeholder when the server
    /// names a session this view does not know yet (a notification before
    /// the user opens the row). Routing never loses a message (piece 10
    /// step 4b).
    fn ensure_session(&mut self, id: &str) -> &mut SessionChat {
        let cwd = self.cwd.clone();
        // Piece 10 step 6: a placeholder session has no folder until its
        // row (or the folder control) supplies one; it inherits the
        // view's default effort.
        let default_effort = self.default_effort.clone();
        self.sessions
            .entry(id.to_string())
            .or_insert_with(|| {
                SessionChat::new(
                    ChatState::new(cwd),
                    SessionKind::Loaded,
                    None,
                    default_effort,
                )
            })
    }

    /// Re-apply one session's live dots to its sidebar row (piece 10 step
    /// 4b). Rows without this session (the list has not arrived yet) are
    /// skipped.
    fn refresh_row(&mut self, session: &str) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == session) {
            if let Some(chat) = self.sessions.get(session) {
                row.running = chat.running;
                row.waiting_approval = chat.state.waiting_for_approval();
            }
        }
    }

    /// Send/Stop availability: the single source of truth for render and
    /// the step-3 path test. Disabled while not running unless the
    /// initialize handshake completed without error; the session on screen
    /// decides (piece 10 step 4b).
    fn send_enabled(&self) -> bool {
        self.active_running()
            || (self.initialized
                && self
                    .active_chat()
                    .is_none_or(|chat| chat.state.error.is_none()))
    }

}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = cx.theme().semantic_tokens();
        let weak = cx.entity().downgrade();
        let probe = self.bounds_probe.clone();

        // Sidebar task step 3: the two draggable widths, resolved every
        // frame from the saved preferences — the reading column against the
        // chat area width of the last frame (a missing probe means "roomy",
        // so the first frame shows the preference unclamped), the sidebar
        // against the window bounds. The transcript list is full width, so
        // GPUI does not invalidate measured row heights when the column
        // changes (it only watches the list's own width): when the drawn
        // width moved — a drag, a window resize — ask the scroller to
        // remeasure every row, keeping the scroll anchor proportional.
        let reading_width = self.current_reading_width();
        let reading_panel_width = self.current_reading_panel_width();
        let sidebar_width = self.current_sidebar_width(window);
        if (reading_width - self.rendered_reading_width).abs() > 0.5 {
            self.rendered_reading_width = reading_width;
            self.scroller.update(cx, |s, cx| s.remeasure(cx));
        }

        let conversation_scroller = MessageScroller::new(
            "conversation",
            self.scroller.clone(),
            {
                let weak = weak.clone();
                // The move closure below takes its own copy of the probe;
                // the outer `probe` stays usable for the layers below.
                let row_probe = probe.clone();
                move |index: usize, _window: &mut Window, cx: &mut App| {
                    // read_with ends the entity borrow before the element
                    // tree escapes; rows clone what they need (Item, the
                    // markdown entity) so nothing borrows across the call.
                    let Some(entity) = weak.upgrade() else {
                        return div().into_any_element();
                    };
                    entity.read_with(cx, |view, cx| {
                        // One place for row spacing: the wrapper carries the
                        // top margin so render_item stays about content.
                        // Window dock task STEP 4: the hidden members of a
                        // grouped run draw nothing and take no gap.
                        let gap = if matches!(view.row_mark(index), RowMark::Hidden) {
                            px(0.)
                        } else {
                            row_gap(view.active_items(), index)
                        };
                        // Design task step 1: transcript rows carry a 1.4 line
                        // height (in rems, gpui's relative unit); the assistant
                        // prose overrides it to 1.55 on its own text view.
                        // Design task step 3: the scroller stays full width so
                        // its scrollbar lives at the window edge, while each
                        // row's content sits in one centred column of at most
                        // the reading width (sidebar task step 3 — the width
                        // Juan drags, not a constant).
                        div()
                            .w_full()
                            .flex()
                            .justify_center()
                            .mt(gap)
                            .line_height(rems(1.4))
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(view.current_reading_width()))
                                    // Sidebar task step 3: the layout test
                                    // reads this probe to check the rows
                                    // follow the dragged width.
                                    .on_prepaint({
                                        let probe = row_probe.clone();
                                        move |bounds, _, _| {
                                            probe
                                                .borrow_mut()
                                                .insert("row-column".into(), bounds);
                                        }
                                    })
                                    .child(view.render_item(index, &weak, cx)),
                            )
                            .into_any_element()
                    })
                }
            },
        )
        // The registry scroller hardcodes `pb_8` (32 px bottom padding) on
        // every non-last row wrapper (gpui-component message_scroller.rs),
        // which with the 4 px row margin produced the ~36 px gaps between
        // tool/reasoning rows Juan saw. This row-style refinement overrides
        // the wrapper's bottom padding per side; the renderer's 4 px top
        // margin carries the spacing. Guarded by the layout test
        // `tool_and_reasoning_rows_stay_visually_adjacent`.
        .with_row_style(StyleRefinement::default().pb(px(0.)))
        .flex_1();

        // The conversation area (piece 10 step 6b) is built further down,
        // once the composer card exists: the empty session shows the card
        // inside one centred block, the session with messages shows the
        // scroller here and the card at the bottom of the column.

        // The kit title bar (Juan 2026-12-18): the sidebar toggle, the
        // session's name as the label, and working minimize/maximize/close
        // on Linux.
        // Closing removes the window, which drops this ChatView and its
        // Client; the client's Drop closes the server's stdin pipe, so the
        // server exits. The wrapper carries the layout probe so the test can
        // assert the bar's bounds.
        //
        // Rustia redesign 1 (Juan 2026-12-24): one bar across the whole
        // window, left to right — the sidebar toggle, the brand, the
        // project, the task, the badges, the GPU cells and the window
        // buttons the kit draws at the end.
        // Rustia settings part 1 (Juan 2026-12-24): the toggle opens a small
        // menu — "Settings" (Ctrl+,) and "Hide/Show sidebar" (Ctrl+B) — made
        // with the same dropdown code as the effort control. The probe stays
        // on the button so the layout test keeps its bounds.
        let sidebar_label = if self.sidebar {
            "Hide sidebar"
        } else {
            "Show sidebar"
        };
        // Rustia name (Juan 2026-12-24): the menu button is a square of its
        // own — 42 x 42 px, 8 px from the window's left edge, centred in
        // height: radius 10, fill #02060A, 1 px #22E4F2 border, the cyan
        // shadow at alpha 0x40 with 8 px blur, the ☰ centred in it at 20 px
        // in nn_cyan. Hover fills #22E4F2 at alpha 0x1F. The probe stays on
        // the button so the layout test keeps its bounds.
        let sidebar_button = Button::new("sidebar-toggle")
            .child(
                div()
                    .text_size(px(20.))
                    .text_color(theme::nn_cyan())
                    .whitespace_nowrap()
                    .child("☰"),
            )
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(Hsla::from(rgb(0x22E4F2)))
                    .foreground(theme::nn_cyan())
                    .hover(Hsla::from(rgb(0x22E4F2)).alpha(0x1F as f32 / 255.)),
            )
            .w(px(42.))
            .h(px(42.))
            .ml(px(8.))
            .rounded(px(10.))
            .bg(Hsla::from(rgb(0x02060A)))
            .border_1()
            .border_color(Hsla::from(rgb(0x22E4F2)))
            .shadow(vec![BoxShadow::new(
                px(0.),
                px(0.),
                Hsla::from(rgb(0x22E4F2)).alpha(0x40 as f32 / 255.),
            )
            .blur_radius(px(8.))])
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("sidebar-toggle".into(), bounds);
                }
            });
        let sidebar_button = sidebar_button.dropdown_menu(move |menu, _, _| {
            menu
                .item(PopupMenuItem::new("Settings").action(Box::new(OpenSettings)))
                .item(PopupMenuItem::new(sidebar_label).action(Box::new(ToggleSidebar)))
        });
        // The brand cell (Rustia name, Juan 2026-12-24): the two text lines
        // are gone — in their place the name artwork, brand_name.svg, 120 x
        // 29 px with no box around it. The cell keeps its width rule and its
        // 1 px #22E4F2 right border: open, the toggle plus the cell span
        // exactly the sidebar's width — while it is dragged too — and the
        // border lands on the sidebar's edge; closed, the cell is as wide as
        // its content and the name follows the button after 12 px. The
        // nn_title_left background lives on the group below, so it also
        // covers the toggle, from the window's left edge, with no gap.
        let brand_name = div()
            .w(px(120.))
            .h(px(29.))
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("brand-name".into(), bounds);
                }
            })
            .child(
                img("brand_name.svg")
                    .w_full()
                    .h_full()
                    .object_fit(ObjectFit::Contain)
                    .with_fallback(|| div().into_any_element()),
            );
        let mut brand_cell = div()
            .id("brand-cell")
            .flex()
            .flex_row()
            .items_center()
            .px(px(10.))
            .h(theme::TITLE_H)
            .border_r_1()
            .border_color(Hsla::from(rgb(0x22E4F2)))
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("brand-cell".into(), bounds);
                }
            });
        if !self.sidebar {
            // Closed, the name follows the button after 12 px: the cell's
            // left padding is the gap.
            brand_cell = brand_cell.pl(px(12.));
        }
        // The toggle plus the brand cell: with the sidebar open the group
        // spans the live sidebar width (the drag resizes it every frame);
        // closed, the group is as wide as its content. The brand background
        // covers the group — the toggle included — from the window's left
        // edge, with no gap. Open, the name is an absolute layer over the
        // whole group, so its centre is the centre of the whole sidebar
        // width, right above the neon sign: no click handler, and under the
        // menu button — the layer is the group's first child, the button
        // the second.
        let left_group = if self.sidebar {
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .w(px(sidebar_width))
                .bg(theme::nn_title_left())
                .relative()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(brand_name),
                )
                .child(sidebar_button)
                .child(brand_cell.flex_1())
        } else {
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .bg(theme::nn_title_left())
                .child(sidebar_button)
                .child(brand_cell.child(brand_name))
        };
        // The title bar's session name and status badges (Juan 2026-12-23):
        // the active session's row label — "New session" while it has no row
        // — then the two badges at the right. Each badge hides at zero, and
        // a click opens the first row of its kind that is not the active
        // session.
        let session_label = self
            .active
            .as_deref()
            .and_then(|id| self.rows.iter().find(|row| row.id == id))
            .map(|row| row.label.clone())
            .unwrap_or_else(|| "New session".to_string());
        // The badges count only the other sessions: the active one is on
        // screen, so the sidebar's own view of it is the one that matters.
        let working_count = self
            .rows
            .iter()
            .filter(|row| {
                row.running
                    && !row.waiting_approval
                    && self.active.as_deref() != Some(row.id.as_str())
            })
            .count();
        let needs_you_count = self
            .rows
            .iter()
            .filter(|row| {
                row.waiting_approval
                    && self.active.as_deref() != Some(row.id.as_str())
            })
            .count();
        let working_badge = div()
            .id("title-working-badge")
            .mx(px(8.))
            .cursor_pointer()
            .bg(theme::nn_badge_working_bg())
            .text_color(theme::nn_badge_working_text())
            .font_family(theme::MONO)
            .text_size(px(14.))
            .px(px(9.))
            .py(px(3.))
            .rounded(px(4.))
            .child(format!("{working_count} WORKING"))
            .on_click({
                let weak = weak.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |view, cx| {
                            let target = view
                                .rows
                                .iter()
                                .find(|row| {
                                    row.running
                                        && !row.waiting_approval
                                        && view.active.as_deref() != Some(row.id.as_str())
                                })
                                .map(|row| row.id.clone());
                            if let Some(id) = target {
                                view.open_session(&id, cx);
                            }
                        });
                    }
                }
            });
        let needs_you_badge = div()
            .id("title-needs-you-badge")
            .mx(px(8.))
            .cursor_pointer()
            .bg(theme::nn_badge_needs_you_bg())
            .border_1()
            .border_color(theme::nn_badge_needs_you_border())
            .text_color(theme::nn_badge_needs_you_text())
            .font_family(theme::MONO)
            .text_size(px(14.))
            .px(px(9.))
            .py(px(3.))
            .rounded(px(4.))
            .child(format!("{needs_you_count} NEEDS YOU"))
            .on_click({
                let weak = weak.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |view, cx| {
                            let target = view
                                .rows
                                .iter()
                                .find(|row| {
                                    row.waiting_approval
                                        && view.active.as_deref() != Some(row.id.as_str())
                                })
                                .map(|row| row.id.clone());
                            if let Some(id) = target {
                                view.open_session(&id, cx);
                            }
                        });
                    }
                }
            });
        // Title status task (Juan 2026-12-23): the git text and the graphics
        // cards read the last background refresh (`start_title_status`);
        // nothing shows until the first read answers.
        //
        // Rustia redesign 1 point 4: the git text is the project cell's
        // second line — one 16 px line with " · " shown as ", " (example:
        // "main, 3 changed"), in the state colour of today; without " · "
        // the branch alone keeps its colour.
        let git_line = self
            .title_status
            .as_ref()
            .and_then(|status| status.git.clone())
            .map(|text| {
                let color = match text.split_once(" · ") {
                    Some((_, rest)) if rest.ends_with("up to date") => {
                        Hsla::from(rgb(0x7FD6DE))
                    }
                    Some((_, rest)) if rest.ends_with("changed") => theme::nn_amber(),
                    Some((_, rest)) if rest.ends_with("to push") => {
                        Hsla::from(rgb(0xFF6FAE))
                    }
                    Some((_, _)) => Hsla::from(rgb(0x9DBDC2)),
                    None => theme::nn_ink(),
                };
                div()
                    .text_size(px(16.))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_color(color)
                    .child(text.replace(" · ", ", "))
            });
        // Rustia redesign 1 point 4: the project cell — the folder's last
        // part ("~" for the home folder) at 20 px bold over the git text,
        // 14 px of side padding and 140 px of text at most, cut with an
        // ellipsis. With the sidebar closed the session name follows after
        // the hairline, as today.
        let project_folder = {
            let folder = self.title_status_folder();
            let is_home = std::env::var("HOME").is_ok_and(|home| {
                let home = home.trim_end_matches('/');
                !home.is_empty() && folder == home
            });
            if is_home {
                "~".to_string()
            } else {
                std::path::Path::new(&folder)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| ".".into())
            }
        };
        let project_cell = div()
            .id("project-cell")
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .h(theme::TITLE_H)
            .px(px(14.))
            .bg(theme::nn_title_middle())
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("project-cell".into(), bounds);
                }
            })
            .when(!self.sidebar, |this| {
                this
                    .child(
                        div()
                            .ml(px(8.))
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(18.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::nn_new_session_text())
                            .child(session_label),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(1.))
                            .h(px(14.))
                            .bg(rgb(0x1F4A54))
                            .ml(px(12.))
                            .mr(px(12.)),
                    )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .max_w(px(140.))
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::nn_ink())
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(project_folder),
                    )
                    .when_some(git_line, |this, line| this.child(line)),
            );
        let gpu_cards: Vec<title_status::GpuCard> = self
            .title_status
            .as_ref()
            .map_or_else(Vec::new, |status| status.gpus.clone());
        // Rustia redesign 1 point 6: one cell per graphics card — the
        // label, the memory figure and the temperature in one row, the
        // used/total bar below it. The bar at the bottom edge goes away.
        let gpu_cells: Vec<gpui::Stateful<Div>> = gpu_cards
            .iter()
            .enumerate()
            .map(|(index, card)| {
                // Every card gets a label: "GPU" alone, "GPU 1", "GPU 2" ...
                // with two or more cards.
                let label = if gpu_cards.len() >= 2 {
                    format!("GPU {}", index + 1)
                } else {
                    "GPU".to_string()
                };
                let used_gb = f64::from(card.used_mb) / 1024.;
                let total_gb = f64::from(card.total_mb) / 1024.;
                // A card at or above 80 degrees paints its temperature hot.
                let temp_color = if card.temp_c >= 80 {
                    theme::nn_gpu_hot()
                } else {
                    theme::nn_ink()
                };
                let fill_fraction = if card.total_mb > 0 {
                    card.used_mb as f32 / card.total_mb as f32
                } else {
                    0.
                };
                div()
                    .id(format!("gpu-card-{index}"))
                    .flex_shrink_0()
                    .w(px(200.))
                    .h(theme::TITLE_H)
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(5.))
                    .px(px(12.))
                    .bg(theme::nn_title_right())
                    .border_l_1()
                    .border_color(Hsla::from(rgb(0xFF2E88)))
                    .on_prepaint({
                        let probe = probe.clone();
                        let name = format!("gpu-card-{index}");
                        move |bounds, _, _| {
                            probe.borrow_mut().insert(name.clone(), bounds);
                        }
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .whitespace_nowrap()
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .text_color(theme::nn_dim_ink())
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme::nn_ink())
                                    .child(format!("{:.1} / {:.0} GB", used_gb, total_gb)),
                            )
                            .child(
                                div()
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(temp_color)
                                    .child(format!("{}°", card.temp_c)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(5.))
                            .rounded_full()
                            .bg(Hsla::from(rgb(0x2A0F20)))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fill_fraction))
                                    .rounded_full()
                                    .bg(Hsla::from(rgb(0xFF2E88)))
                                    .shadow(vec![BoxShadow::new(
                                        px(0.),
                                        px(0.),
                                        Hsla::from(rgb(0xFF2E88)).alpha(0.4),
                                    )
                                    .blur_radius(px(8.))]),
                            ),
                    )
            })
            .collect();
        // Window task: the time and the steps leave the bottom dock for the
        // title bar. Big centred flames (Juan 2026-12-24): the time column
        // on the right, its width from the text it holds; the steps group
        // centred over the whole cell — both ways — in the free width the
        // two time reserves leave; the end sign centred over the whole cell
        // when the free width holds it. The time always ends 14 px from the
        // cell's right edge, as it always has.
        let title_task = self.title_task();
        let window_w = f32::from(window.bounds().size.width);
        let sidebar_part = if self.sidebar {
            sidebar_width
        } else {
            // The toggle plus the brand cell (the two lines), closed.
            150.
        };
        // The project cell: 14 px of padding each side around the 140 px
        // text cap; closed, the session name and the hairline join it.
        let project_w = 168. + if self.sidebar { 0. } else { 155. };
        // The time column's width: the larger of 11 px per character of
        // the time value and 8 px per character of the time detail.
        let time_w = title_task.as_ref().map_or(0., |task| {
            (11. * task.time_value.chars().count() as f32)
                .max(8. * task.time_detail.chars().count() as f32)
        });
        // The task cell's own width: the window width, the sidebar, the
        // project cell, 200 px per GPU card and 110 px for the window
        // buttons.
        let cell_w = window_w - sidebar_part - project_w
            - 200. * gpu_cards.len() as f32
            - 110.;
        // The free width the steps group has: the cell less the two time
        // reserves — each the 14 px padding, the time column and 12 px
        // more.
        let free_w = cell_w - 2. * (14. + time_w + 12.);
        // The seal size: the largest even size from 38 down to 18 px for
        // which the count, the 12 px and the seals fit in free_w — 14 px
        // per character for the count, the gap between seals the size
        // divided by 8, rounded. When not even 18 px fits the bar takes
        // the seals' place: the rest of free_w after the count and the
        // 12 px, at most 220 px. With an end sign the steps hide; with no
        // counter neither draws.
        let (seal_px, bar_w) = match title_task.as_ref() {
            Some(task) if task.end_sign.is_none() => match task.counter.as_ref() {
                Some(count) => {
                    let count_w = 14.
                        * format!("{}/{}", count.current, count.total)
                            .chars()
                            .count() as f32;
                    let total = count.total as f32;
                    let gaps = count.total.saturating_sub(1) as f32;
                    let mut sizes: Vec<f32> = (18..=38).step_by(2).map(|s| s as f32).collect();
                    sizes.reverse();
                    match sizes
                        .into_iter()
                        .find(|seal| {
                            let gap = (seal / 8.).round();
                            count_w + 12. + total * seal + gaps * gap <= free_w
                        }) {
                        Some(seal) => (Some(seal), 0.),
                        None => (None, (free_w - count_w - 12.).clamp(0., 220.)),
                    }
                }
                None => (None, 0.),
            },
            _ => (None, 0.),
        };
        let task_cell = div()
            .id("task-cell")
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w_0()
            .h(theme::TITLE_H)
            .px(px(14.))
            .bg(theme::nn_title_middle())
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("task-cell".into(), bounds);
                }
            })
            .when_some(title_task, |this, task| {
                // Big centred flames (Juan 2026-12-24): the sign centres
                // over the whole cell when the free width holds it; too
                // narrow, it keeps the row's first place (today's order).
                // With a sign the steps hide: no counter, no seals, no
                // item text — the jobs text alone may still show.
                let has_sign = task.end_sign.is_some();
                let sign_centres = task.end_sign.map(|(_, w)| free_w >= w);
                let mut row = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.))
                    .whitespace_nowrap()
                    // A long step text shrinks instead of pushing the
                    // graphics cell out of the title bar.
                    .min_w_0()
                    .w_full();
            // The fighting-game sign (Rustia redesign 1 point 5): the last
            // turn's end — FINISHED, KO or STOPPED. Neon over darkness
            // point 4 (Juan 2026-12-24): its centre is the centre of the
            // whole cell — an absolute layer over the full cell centres
            // it and carries no click handler; too narrow for the centred
            // sign and the time, it keeps the row's first place (today's
            // order). With a sign the steps hide: no counter, no seals,
            // no item text.
            let make_sign = |file: &'static str, w: f32| {
                div()
                    .flex_shrink_0()
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("end-sign".into(), bounds);
                        }
                    })
                    .child(
                        img(file)
                            .w(px(w))
                            .h(px(34.))
                            .object_fit(ObjectFit::Contain)
                            .with_fallback(|| div().into_any_element()),
                    )
            };
            if sign_centres != Some(true) {
                if let Some((file, w)) = task.end_sign {
                    row = row.child(make_sign(file, w));
                }
            }
            let counter = if has_sign { None } else { task.counter };
            // Big centred flames (Juan 2026-12-24): the steps group's
            // second line — the current step's text, and the jobs text of
            // today after it when background jobs run. With an end sign
            // the step text hides; the jobs text alone may still show.
            let line2_text = {
                let step = if has_sign {
                    None
                } else {
                    task.item_text.as_deref()
                };
                match (step, task.jobs_text.as_deref()) {
                    (Some(step), Some(jobs)) => Some(format!("{step} · {jobs}")),
                    (Some(step), None) => Some(step.to_string()),
                    (None, Some(jobs)) => Some(jobs.to_string()),
                    (None, None) => None,
                }
            };
            // Rustia redesign 1 point 5: the time column — the value in
            // its colour of today at 20 px bold, its detail below in
            // one 16 px line ("2-15m left", "usually 12m",
            // "finished 13:52"). Neon over darkness point 4 (Juan
            // 2026-12-24): the time and its detail always sit at the
            // right end of the cell, 14 px from its edge, in every
            // state — `ml_auto` pushes the column against the cell's
            // right padding.
            let mut time = div()
                .flex_shrink_0()
                .ml_auto()
                .flex()
                .flex_col()
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("task-time".into(), bounds);
                    }
                })
                .child(
                    div()
                        .text_size(px(20.))
                        .font_weight(FontWeight::BOLD)
                        .whitespace_nowrap()
                        .text_color(task.time_color)
                        .child(task.time_value.clone()),
                );
            if !task.time_detail.is_empty() {
                time = time.child(
                    div()
                        .text_size(px(16.))
                        .text_color(theme::nn_dim_ink())
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(task.time_detail.clone()),
                );
            }
            row = row.child(time);
            // The steps group (Big centred flames, Juan 2026-12-24): one
            // group whose centre is the centre of the whole cell, both
            // ways — the absolute layer below centres it. Line 1: the
            // count in the amber of today at 26 px bold, 12 px, then the
            // seals — no joining lines between them — in the size that
            // fits, or the progress bar when not even 18 px fits. Line 2,
            // centred under line 1: the current step's text in 15 px dim
            // ink, one line at most free_w wide, cut with an ellipsis,
            // the jobs text joining it. A click on the group folds the
            // todo card, as the step column did.
            let mut group_el = None;
            if counter.is_some() || line2_text.is_some() {
                let weak_counter = weak.clone();
                let mut group = div()
                    .id("steps-group")
                    .flex()
                    .flex_col()
                    .items_center()
                    .cursor_pointer()
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak_counter.upgrade() {
                            view.update(cx, |view, cx| {
                                if let Some(chat) = view.active_chat_mut() {
                                    chat.todo_folded = !chat.todo_folded;
                                }
                                cx.notify();
                            });
                        }
                    })
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("steps-group".into(), bounds);
                        }
                    });
                if let Some(count) = &counter {
                    let mut line = div()
                        .flex()
                        .flex_row()
                        .items_center();
                    line = line.child(
                        div()
                            .text_size(px(26.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(Hsla::from(rgb(0xFFB52E)))
                            .whitespace_nowrap()
                            // The count's line height (Rustia name, Juan
                            // 2026-12-24): 30 px, so the group's two lines
                            // leave the neon line clear.
                            .line_height(px(30.))
                            .child(format!("{}/{}", count.current, count.total)),
                    );
                    line = line.child(div().w(px(12.)));
                    match seal_px {
                        Some(seal_px) => {
                            // The burning seals: one seal per step, the
                            // gap between seals the size divided by 8,
                            // rounded; no joining lines. The current
                            // step's seal sits on a round shadow:
                            // #FFB52E at alpha 0x66 with 10 px blur.
                            let gap = (seal_px / 8.).round();
                            let mut seals = div()
                                .id("title-seals")
                                .flex_shrink_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(gap))
                                .on_prepaint({
                                    let probe = probe.clone();
                                    move |bounds, _, _| {
                                        probe.borrow_mut().insert("title-seals".into(), bounds);
                                    }
                                });
                            for i in 0..count.total {
                                let src = if i < count.completed {
                                    "seal_done.svg"
                                } else if count.half == Some(i) {
                                    "seal_now.svg"
                                } else {
                                    "seal_next.svg"
                                };
                                let seal = img(src)
                                    .w(px(seal_px))
                                    .h(px(seal_px))
                                    .object_fit(ObjectFit::Contain)
                                    .with_fallback(|| div().into_any_element());
                                seals = seals.child(if count.half == Some(i) {
                                    div()
                                        .w(px(seal_px))
                                        .h(px(seal_px))
                                        .rounded_full()
                                        .shadow(vec![BoxShadow::new(
                                            px(0.),
                                            px(0.),
                                            Hsla::from(rgb(0xFFB52E))
                                                .alpha(0x66 as f32 / 255.),
                                        )
                                        .blur_radius(px(10.))])
                                        .child(seal)
                                        .into_any_element()
                                } else {
                                    seal.into_any_element()
                                });
                            }
                            line = line.child(seals);
                        }
                        None => {
                            // Not even 18 px fits: the rounded bar in
                            // place of the seals — 8 px high, the rest of
                            // free_w after the count and the 12 px, at
                            // most 220 px, track #2A1C0A, fill #FFB52E
                            // at the progress fraction.
                            line = line.child(
                                div()
                                    .w(px(bar_w))
                                    .h(px(8.))
                                    .rounded_full()
                                    .bg(Hsla::from(rgb(0x2A1C0A)))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(count.progress as f32))
                                            .rounded_full()
                                            .bg(Hsla::from(rgb(0xFFB52E))),
                                    ),
                            );
                        }
                    }
                    group = group.child(line);
                }
                if let Some(text) = line2_text {
                    group = group.child(
                        div()
                            .max_w(px(free_w.max(0.)))
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(15.))
                            .text_color(theme::nn_dim_ink())
                            .whitespace_nowrap()
                            // The step text's line height (Rustia name,
                            // Juan 2026-12-24): 18 px, the group ends at
                            // least 2 px above the neon line.
                            .line_height(px(18.))
                            .child(text),
                    );
                }
                group_el = Some(group);
            }
            let mut cell_el = this.child(row);
            // The sign's centring layer: over the full cell, centring its
            // child, no click handler (Neon over darkness point 4, Juan
            // 2026-12-24).
            if sign_centres == Some(true) {
                if let Some((file, w)) = task.end_sign {
                    cell_el = cell_el.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(make_sign(file, w)),
                    );
                }
            }
            // The steps group's layer: over the whole cell, centring the
            // group both ways.
            if let Some(group) = group_el {
                cell_el = cell_el.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(group),
                );
            }
            cell_el
            });
        // Rustia redesign 1 point 2: the neon line along the bar's bottom
        // edge, over the full window width — the left half #22E4F2 to
        // #8A2BE2, the right half #8A2BE2 to #FF2E88. Neon over darkness
        // (Juan 2026-12-24): both halves glow at alpha 0x40 with an 8 px
        // blur (neon_half).
        let title_bar = div()
            .flex_shrink_0()
            .relative()
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("title-bar".into(), bounds);
                }
            })
            .child(
                TitleBar::new()
                    // Window task: the taller bar in Dosis. Rustia redesign
                    // 1: 62 px, and the kit's 12 px left padding goes — the
                    // toggle sits flush with the window edge so the toggle
                    // plus the brand cell span exactly the sidebar's width.
                    .h(theme::TITLE_H)
                    // Piece 10 step 5: smoked glass `#040E14B3` over the
                    // wallpaper instead of the kit's mix gradient; the
                    // bottom hairline is `--nn-line` via the theme token.
                    .bg(theme::nn_title_bar())
                    .pl(px(0.))
                    .child(left_group)
                    .child(project_cell)
                    .child(task_cell)
                    .when(!self.sidebar && working_count > 0, |this| {
                        this.child(working_badge)
                    })
                    .when(needs_you_count > 0, |this| this.child(needs_you_badge))
                    .children(gpu_cells),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(2.))
                    .flex()
                    .flex_row()
                    .child(neon_half(0x22E4F2, 0x8A2BE2, 0x22E4F2, 0x40))
                    .child(neon_half(0x8A2BE2, 0xFF2E88, 0xFF2E88, 0x40)),
            );

        // The notice and the error banner follow the session on screen
        // (piece 10 step 4b): a hidden session's notice or failure never
        // touches the visible transcript.
        let notice = self
            .active_chat()
            .and_then(|chat| chat.notice.as_ref())
            .map(|notice| {
                div()
                    .px_4()
                    .pt_1()
                    .text_sm()
                    .text_color(tokens.colors.muted_foreground)
                    .child(notice.clone())
            });
        // The 2026-12-21 audit: the wrong-folder warning is one muted line
        // above the composer, in the notice's style. The text probe lets the
        // layout test read it after a draw.
        let repo_warning = self
            .active_chat()
            .and_then(|chat| chat.repo_warning.as_ref())
            .map(|warning| {
                let text_probe = self.text_probe.clone();
                let probe_text = warning.clone();
                div()
                    .id("repo-warning")
                    .px_4()
                    .pt_1()
                    .text_sm()
                    .text_color(tokens.colors.muted_foreground)
                    .on_prepaint(move |_, _, _| {
                        text_probe
                            .borrow_mut()
                            .insert("repo-warning".into(), probe_text.clone());
                    })
                    .child(warning.clone())
            });
        let error_banner = self.active_chat().and_then(|chat| {
            let err = chat.state.error.as_ref()?;
            let mut banner_bg = tokens.colors.destructive;
            banner_bg.a = 0.12;
            let tail: Vec<String> = chat
                .state
                .stderr_tail
                .iter()
                .rev()
                .take(5)
                .cloned()
                .rev()
                .collect();
            Some(
                div().flex().flex_col()
                    .mx_4()
                    .mb_1()
                    .p_3()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(tokens.colors.destructive)
                    .bg(banner_bg)
                    .child(
                        div()
                            .text_color(tokens.colors.destructive_foreground)
                            .child(format!("Server stopped: {err}")),
                    )
                    .children(tail.into_iter().map(|line| {
                        div()
                            .text_sm()
                            .text_color(tokens.colors.muted_foreground)
                            .child(line)
                    })),
            )
        });

        // Window dock task STEP 2: the composer card is built per branch —
        // the empty session draws the card, the session with messages draws
        // its rows in the bottom dock (below).
        let queue_slot = self.queue_card(weak.clone(), probe.clone(), &tokens);

        // The turn grant's amber line (piece: allow for this task): above
        // the composer card while the session on screen has an active
        // grant — "Full access for this task · N commands" with a small
        // Revoke that drops the grant at once. `turn/end` and the engine's
        // own drops clear the state, so the line goes away with the turn.
        let grant_line = if self
            .active_chat()
            .is_some_and(|chat| chat.state.turn_grant_active)
        {
            let count = self
                .active_chat()
                .map(|chat| chat.state.turn_grant_commands)
                .unwrap_or(0);
            let text = format!(
                "Full access for this task · {count} command{}",
                if count == 1 { "" } else { "s" }
            );
            let weak_line = weak.clone();
            let text_probe_line = self.text_probe.clone();
            let text_for_probe = text.clone();
            Some(
                div()
                    .w_full()
                    .px_4()
                    .pb_1()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe
                                .borrow_mut()
                                .insert("grant-line".into(), bounds);
                        }
                    })
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::nn_amber())
                            .on_prepaint({
                                move |_, _, _| {
                                    text_probe_line.borrow_mut().insert(
                                        "grant-line-text".into(),
                                        text_for_probe.clone(),
                                    );
                                }
                            })
                            .child(text),
                    )
                    .child(
                        Button::new("grant-revoke")
                            .label("Revoke")
                            .secondary()
                            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                if let Some(view) = weak_line.upgrade() {
                                    view.update(cx, |view, cx| {
                                        view.revoke_grant(cx);
                                    });
                                }
                            }),
                    ),
            )
        } else {
            None
        };

        // Piece 10 step 6b: the empty session shows one centred block —
        // the question line and the composer card 24 px below it — at
        // most 1040 px wide, with 32 px of margin on each side of the
        // column when it is narrower (Rustia, Juan 2026-12-24; it was
        // 640 px with 16 px margins); the session with messages shows
        // the transcript and puts the same card at the bottom, full
        // width with the current side margins. The same TextareaState
        // backs both placements, so the draft, the focus and the cursor
        // survive the move.
        // Design task step 5: Juan's task list moved into the composer card —
        // its first line is built above as `task_section` ("TASK n/m", the
        // segment bar and the current task, collapsed by default). The
        // standalone card that used to sit above the composer is gone.

        let empty_session = self.active_items().is_empty();
        // Status strip task STEP 3: the empty session carries its status
        // text under the centred block, as the footer did; the session
        // with messages carries the cells in the bottom dock (below).
        let mut strip = self.status_strip(
            window,
            empty_session,
            &tokens,
            probe.clone(),
            self.text_probe.clone(),
        );

        // Window dock task STEP 2: the conversation area and the bottom
        // dock are built inside the chat column assembly below — the empty
        // session keeps its centred composer card as it is, without the
        // dock; the session with messages gets the transcript and the dock.
        // The same TextareaState backs both placements, so the draft, the
        // focus and the cursor survive the move.

        let sidebar =
            self.sidebar_block(window, cx, weak.clone(), probe.clone(), sidebar_width);

        // The chat column: the empty session keeps its centred block and
        // composer card; the session with messages gets the chat area that
        // ends at the dock's top edge and the bottom dock (window dock task
        // STEP 2). min_w_0 lets it shrink beside the sidebar without pushing
        // the dock outside the window.
        let mut chat_column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            // Layout test: the chat-wash layer must equal this column's
            // bounds.
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("chat-column".into(), bounds);
                }
            });
        // Piece 10 step 5 fix (Juan 2026-12-19): over the bright parts of
        // the wallpaper the chat text measured 2.0:1 (muted) and 3.0:1
        // (body) against the 4.5:1 target, so one absolute layer of
        // nn_chat_wash sits behind the whole column — messages, composer
        // and footer included — above the wallpaper and the main veil.
        // Piece 10 step 6b: the layer draws in both states, so the photo
        // stays equally calm and does not jump at the first message.
        // Design task step 3: in a reading session the panel below carries
        // the darkness behind the text, so the wash outside it is lighter
        // than today's; the empty session keeps today's wash untouched.
        let wash = if empty_session {
            theme::nn_chat_wash()
        } else {
            theme::nn_chat_wash().alpha(0.3)
        };
        chat_column = chat_column.child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .bg(wash)
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("chat-wash".into(), bounds);
                    }
                }),
        );
        // Window dock task STEP 2: the empty session keeps its assembly as
        // it is — centred block, notices, strip below. The session with
        // messages gets the chat area that ends exactly at the dock's top
        // edge — transcript, reading panel and the two drag handles — with
        // the bottom dock below it.
        if empty_session {
            // Window dock task STEP 2: the empty session keeps its centred
            // composer card as it is, without the dock.
            let composer_card =
                self.composer_card(window, cx, weak.clone(), probe.clone(), &tokens);
            let conversation = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                // Rustia: 32 px of margin on each side of the chat column.
                .pl(px(32.))
                .pr(px(32.))
                .py_4()
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("conversation".into(), bounds);
                    }
                })
                .child(
                    div()
                        .w_full()
                        // Rustia: at most 1040 px wide (was 640).
                        .max_w(px(1040.))
                        .flex()
                        .flex_col()
                        // 48 px title bar: skip the heading on short windows so the centred block clears the footer.
                        .when(window.viewport_size().height >= px(480.), |el| {
                            el.child(
                                // Rustia: 34 px bold nn_ink, 24 px above the card.
                                div()
                                    .w_full()
                                    .text_center()
                                    .text_size(px(34.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme::nn_ink())
                                    .child("What do you want to do?"),
                            )
                        })
                        .child(queue_slot)
                        .child(div().mt(px(24.)).child(composer_card)),
                )
                .into_any_element();
            chat_column = chat_column.child(conversation);
            if let Some(notice) = notice {
                chat_column = chat_column.child(notice);
            }
            // The 2026-12-21 audit: the wrong-folder warning sits above the
            // composer, with the other muted lines.
            if let Some(warning) = repo_warning {
                chat_column = chat_column.child(warning);
            }
            if let Some(banner) = error_banner {
                chat_column = chat_column.child(banner);
            }
            // Status strip task STEP 3: the empty session's strip keeps the
            // footer's place — the status text under the centred block.
            if let Some(strip) = strip {
                chat_column = chat_column.child(
                    div()
                        .w_full()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(reading_width))
                                .child(strip),
                        ),
                );
            }
        } else {
            // Window dock task STEP 2: the chat area — everything above
            // the dock ends exactly at its top edge.
            let mut chat_area = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .relative();
            // Window task: the reading panel — #050E14 at ~90% — covers the
            // whole chat area; the text keeps its own width. It ends at the
            // dock's top edge.
            chat_area = chat_area.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .w_full()
                    .bg(theme::nn_bg().alpha(0.9))
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("chat-panel".into(), bounds);
                        }
                    }),
            );
            // Window dock task STEP 2: the stack above the dock — the
            // queue card, the grant line, the notices and the warnings, all
            // in the centred reading column. It sits between the scroller
            // and the dock: the transcript never covers it and the dock
            // never covers the last message.
            let above_dock = div()
                .flex()
                .flex_col()
                .w_full()
                .flex_shrink_0()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(reading_width))
                                .when_some(notice, |this, notice| this.child(notice))
                                .when_some(repo_warning, |this, warning| this.child(warning))
                                .when_some(error_banner, |this, banner| this.child(banner))
                                .child(queue_slot)
                                .when_some(grant_line, |this, line| this.child(line)),
                        ),
                )
                .into_any_element();
            let conversation = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("conversation".into(), bounds);
                    }
                })
                // Window dock task STEP 2: the transcript wrapper — the
                // area the dock does not cover. Its probe lets the layout
                // tests see the transcript give height to the stack above
                // the dock (the grant line) without moving the dock.
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .on_prepaint({
                            let probe = probe.clone();
                            move |bounds, _, _| {
                                probe.borrow_mut().insert("transcript".into(), bounds);
                            }
                        })
                        .child(conversation_scroller),
                )
                .child(above_dock)
                .into_any_element();
            chat_area = chat_area.child(conversation);
            // Sidebar task step 3: the reading column's two drag handles,
            // on a layer added last, so topmost: a plain wrapper the same
            // width as the panel (text width plus the 48 px gutter) with
            // the two ~10 px strips on its edges. The wrapper itself
            // carries no listeners, so it has no hitbox and mouse events
            // pass through it to the transcript; only the strips claim the
            // pointer. Double click on a strip restores the default 760.
            // The handles end at the dock's top edge now.
            chat_area = chat_area.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .mx_auto()
                    .w_full()
                    .max_w(px(reading_panel_width))
                    .child(self.width_handle(WidthHandle::ReadingLeft, &weak))
                    .child(self.width_handle(WidthHandle::ReadingRight, &weak)),
            );
            chat_column = chat_column.child(chat_area.into_any_element());
            // Window dock task STEP 2/3: the bottom dock — one element fixed
            // at the bottom of the chat area, from the sidebar's right edge
            // (or the window's left edge when the sidebar is hidden) to the
            // window's right edge: the 2 px top edge, the step line, the text
            // box, the row with folder, High, model and Send/Stop, then the
            // four cells TIME, CONTEXT, TOKENS, SPEED filling the dock edge
            // to edge and down to the window's bottom edge — no side margin,
            // no gap below; each cell keeps its 18 px of padding inside
            // (dock-polish task STEP 1). No outer margin, no rounded outer
            // corners, no gap to the edges. The dock grows upwards when the
            // text box or the step list grows, and the cells never move:
            // the dock's bottom edge is the window's bottom edge. Dragging
            // the reading width moves nothing here — the dock's width is the
            // chat area's width. It is the chat column's last child.
            let (task_line, text_box, controls_row) =
                self.composer_rows(window, cx, weak.clone(), probe.clone(), &tokens, true);
            // Window dock card task point 1: the text box and its controls
            // become one card — `#02060A` (Neon over darkness, Juan
            // 2026-12-24; it was `#030B10`), a 1 px border (the text box's
            // resting border; while focused, `#22E4F2` at alpha `0xB3`
            // with a `#22E4F2` `0x2E` glow of 10 px blur — Neon over
            // darkness, Juan 2026-12-24), radius 10, 12 px on the sides and
            // 8 px at the bottom. The card clips nothing, so the "@" popup
            // still opens above it.
            let composer_focused = self
                .textarea
                .read(cx)
                .presentation()
                .focus_handle()
                .is_focused(window);
            let card_border = if composer_focused {
                theme::dock_card_focus_border()
            } else {
                theme::dock_textbox_border()
            };
            let dock = div()
                .id("bottom-dock")
                .flex_none()
                .w_full()
                .flex()
                .flex_col()
                // Window dock task STEP 3: the dock's surface — an opaque
                // vertical gradient, #050E14 at the top to #020609 at the
                // bottom (Neon over darkness, Juan 2026-12-24; the stops
                // were #0E2431 and #07131C).
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(theme::dock_bg_top(), 0.),
                    linear_color_stop(theme::dock_bg_bottom(), 1.),
                ))
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("dock".into(), bounds);
                    }
                })
                // Window dock task STEP 3: the top edge — a 2 px line,
                // cyan to magenta from left to right, with a soft cyan
                // glow. Neon over darkness (Juan 2026-12-24): the glow is
                // `#22E4F2` at alpha 0x40 (theme.rs) with an 8 px blur,
                // the same gradient as the title bar's neon line.
                .child(
                    div()
                        .w_full()
                        .h(px(2.))
                        .bg(linear_gradient(
                            90.,
                            linear_color_stop(theme::dock_edge_from(), 0.),
                            linear_color_stop(theme::dock_edge_to(), 1.),
                        ))
                        .shadow(vec![BoxShadow::new(
                            px(0.),
                            px(0.),
                            theme::dock_edge_glow(),
                        )
                        .blur_radius(px(8.))]),
                )
                .child(
                    // Dock-polish task STEP 1: the composer rows keep the
                    // dock's 18 px side padding and the 6 px above the first
                    // row. Window task (Juan 2026-12-23): the card below
                    // carries 10 px of space to the CONTEXT, TOKENS and
                    // SPEED cells — they touched before.
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .px(px(18.))
                        .pt(px(6.))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .on_prepaint({
                                    let probe = probe.clone();
                                    move |bounds, _, _| {
                                        probe.borrow_mut().insert("composer".into(), bounds);
                                    }
                                })
                                .when_some(task_line, |this, line| this.child(line))
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_col()
                                        .bg(theme::dock_card_bg())
                                        .border_1()
                                        .border_color(card_border)
                                        // Neon over darkness (Juan
                                        // 2026-12-24): while the text box
                                        // has the focus the card also
                                        // carries a `#22E4F2` `0x2E`
                                        // shadow of 10 px blur.
                                        .when(composer_focused, |this| {
                                            this.shadow(vec![BoxShadow::new(
                                                px(0.),
                                                px(0.),
                                                theme::dock_card_focus_glow(),
                                            )
                                            .blur_radius(px(10.))])
                                        })
                                        .rounded(px(10.))
                                        .px(px(12.))
                                        .pb(px(8.))
                                        // Window task (Juan 2026-12-23):
                                        // 10 px between the card and the
                                        // strip's cells below it.
                                        .mb(px(10.))
                                        .child(text_box)
                                        .child(controls_row),
                                ),
                        ),
                )
                // Dock-polish task STEP 1: the cells fill the dock edge to
                // edge and down to the window's bottom edge — no side margin,
                // no gap below; each cell carries its own 18 px of padding
                // inside.
                .when_some(strip.take(), |this, strip| this.child(strip))
                .into_any_element();
            chat_column = chat_column.child(dock);
        }

        // Dock-polish task STEP 3: the hovered row's tooltip card, absolute
        // inside the chat column. The column starts at the sidebar's right
        // edge, so the 10 px left inset opens the card to the right of the
        // sidebar — never over the other rows. The row's probe bounds place
        // it at the row's top; a rough clamp (the card is title plus three
        // detail lines plus padding) keeps it inside the window.
        if let Some(tooltip) = &self.row_tooltip {
            let probe = self.bounds_probe.borrow();
            let row_top = probe
                .get(&format!("session-row-{}", tooltip.id))
                .zip(probe.get("chat-column"))
                .map(|(row, column)| f32::from(row.origin.y) - f32::from(column.origin.y));
            drop(probe);
            if let Some(row_top) = row_top {
                let window_h = f32::from(window.bounds().size.height);
                let top = row_top.clamp(0., (window_h - 130.).max(0.));
                chat_column = chat_column.child(
                    div()
                        .absolute()
                        .left(px(10.))
                        .top(px(top))
                        .child(row_tooltip_card(tooltip)),
                );
            }
        }

        // Settings task part 1: the settings panel, absolute over the chat
        // column — the sidebar and the title bar stay visible.
        if self.settings_open {
            chat_column = chat_column.child(settings::panel(self, &weak, &probe));
        }

        let mut body = div().flex().flex_row().flex_1().min_h_0();
        if let Some(sidebar) = sidebar {
            body = body.child(sidebar);
        }
        let body = body.child(chat_column);

        // Piece 10 step 5: the wallpaper layer behind everything — the skin
        // paints the photo cover-fit under a rgba(3,9,13,.40) veil. GPUI has
        // no object-position, so the crop is centred instead of the skin's
        // `center 55%` (RESULTS.md). A missing or failing file leaves the
        // base colour and the veil; the layout test covers that.
        let wallpaper = self.theme_dir.join("wallpaper.jpg");
        div()
            .key_context(CHAT_CONTEXT)
            .track_focus(&self.root_focus)
            .on_action(cx.listener(Self::on_stop))
            .on_action(cx.listener(Self::on_input_escape))
            // Sessions task STEP 3: Ctrl+K focuses the sidebar's search
            // field.
            .on_action(cx.listener(Self::on_focus_session_search))
            // Rustia settings part 1 (Juan 2026-12-24): Ctrl+, opens the
            // settings panel; Ctrl+B shows or hides the sidebar.
            .on_action(cx.listener(Self::on_open_settings))
            // The bigger New session button task: Ctrl+N starts a new
            // session from anywhere in the window.
            .on_action(cx.listener(Self::on_new_session))
            .on_action(cx.listener(Self::on_toggle_sidebar))
            // Sidebar task step 3: the width drags live here. The root is
            // full window, so its listeners see every mouse move and up no
            // matter what sits under the pointer — a drag does not depend
            // on staying over the handle. The handles stop propagation on
            // their own presses, so the root's mouse down never ends the
            // drag a handle just started; it ends a drag left in flight
            // (released outside the window, say).
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_root_mouse_down))
            .on_mouse_move(cx.listener(Self::on_root_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
            .size_full()
            .bg(tokens.colors.background)
            .text_color(tokens.colors.foreground)
            // Design task step 1: the default body weight is 500 (Dosis
            // Medium). Plain divs inherit family, size and this weight from
            // the root; only 500/600/700 are embedded, never 400.
            .font_weight(FontWeight::MEDIUM)
            .flex()
            .flex_col()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    // Layout test: the sidebar photo must line up with this
                    // layer, so both bounds are captured and compared.
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("wallpaper".into(), bounds);
                        }
                    })
                    .child(
                        img(wallpaper)
                            .size_full()
                            .object_fit(ObjectFit::Cover)
                            .with_fallback(|| div().into_any_element()),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(theme::nn_veil_for(&self.settings.wallpaper)),
            )
            .child(title_bar)
            .child(body)
    }
}

/// The session folder's basename, used as the window title and the title-bar
/// label. Falls back to "." for an empty or root-like path.
fn folder_name(cwd: &str) -> String {
    std::path::Path::new(cwd)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".into())
}

/// One half of the title bar's neon line (Rustia redesign 1, Juan
/// 2026-12-24): a horizontal gradient from `from` to `to` with an 8 px
/// glow of `glow` at `glow_alpha` — Neon over darkness (Juan 2026-12-24):
/// alpha `0x40` on both halves, 8 px blur — as wide as its share of the
/// bar.
fn neon_half(from: u32, to: u32, glow: u32, glow_alpha: u8) -> Div {
    div()
        .flex_1()
        .h(px(2.))
        .bg(linear_gradient(
            90.,
            linear_color_stop(Hsla::from(rgb(from)), 0.),
            linear_color_stop(Hsla::from(rgb(to)), 1.),
        ))
        .shadow(vec![BoxShadow::new(
            px(0.),
            px(0.),
            Hsla::from(rgb(glow)).alpha(f32::from(glow_alpha) / 255.),
        )
        .blur_radius(px(8.))])
}

/// A status marker (✓ ✗ ▸ ▾ ▶ ⋯ ○) in JetBrains Mono inside a fixed-width
/// box. Dosis has no glyphs for these, so they must come from MONO; the fixed
/// box keeps the transcript rows aligned (design task step 1). The colour is
/// inherited, so callers set `text_color` on a parent.
fn marker_box(marker: &'static str) -> impl IntoElement {
    div()
        .w(px(14.))
        .flex()
        .items_center()
        .justify_center()
        .font_family(theme::MONO)
        .child(marker)
}

/// A session id in the UUID form the server adopts as the log id
/// (piece 10 step 4b).
fn new_session_id() -> String {
    format!("session-{}", Uuid::new_v4())
}

// ---------------------------------------------------------------------------
// Sidebar task step 2: the row helpers. A row says what the session did —
// the engine's `label` under a status mark, the folder, the worked time and
// the change reports on a muted line, and the clock time at the right edge.
// ---------------------------------------------------------------------------

/// A row is a task row when it has change reports, this much worked time (2
/// minutes), or is running or waiting (sidebar task step 2).
const TASK_ROW_MIN_WORKED_MS: u64 = 120_000;

/// Asset source (piece 10 step 5): the kit's icon catalog plus the app's
/// own embedded assets — `assets/brand_sign.png`, the sidebar's glass neon
/// sign (Big centred flames, Juan 2026-12-24; it was `brand_logo.svg`),
/// baked in at compile time so the window shows it even before the theme
/// files are copied.
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == "brand_sign.png" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/brand_sign.png"
            ))));
        }
        // The Rustia name (Juan 2026-12-24): the title bar's brand name
        // artwork, embedded like the brand sign.
        if path == "brand_name.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/brand_name.svg"
            ))));
        }
        // The title bar's burning seals, embedded like the brand mark.
        if path == "seal_done.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/seal_done.svg"
            ))));
        }
        if path == "seal_now.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/seal_now.svg"
            ))));
        }
        if path == "seal_next.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/seal_next.svg"
            ))));
        }
        // The title bar's end signs, embedded like the seals.
        if path == "end_finished.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/end_finished.svg"
            ))));
        }
        if path == "end_ko.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/end_ko.svg"
            ))));
        }
        if path == "end_stopped.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/end_stopped.svg"
            ))));
        }
        Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Assets.list(path)
    }
}

fn main() {
    let args = parse_args();
    // --test-notification: one notification through the app's send path,
    // its exit code and stderr printed, no window (the GNOME diagnosis).
    if args.test_notification {
        std::process::exit(send_test_notification());
    }
    // The 2026-12-22 audit: started from the desktop icon the app opens in
    // $HOME, because its working directory is $HOME. Without an explicit
    // --cwd, a start in $HOME or / takes the last folder used in a new
    // session when it still exists, else $HOME; a start in another folder
    // (a terminal) wins, as it always did, and is remembered for the next
    // start.
    let home = std::env::var("HOME").unwrap_or_default();
    // Settings task part 1: a pinned folder ("Always this one") is where a
    // new session starts when no --cwd was given; without it, the start
    // takes the last folder used, as today. An explicit --cwd always wins.
    let settings = settings::load();
    let settings_folder = settings.folder.clone().filter(|folder| !folder.is_empty());
    let cwd = if args.cwd_explicit {
        args.cwd.clone()
    } else if let Some(folder) = settings_folder {
        folder
    } else {
        last_folder::startup_folder(&args.cwd, &home)
    };
    if !last_folder::is_default_start(&cwd, &home) {
        last_folder::remember(&cwd);
    }
    let server_path = resolve_server(args.server);
    let opts = ClientOpts {
        cwd: cwd.clone(),
        provider: PROVIDER.to_string(),
        model: MODEL.to_string(),
        reasoning_effort: args.effort.clone(),
        max_tokens: MAX_TOKENS,
    };
    let client = match Client::spawn(&server_path, &opts) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("dsh-app: cannot start {server_path}: {e}");
            std::process::exit(1);
        }
    };

    let folder = folder_name(&cwd);
    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            // Design task step 1: register the embedded Dosis / JetBrains
            // Mono faces before the first window opens. On failure, log one
            // line and keep today's fonts — the window must still open.
            let fonts_registered = match theme::register_embedded_fonts(cx.text_system()) {
                Ok(()) => true,
                Err(e) => {
                    eprintln!(
                        "dsh-app: embedded fonts failed to register, keeping system fonts: {e}"
                    );
                    false
                }
            };
            // Piece 10 step 5: the Neon Nocturno palette over the kit's
            // dark theme (tokens, buttons, scrollbars, title bar).
            theme::apply_neon_nocturno(cx, fonts_registered);
            // Settings task part 1: the text size setting sets the kit
            // theme's font size before the first window opens.
            Theme::update(cx, |theme| theme.font_size = px(settings.text_size as f32));
            // The window key bindings (escape stops the turn, Ctrl+K focuses
            // the sidebar search) are bound in `ChatView::new`, so the layout
            // tests exercise the same bindings the running window uses.
            // The kit TitleBar draws min/max/close itself; client-side
            // decorations are what make those controls appear on Linux
            // (Juan 2026-12-18). The window title is the folder name.
            let mut options = TitleBar::window_options();
            options.window_bounds =
                Some(WindowBounds::centered(None, size(px(960.), px(700.)), cx));
            options.window_decorations = Some(WindowDecorations::Client);
            // The window's app id matches the desktop file the installer
            // writes (~/.local/share/applications/dsh-rs.desktop), so the
            // dock groups the window under the dsh-rs icon: Wayland takes
            // it as the xdg_toplevel app_id, X11 as WM_CLASS (the
            // "desktop icon" task).
            options.app_id = Some("dsh-rs".to_string());
            options.titlebar = Some(TitlebarOptions {
                title: Some(folder.into()),
                ..TitleBar::title_bar_options()
            });
            gpui_kit::open_window(
                options,
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        let mut view = ChatView::new(
                            window,
                            cx,
                            Some(client),
                            cwd.clone(),
                            Rc::new(RefCell::new(HashMap::new())),
                        );
                        // Piece 10 step 6: `--effort` sets the new-session
                        // effort (the first session included); without it
                        // new sessions start at DEFAULT_NEW_SESSION_EFFORT.
                        if args.effort_explicit {
                            view.default_effort = args.effort.clone();
                            if let Some(active) = view.active.clone() {
                                if let Some(chat) = view.sessions.get_mut(&active) {
                                    chat.effort = args.effort.clone();
                                }
                            }
                        }
                        // Title status task: the git and GPU reads start
                        // here — never in `ChatView::new`, so the layout
                        // tests do not spawn them.
                        view.start_title_status(cx);
                        view
                    })
                },
            )
            .detach_and_log_err(cx);
        });
}

#[cfg(test)]
#[path = "main_test.rs"]
mod tests;
